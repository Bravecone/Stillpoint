//! The clipboard functions on a clipboard of their own. Windows keeps one clipboard for every
//! window station, so this test moves to a new one first and never touches the user's.

use std::path::Path;

use stillpoint_output::{BgraImage, verify_clipboard_image_formats, write_file_to_clipboard, write_image_to_clipboard};
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::StationsAndDesktops::{
    CreateWindowStationW, GetProcessWindowStation, GetUserObjectInformationW, SetProcessWindowStation, UOI_NAME,
};
use windows::core::PCWSTR;

fn station() -> String {
    let mut name = [0u16; 128];
    unsafe {
        let own = GetProcessWindowStation().unwrap();
        GetUserObjectInformationW(HANDLE(own.0), UOI_NAME, Some(name.as_mut_ptr().cast()), 256, None).unwrap();
    }
    String::from_utf16_lossy(&name).trim_end_matches('\0').to_string()
}

#[test]
fn pictures_and_files_are_put_on_the_clipboard() {
    let before = station();
    unsafe {
        let own = CreateWindowStationW(PCWSTR::null(), 0, 0x037F, None).expect("a window station of its own");
        SetProcessWindowStation(own).unwrap();
    }
    let now = station();
    assert!(now != before && !now.eq_ignore_ascii_case("WinSta0"), "still on the user's clipboard: {now}");

    let image = BgraImage { width: 3, height: 2, bgra: vec![200; 24] };
    let (png, dib) = (image.encode_png().unwrap(), image.build_cf_dib().unwrap());
    write_image_to_clipboard(&png, &dib).unwrap();
    let (png_len, dib_len) = verify_clipboard_image_formats().unwrap();
    assert!(png_len >= png.len() && dib_len >= dib.len());

    // A recording: the picture is replaced by the file.
    let path = r"C:\Videos\Aufnahme – 0:18 ö.mp4";
    write_file_to_clipboard(Path::new(path)).unwrap();
    unsafe {
        const CF_DIB: u32 = 8;
        const CF_HDROP: u32 = 15;
        assert!(IsClipboardFormatAvailable(CF_HDROP).is_ok() && IsClipboardFormatAvailable(CF_DIB).is_err());
        OpenClipboard(None).unwrap();
        let memory = HGLOBAL(GetClipboardData(CF_HDROP).unwrap().0);
        let bytes = std::slice::from_raw_parts(GlobalLock(memory) as *const u8, GlobalSize(memory)).to_vec();
        let _ = GlobalUnlock(memory);
        CloseClipboard().unwrap();
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!((word(0), word(16)), (20, 1));
        let names: Vec<u16> = bytes[20..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let end = names.windows(2).position(|w| w == [0, 0]).expect("two zeros at the end");
        assert_eq!(String::from_utf16(&names[..end]).unwrap(), path);
    }
}
