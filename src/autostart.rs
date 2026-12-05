//! "Start with Windows" via HKCU\...\Run.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::*;

use crate::util::wide;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "Snapr";
pub const AUTOSTART_FLAG: &str = "--autostart";

fn open(access: u32) -> Option<HKEY> {
    let key = wide(RUN_KEY);
    let mut hkey: HKEY = null_mut();
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, access, &mut hkey) };
    (rc == ERROR_SUCCESS).then_some(hkey)
}

pub fn is_enabled() -> bool {
    let Some(hkey) = open(KEY_QUERY_VALUE) else { return false };
    let name = wide(VALUE_NAME);
    unsafe {
        let rc = RegQueryValueExW(hkey, name.as_ptr(), null(), null_mut(), null_mut(), null_mut());
        RegCloseKey(hkey);
        rc == ERROR_SUCCESS
    }
}

pub fn set_enabled(enable: bool) -> bool {
    let Some(hkey) = open(KEY_SET_VALUE) else { return false };
    let name = wide(VALUE_NAME);
    unsafe {
        let rc = if enable {
            let Ok(exe) = std::env::current_exe() else {
                RegCloseKey(hkey);
                return false;
            };
            let cmd = wide(&format!("\"{}\" {}", exe.display(), AUTOSTART_FLAG));
            RegSetValueExW(
                hkey,
                name.as_ptr(),
                0,
                REG_SZ,
                cmd.as_ptr() as *const u8,
                (cmd.len() * 2) as u32,
            )
        } else {
            RegDeleteValueW(hkey, name.as_ptr())
        };
        RegCloseKey(hkey);
        rc == ERROR_SUCCESS
    }
}
