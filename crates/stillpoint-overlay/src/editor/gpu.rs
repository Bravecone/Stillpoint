use super::*;

pub(super) struct EditorGpu {
    pub(super) d3d_device: ID3D11Device,
    pub(super) d3d_context: ID3D11DeviceContext,
    pub(super) d2d_factory: ID2D1Factory1,
    pub(super) _d2d_device: ID2D1Device,
    pub(super) ctx: ID2D1DeviceContext,
    pub(super) swap_chain: IDXGISwapChain1,
    pub(super) target_bitmap: Option<ID2D1Bitmap1>,
    pub(super) image_bitmap: Option<ID2D1Bitmap1>,
    /// Instead of it, for a picture that is too large for one texture
    pub(super) tiles: Option<tiles::Tiles>,
    pub(super) dwrite: IDWriteFactory,
    pub(super) round_stroke: Option<ID2D1StrokeStyle>,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl EditorGpu {
    pub(super) fn new(hwnd: HWND, w: u32, h: u32) -> Result<Self, String> {
        let mut device: Option<ID3D11Device> = None;
        let mut immediate_ctx: Option<ID3D11DeviceContext> = None;
        let mut create = |flags| unsafe {
            D3D11CreateDevice(
                None,
                crate::driver_type(),
                windows::Win32::Foundation::HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut immediate_ctx),
            )
        };
        // Without video support pictures still work, and only recordings cannot be opened.
        create(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT)
            .or_else(|_| create(D3D11_CREATE_DEVICE_BGRA_SUPPORT))
            .map_err(|e| format!("D3D11CreateDevice(editor): {e}"))?;
        let d3d_device = device.ok_or("No D3D11 device")?;
        let d3d_context = immediate_ctx.ok_or("No D3D11 immediate context")?;
        let dxgi_dev: IDXGIDevice = d3d_device.cast().map_err(|e| format!("IDXGIDevice: {e}"))?;
        let d2d_factory: ID2D1Factory1 = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| format!("D2D1CreateFactory: {e}"))?
        };
        let d2d_device = unsafe {
            d2d_factory
                .CreateDevice(&dxgi_dev)
                .map_err(|e| format!("D2D CreateDevice: {e}"))?
        };
        let ctx = unsafe {
            d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| format!("CreateDeviceContext: {e}"))?
        };
        unsafe { ctx.SetDpi(96.0, 96.0) };

        let adapter = unsafe { dxgi_dev.GetAdapter().map_err(|e| format!("GetAdapter: {e}"))? };
        let factory: IDXGIFactory2 =
            unsafe { adapter.GetParent().map_err(|e| format!("GetParent: {e}"))? };

        let rw = w.max(64);
        let rh = h.max(64);
        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: rw,
            Height: rh,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        let swap_chain = unsafe {
            factory
                .CreateSwapChainForHwnd(&d3d_device, hwnd, &sc_desc, None, None)
                .map_err(|e| format!("CreateSwapChainForHwnd(editor): {e}"))?
        };
        let dwrite: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory: {e}"))?
        };
        let round_stroke = create_round_stroke_style(&d2d_factory);

        let mut gpu = Self {
            d3d_device,
            d3d_context,
            d2d_factory,
            _d2d_device: d2d_device,
            ctx,
            swap_chain,
            target_bitmap: None,
            image_bitmap: None,
            tiles: None,
            dwrite,
            round_stroke,
            width: rw,
            height: rh,
        };
        gpu.bind_backbuffer()?;
        Ok(gpu)
    }

    pub(super) fn bind_backbuffer(&mut self) -> Result<(), String> {
        let bb: IDXGISurface = unsafe {
            self.swap_chain
                .GetBuffer(0)
                .map_err(|e| format!("GetBuffer: {e}"))?
        };
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let bmp = unsafe {
            self.ctx
                .CreateBitmapFromDxgiSurface(&bb, Some(&props))
                .map_err(|e| format!("CreateBitmapFromDxgiSurface: {e}"))?
        };
        unsafe { self.ctx.SetTarget(&bmp) };
        self.target_bitmap = Some(bmp);
        Ok(())
    }

    /// Resizes the DXGI FLIP_DISCARD swapchain cleanly by releasing BOTH the Direct2D
    /// target bitmap AND the underlying D3D11 immediate-context pipeline references
    /// (`ClearState` + `Flush`) BEFORE calling `ResizeBuffers`.
    ///
    /// Without `d3d_context.ClearState()` + `Flush()`, D3D11 retains an internal RTV
    /// reference to backbuffer 0, causing `ResizeBuffers` to fail with
    /// `DXGI_ERROR_INVALID_CALL` and leaving expanded window regions solid black.
    pub(super) fn resize(&mut self, w: u32, h: u32) -> Result<(), String> {
        let rw = w.max(64);
        let rh = h.max(64);
        if rw == self.width && rh == self.height {
            return Ok(());
        }
        unsafe {
            self.ctx.SetTarget(None);
        }
        self.target_bitmap = None;
        unsafe {
            let _ = self.ctx.Flush(None, None);
            self.d3d_context.ClearState();
            self.d3d_context.Flush();
        }
        let resize_res = unsafe {
            self.swap_chain.ResizeBuffers(
                0,
                rw,
                rh,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG(0),
            )
        };
        match resize_res {
            Ok(()) => {
                self.width = rw;
                self.height = rh;
                self.bind_backbuffer()
            }
            Err(e) => {
                // Re-bind existing backbuffer so rendering can continue, but report error
                let _ = self.bind_backbuffer();
                Err(format!("SwapChain ResizeBuffers({rw}x{rh}) failed: {e}"))
            }
        }
    }

    /// Copies the current swapchain backbuffer 0 to a CPU staging texture so automated
    /// verification can inspect actual rendered pixels across the full resized area.
    pub(super) fn readback_backbuffer_bgra(&self) -> Result<(u32, u32, Vec<u8>), String> {
        unsafe {
            let bb: ID3D11Texture2D = self
                .swap_chain
                .GetBuffer(0)
                .map_err(|e| format!("GetBuffer(readback): {e}"))?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            bb.GetDesc(&mut desc);
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: desc.Width,
                Height: desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            self.d3d_device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .map_err(|e| format!("CreateTexture2D(staging): {e}"))?;
            let staging = staging.ok_or("CreateTexture2D(staging) returned None")?;
            self.d3d_context.CopyResource(&staging, &bb);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.d3d_context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map(staging): {e}"))?;
            let w = desc.Width as usize;
            let h = desc.Height as usize;
            let pitch = mapped.RowPitch as usize;
            let mut pixels = vec![0u8; w * h * 4];
            let src_ptr = mapped.pData as *const u8;
            for y in 0..h {
                std::ptr::copy_nonoverlapping(
                    src_ptr.add(y * pitch),
                    pixels.as_mut_ptr().add(y * w * 4),
                    w * 4,
                );
            }
            self.d3d_context.Unmap(&staging, 0);
            Ok((desc.Width, desc.Height, pixels))
        }
    }

    pub(super) fn upload_image(&mut self, img: &BgraImage) {
        self.image_bitmap = (img.width.max(img.height) <= tiles::MOST).then(|| self.bitmap_of(img)).flatten();
        // Also if the graphics card has no room for all of it at once.
        self.tiles = self.image_bitmap.is_none().then(Default::default);
    }

    pub(super) fn bitmap_of(&self, img: &BgraImage) -> Option<ID2D1Bitmap1> {
        if img.width == 0 || img.height == 0 || img.bgra.len() < (img.width as usize) * (img.height as usize) * 4 {
            return None;
        }
        self.bitmap_from((img.width, img.height), &img.bgra, img.width * 4)
    }

    /// `px` starts at the first pixel; `pitch` bytes further on, the next row begins.
    pub(super) fn bitmap_from(&self, (width, height): (u32, u32), px: &[u8], pitch: u32) -> Option<ID2D1Bitmap1> {
        let needed = (height as usize).checked_sub(1)? * pitch as usize + width as usize * 4;
        if width == 0 || px.len() < needed {
            return None;
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            ..Default::default()
        };
        let size = D2D_SIZE_U { width, height };
        unsafe { self.ctx.CreateBitmap(size, Some(px.as_ptr() as *const c_void), pitch, &props).ok() }
    }
}
