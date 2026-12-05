//! Getting a snip out of Snapr: clipboard and PNG files.

use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::sync::Mutex;
use std::time::Duration;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Ole::CF_DIB;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::UI::Controls::Dialogs::*;
use windows_sys::Win32::UI::Shell::{FOLDERID_Pictures, SHGetKnownFolderPath};

use crate::capture::Image;
use crate::util::{from_wide_ptr, wide};

/// Folder of the last successful save, so the next dialog opens there.
static LAST_DIR: Mutex<Option<String>> = Mutex::new(None);

pub fn encode_png(img: &Image, fast: bool) -> Result<Vec<u8>, String> {
    let mut rgb = Vec::with_capacity(img.width as usize * img.height as usize * 3);
    for px in img.bgra.chunks_exact(4) {
        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, img.width, img.height);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    if fast {
        enc.set_compression(png::Compression::Fast);
    }
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

/// Bottom-up 32bpp CF_DIB payload (BITMAPINFOHEADER + pixels).
fn to_dib(img: &Image) -> Vec<u8> {
    let (w, h) = (img.width as usize, img.height as usize);
    let size = (w * h * 4) as u32;
    let mut v = Vec::with_capacity(40 + size as usize);
    v.extend_from_slice(&40u32.to_le_bytes()); // biSize
    v.extend_from_slice(&(w as i32).to_le_bytes());
    v.extend_from_slice(&(h as i32).to_le_bytes()); // positive = bottom-up
    v.extend_from_slice(&1u16.to_le_bytes()); // planes
    v.extend_from_slice(&32u16.to_le_bytes()); // bit count
    v.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    v.extend_from_slice(&size.to_le_bytes());
    v.extend_from_slice(&[0u8; 16]); // ppm x/y, clr used/important
    for row in (0..h).rev() {
        v.extend_from_slice(&img.bgra[row * w * 4..(row + 1) * w * 4]);
    }
    v
}

unsafe fn set_clipboard(format: u32, data: &[u8]) -> bool {
    let mem = GlobalAlloc(GMEM_MOVEABLE, data.len());
    if mem.is_null() {
        return false;
    }
    let dst = GlobalLock(mem) as *mut u8;
    if dst.is_null() {
        GlobalFree(mem);
        return false;
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
    GlobalUnlock(mem);
    if SetClipboardData(format, mem).is_null() {
        GlobalFree(mem);
        return false;
    }
    true // the clipboard owns `mem` now
}

/// Puts the image on the clipboard as a bitmap (for everything) and PNG (for apps that prefer it).
pub fn copy_to_clipboard(owner: HWND, img: &Image) -> Result<(), String> {
    let dib = to_dib(img);
    let png = encode_png(img, true).ok();
    unsafe {
        let mut opened = false;
        for _ in 0..20 {
            if OpenClipboard(owner) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if !opened {
            return Err("The clipboard is in use by another program. Please try again.".into());
        }
        EmptyClipboard();
        let ok = set_clipboard(CF_DIB as u32, &dib);
        if let Some(png) = png {
            let fmt = RegisterClipboardFormatW(wide("PNG").as_ptr());
            if fmt != 0 {
                set_clipboard(fmt, &png);
            }
        }
        CloseClipboard();
        if ok {
            Ok(())
        } else {
            Err("Couldn't put the screenshot on the clipboard.".into())
        }
    }
}

fn pictures_dir() -> Option<String> {
    unsafe {
        let mut p = null_mut();
        if SHGetKnownFolderPath(&FOLDERID_Pictures, 0, null_mut(), &mut p) < 0 {
            return None;
        }
        let s = from_wide_ptr(p);
        CoTaskMemFree(p as _);
        (!s.is_empty()).then_some(s)
    }
}

fn default_file_name() -> String {
    unsafe {
        let mut t: SYSTEMTIME = zeroed();
        GetLocalTime(&mut t);
        format!(
            "snapr_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}.png",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        )
    }
}

/// Shows a Save As dialog. `Ok(false)` means the user cancelled.
pub fn save_with_dialog(owner: HWND, img: &Image) -> Result<bool, String> {
    let mut file = [0u16; 1024];
    crate::util::copy_wstr(&mut file, &default_file_name());

    let mut filter: Vec<u16> = "PNG image (*.png)\0*.png\0".encode_utf16().collect();
    filter.push(0);
    let last = LAST_DIR.lock().ok().and_then(|g| g.clone());
    let init_dir = wide(&last.or_else(pictures_dir).unwrap_or_default());
    let title = wide("Save screenshot");
    let def_ext = wide("png");

    let path = unsafe {
        let mut ofn: OPENFILENAMEW = zeroed();
        ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.lpstrInitialDir = init_dir.as_ptr();
        ofn.lpstrTitle = title.as_ptr();
        ofn.lpstrDefExt = def_ext.as_ptr();
        ofn.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER;
        if GetSaveFileNameW(&mut ofn) == 0 {
            return Ok(false);
        }
        from_wide_ptr(file.as_ptr())
    };

    let bytes = encode_png(img, false)?;
    std::fs::write(&path, bytes).map_err(|e| format!("Couldn't save {path}:\n{e}"))?;

    if let Some(dir) = std::path::Path::new(&path).parent() {
        if let Ok(mut g) = LAST_DIR.lock() {
            *g = Some(dir.display().to_string());
        }
    }
    Ok(true)
}
