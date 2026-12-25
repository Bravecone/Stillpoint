//! Frames of one window or one monitor through Windows Graphics Capture.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use stillpoint_core::Rect;
use stillpoint_core::recording::RecordingTarget;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::core::{AgileReference, Interface, Ref};

use crate::gpu::{Gpu, monitor_for};
use crate::late::Arrival;
use crate::{During, Res, now as clock};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const BUFFERS: i32 = 3;

#[derive(Clone, Copy)]
enum Origin {
    Window(isize),
    /// Bounds of the screen when the recording started.
    Screen(Rect),
}

pub(crate) struct Source {
    origin: Origin,
    pub item: GraphicsCaptureItem,
    /// Size of what is captured, before cropping.
    pub size: (u32, u32),
    /// Part to record, for a region; a window is always recorded whole.
    pub crop: Option<(u32, u32, u32, u32)>,
}

fn extent(s: SizeInt32) -> (u32, u32) {
    (s.Width.max(0) as u32, s.Height.max(0) as u32)
}

impl Source {
    pub fn open(target: &RecordingTarget) -> Res<Self> {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().during("screen capture")?;
        if let RecordingTarget::Window { hwnd, .. } = target {
            // Never fall back to the window's place on the screen: that would record whatever
            // is behind or in front of it, which the user did not choose.
            let hwnd_value = HWND(*hwnd as _);
            if !unsafe { IsWindow(Some(hwnd_value)) }.as_bool() {
                return Err("The window was closed before the recording started.".into());
            }
            let item = unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(hwnd_value) }.ok();
            let size = item.as_ref().and_then(|i| i.Size().ok()).map(extent).filter(|s| s.0 > 0 && s.1 > 0);
            return match (item, size) {
                (Some(item), Some(size)) => Ok(Self { origin: Origin::Window(*hwnd), item, size, crop: None }),
                _ => Err("This window cannot be recorded by itself. Drag over the area to record it instead.".into()),
            };
        }
        let r = target.bounds();
        let (monitor, m) = monitor_for(r).ok_or("The selected area is on no screen.")?;
        let item: GraphicsCaptureItem = match std::env::var(stillpoint_core::SYNTHETIC_DESKTOP_TEST_ENV) {
            Ok(hwnd) => unsafe { interop.CreateForWindow(HWND(hwnd.parse::<isize>().unwrap_or(0) as _)) },
            Err(_) => unsafe { interop.CreateForMonitor(monitor) },
        }
        .during("this screen cannot be recorded")?;
        let size = extent(item.Size().during("screen size")?);
        let r = Rect::new(r.left.max(m.left), r.top.max(m.top), r.right.min(m.right), r.bottom.min(m.bottom));
        if r.width() < 1 || r.height() < 1 {
            return Err("The selected area is on no screen.".into());
        }
        let crop = ((r.left - m.left) as u32, (r.top - m.top) as u32, r.width() as u32, r.height() as u32);
        if crop.0 + crop.2 > size.0 || crop.1 + crop.3 > size.1 {
            return Err("The screen changed size meanwhile.".into());
        }
        Ok(Self { origin: Origin::Screen(m), item, size, crop: Some(crop) })
    }

    /// Windows does not always report that a window or screen has gone, so this asks.
    pub fn exists(&self) -> bool {
        match self.origin {
            Origin::Window(hwnd) => unsafe { IsWindow(Some(HWND(hwnd as _))) }.as_bool(),
            Origin::Screen(m) => monitor_for(m).is_some_and(|(_, now)| now == m),
        }
    }

    /// Size of the recorded part.
    pub fn picture(&self) -> (u32, u32) {
        self.crop.map_or(self.size, |c| (c.2, c.3))
    }
}

pub(crate) struct Capture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    latest: Arc<Mutex<Option<Direct3D11CaptureFrame>>>,
    /// Pictures that took unusually long to arrive, until the recording loop fetches them.
    late: Arc<Mutex<Vec<Arrival>>>,
    pub closed: Arc<AtomicBool>,
}

impl Capture {
    pub fn start(gpu: &Gpu, source: &Source, fps: u32, pointer: bool, is_late: impl Fn(Arrival) -> bool + Send + 'static) -> Res<Self> {
        let dxgi: IDXGIDevice = gpu.device.cast().during("graphics device")?;
        let device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|d| d.cast())
            .during("graphics device")?;
        let latest = Arc::new(Mutex::new(None));
        let late = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let start = || {
            let size = source.item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, FORMAT, BUFFERS, size)?;
            let session = pool.CreateCaptureSession(&source.item)?;
            let flag = closed.clone();
            source.item.Closed(&TypedEventHandler::new(move |_, _| {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            }))?;
            let (slot, noted) = (latest.clone(), late.clone());
            let current = Mutex::new(size);
            let device = AgileReference::new(&device)?;
            pool.FrameArrived(&TypedEventHandler::new(move |p: Ref<Direct3D11CaptureFramePool>, _| {
                let Some(p) = p.as_ref() else { return Ok(()) };
                let Ok(frame) = p.TryGetNextFrame() else { return Ok(()) };
                let arrival = (frame.SystemRelativeTime()?.Duration, clock());
                if is_late(arrival) {
                    noted.lock().unwrap().push(arrival);
                }
                let now = frame.ContentSize()?;
                if let Some(old) = slot.lock().unwrap().replace(frame) {
                    let _ = Direct3D11CaptureFrame::Close(&old);
                }
                let mut size = current.lock().unwrap();
                if now != *size && now.Width > 0 && now.Height > 0 {
                    *size = now;
                    p.Recreate(&device.resolve()?, FORMAT, BUFFERS, now)?;
                }
                Ok(())
            }))?;
            session.SetIsCursorCaptureEnabled(pointer)?;
            // Stillpoint shows its own marks; without this permission Windows adds a border.
            let _ = session.SetIsBorderRequired(false);
            // Half a frame below the target, or Windows skips frames that are needed.
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 5_000_000 / fps as i64 });
            session.StartCapture()?;
            windows::core::Result::Ok((session, pool))
        };
        let (session, pool) = start().during("starting the capture")?;
        Ok(Self { session, pool, latest, late, closed })
    }

    /// Runs `f` with the newest frame: texture, its content size, and when it was shown.
    pub fn with_latest<T>(&self, f: impl FnOnce(&ID3D11Texture2D, (u32, u32), i64) -> Res<T>) -> Res<Option<T>> {
        let guard = self.latest.lock().unwrap();
        let Some(frame) = guard.as_ref() else { return Ok(None) };
        let read = || {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let tex: ID3D11Texture2D = unsafe { access.GetInterface()? };
            windows::core::Result::Ok((tex, extent(frame.ContentSize()?), frame.SystemRelativeTime()?.Duration))
        };
        let (tex, size, shown) = read().during("reading a frame")?;
        f(&tex, size, shown).map(Some)
    }

    pub fn take_late(&self) -> Vec<Arrival> {
        std::mem::take(&mut self.late.lock().unwrap())
    }

    /// When the newest frame was shown, without touching it otherwise.
    pub fn newest(&self) -> Option<i64> {
        self.latest.lock().unwrap().as_ref()?.SystemRelativeTime().ok().map(|t| t.Duration)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
