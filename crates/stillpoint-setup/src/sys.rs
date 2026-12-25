//! The parts of Windows the installation needs: hashes, version information, registry values of
//! the current user, shortcuts, the lock shared with the scripts, and the local time.

use std::io::Read;
#[cfg(not(test))]
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Security::Cryptography::{
    BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
};
#[cfg(not(test))]
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetValueExW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
#[cfg(not(test))]
use windows::core::PCWSTR;
use windows::core::{HSTRING, Interface};

#[cfg(not(test))]
fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct Sha256(BCRYPT_HASH_HANDLE);

impl Sha256 {
    fn new() -> Result<Self, String> {
        let mut handle = BCRYPT_HASH_HANDLE::default();
        unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut handle, None, None, 0) }
            .ok()
            .map_err(|e| format!("SHA-256: {e}"))?;
        Ok(Self(handle))
    }
    fn add(&mut self, data: &[u8]) -> Result<(), String> {
        unsafe { BCryptHashData(self.0, data, 0) }.ok().map_err(|e| format!("SHA-256: {e}"))
    }
    fn finish(self) -> Result<[u8; 32], String> {
        let mut out = [0u8; 32];
        unsafe { BCryptFinishHash(self.0, &mut out, 0) }.ok().map_err(|e| format!("SHA-256: {e}"))?;
        Ok(out)
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        let _ = unsafe { BCryptDestroyHash(self.0) };
    }
}

pub fn hash_bytes(data: &[u8]) -> Result<[u8; 32], String> {
    let mut hash = Sha256::new()?;
    hash.add(data)?;
    hash.finish()
}

/// Lower-case SHA-256 of a file, as the scripts write it.
pub fn hash_file(path: &Path) -> Result<String, String> {
    let say = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut file = std::fs::File::open(path).map_err(say)?;
    let mut hash = Sha256::new()?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        match file.read(&mut buf).map_err(say)? {
            0 => return Ok(hex(&hash.finish()?)),
            n => hash.add(&buf[..n])?,
        }
    }
}

/// What a program says about itself in its version information.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub description: String,
    pub version: String,
    pub pe: [u16; 4],
}

/// Unit tests use small text files in place of programs: `description|version|1.2.3.4|anything`.
#[cfg(test)]
pub fn identity(path: &Path) -> Option<Identity> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut parts = text.split('|');
    let (description, version) = (parts.next()?.to_string(), parts.next()?.to_string());
    let pe: Vec<u16> = parts.next()?.split('.').filter_map(|n| n.parse().ok()).collect();
    Some(Identity { description, version, pe: pe.try_into().ok()? })
}

#[cfg(not(test))]
pub fn identity(path: &Path) -> Option<Identity> {
    let name = wide(path);
    let name = PCWSTR(name.as_ptr());
    unsafe {
        let size = GetFileVersionInfoSizeW(name, None);
        if size == 0 {
            return None;
        }
        // u32: the structures inside are aligned to four bytes.
        let mut data = vec![0u32; (size as usize).div_ceil(4)];
        GetFileVersionInfoW(name, None, size, data.as_mut_ptr().cast()).ok()?;
        let query = |what: &str| -> Option<(*const u16, usize)> {
            let (mut at, mut len) = (std::ptr::null_mut(), 0u32);
            let found = VerQueryValueW(data.as_ptr().cast(), &HSTRING::from(what), &mut at, &mut len).as_bool();
            (found && !at.is_null() && len > 0).then_some((at as *const u16, len as usize))
        };
        let text = |key: &str| {
            query(&format!("\\StringFileInfo\\040904B0\\{key}"))
                .map(|(at, len)| String::from_utf16_lossy(std::slice::from_raw_parts(at, len)).trim_end_matches('\0').to_string())
                .unwrap_or_default()
        };
        // VS_FIXEDFILEINFO: signature, structure version, then the file version, high part first.
        let pe = query("\\").filter(|(_, len)| *len >= 16).map_or([0; 4], |(at, _)| {
            let f = std::slice::from_raw_parts(at.cast::<u32>(), 4);
            [(f[2] >> 16) as u16, f[2] as u16, (f[3] >> 16) as u16, f[3] as u16]
        });
        Some(Identity { description: text("FileDescription"), version: text("ProductVersion"), pe })
    }
}

