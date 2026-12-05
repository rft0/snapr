//! The tray icon is drawn in code, so there are no resource files to ship.

use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

/// Indigo rounded square with white viewfinder corners and a centre dot.
pub fn create(size: i32) -> HICON {
    let size = size.max(16);
    let pixels = render(size as usize);
    unsafe {
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size;
        bmi.bmiHeader.biHeight = -size;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB as _;

        let mut bits = null_mut();
        let color = CreateDIBSection(null_mut(), &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if color.is_null() {
            return null_mut();
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u32, pixels.len());

        // 1bpp mask, all zero: the alpha channel of the colour bitmap does the work.
        let stride = ((size as usize + 15) / 16) * 2;
        let mask_bits = vec![0u8; stride * size as usize];
        let mask = CreateBitmap(size, size, 1, 1, mask_bits.as_ptr() as _);

        let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info);
        DeleteObject(color);
        DeleteObject(mask);
        icon
    }
}

/// Returns straight-alpha ARGB pixels, top-down.
fn render(n: usize) -> Vec<u32> {
    let s = n as f32;
    let radius = s * 0.24;
    let inset = s * 0.21;
    let arm = s * 0.25;
    let thick = (s * 0.11).max(1.6);
    let dot = s * 0.085;
    let c = s / 2.0;

    let in_bg = |x: f32, y: f32| {
        let dx = (radius - x).max(x - (s - radius)).max(0.0);
        let dy = (radius - y).max(y - (s - radius)).max(0.0);
        dx * dx + dy * dy <= radius * radius
    };
    let in_fg = |x: f32, y: f32| {
        // Fold into the top-left quadrant: all four brackets are mirror images.
        let fx = x.min(s - x);
        let fy = y.min(s - y);
        let horiz = fx >= inset && fx <= inset + arm && fy >= inset && fy <= inset + thick;
        let vert = fx >= inset && fx <= inset + thick && fy >= inset && fy <= inset + arm;
        let centre = (x - c).powi(2) + (y - c).powi(2) <= dot * dot;
        horiz || vert || centre
    };

    const SS: usize = 4;
    let mut out = vec![0u32; n * n];
    for py in 0..n {
        for px in 0..n {
            let (mut a, mut r, mut g, mut b) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = px as f32 + (sx as f32 + 0.5) / SS as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / SS as f32;
                    if !in_bg(x, y) {
                        continue;
                    }
                    let (cr, cg, cb) = if in_fg(x, y) {
                        (255.0, 255.0, 255.0)
                    } else {
                        // Vertical gradient: #6D6AF7 -> #4338CA
                        let t = y / s;
                        (109.0 + (67.0 - 109.0) * t, 106.0 + (56.0 - 106.0) * t, 247.0 + (202.0 - 247.0) * t)
                    };
                    a += 1.0;
                    r += cr;
                    g += cg;
                    b += cb;
                }
            }
            if a > 0.0 {
                let alpha = (a / (SS * SS) as f32 * 255.0).round() as u32;
                let (r, g, b) = ((r / a) as u32, (g / a) as u32, (b / a) as u32);
                out[py * n + px] = alpha << 24 | r << 16 | g << 8 | b;
            }
        }
    }
    out
}