/// `yyyyMMdd-HHmmss` for folder names, and ISO 8601 for records.
pub fn now() -> (String, String) {
    let t = unsafe { GetLocalTime() };
    (
        format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond),
        format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond),
    )
}

// ---- registry, always below HKEY_CURRENT_USER

pub fn read_value(key: &str, name: &str) -> Option<String> {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    let mut bytes = 0u32;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, &key, &name, RRF_RT_REG_SZ, None, None, Some(&mut bytes)).ok().ok()?;
        let mut buf = vec![0u16; bytes as usize / 2 + 1];
        let mut bytes = (buf.len() * 2) as u32;
        RegGetValueW(HKEY_CURRENT_USER, &key, &name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes)).ok().ok()?;
        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

fn write_value(key: &str, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> Result<(), String> {
    let say = |e: windows::core::Error| format!("registry value {name}: {e}");
    let mut handle = HKEY::default();
    unsafe {
        RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(key), None, None, REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut handle, None)
            .ok()
            .map_err(say)?;
        let done = RegSetValueExW(handle, &HSTRING::from(name), None, kind, Some(data));
        let _ = RegCloseKey(handle);
        done.ok().map_err(say)
    }
}

pub fn write_text(key: &str, name: &str, value: &str) -> Result<(), String> {
    let data: Vec<u8> = value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    write_value(key, name, REG_SZ, &data)
}

pub fn write_number(key: &str, name: &str, value: u32) -> Result<(), String> {
    write_value(key, name, REG_DWORD, &value.to_le_bytes())
}

pub fn delete_value(key: &str, name: &str) -> Result<(), String> {
    let done = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name)) };
    if done == ERROR_FILE_NOT_FOUND { Ok(()) } else { done.ok().map_err(|e| format!("registry value {name}: {e}")) }
}

/// Removes a key with everything below it.
pub fn delete_key(key: &str) -> Result<(), String> {
    let done = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key)) };
    if done == ERROR_FILE_NOT_FOUND { Ok(()) } else { done.ok().map_err(|e| format!("registry key {key}: {e}")) }
}

// ---- shortcuts

struct Com(bool);
impl Com {
    fn start() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

pub struct Shortcut<'a> {
    pub target: &'a Path,
    pub arguments: &'a str,
    pub description: &'a str,
}

pub fn write_shortcut(at: &Path, link: &Shortcut) -> Result<(), String> {
    let _com = Com::start();
    let make = || -> windows::core::Result<()> {
        unsafe {
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell.SetPath(&HSTRING::from(link.target))?;
            shell.SetArguments(&HSTRING::from(link.arguments))?;
            shell.SetDescription(&HSTRING::from(link.description))?;
            shell.SetIconLocation(&HSTRING::from(link.target), 0)?;
            if let Some(dir) = link.target.parent() {
                shell.SetWorkingDirectory(&HSTRING::from(dir))?;
            }
            shell.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)
        }
    };
    make().map_err(|e| format!("{}: {e}", at.display()))
}

/// The program a shortcut starts.
pub fn shortcut_target(at: &Path) -> Option<String> {
    let _com = Com::start();
    unsafe {
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        shell.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(at), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        shell.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|c| *c == 0)?;
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

// ---- one installation at a time

pub struct Lock(HANDLE);

impl Lock {
    /// `None` if another installation, rollback, or removal is running, also one by a script.
    pub fn take(name: &str) -> Option<Self> {
        unsafe {
            let handle = CreateMutexW(None, false, &HSTRING::from(name)).ok()?;
            let got = WaitForSingleObject(handle, 0);
            if got == WAIT_OBJECT_0 || got == WAIT_ABANDONED {
                return Some(Self(handle));
            }
            let _ = CloseHandle(handle);
            None
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}
