use std::ffi::c_void;
use std::ptr;

use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, GetSystemMetrics, HICON, ICONINFO, SM_CXSMICON,
};

/// Creates a crisp, 2x-supersampled 32-bit ARGB icy snowflake HICON for the tray & window.
pub fn create_snowflake_icon() -> HICON {
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON).max(32);
        let s = size as usize;

        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size;
        bmi.bmiHeader.biHeight = -size; // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let screen_dc = GetDC(ptr::null_mut());
        let mut bits_ptr: *mut c_void = ptr::null_mut();
        let hbm_color = CreateDIBSection(
            screen_dc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            ptr::null_mut(),
            0,
        );
        ReleaseDC(ptr::null_mut(), screen_dc);

        if hbm_color.is_null() || bits_ptr.is_null() {
            return ptr::null_mut();
        }

        let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u32, s * s);
        let inv_size = 1.0 / size as f32;

        // 2x2 supersampling per pixel for silky-smooth anti-aliased edges
        for py in 0..s {
            for px in 0..s {
                let mut acc_r = 0.0f32;
                let mut acc_g = 0.0f32;
                let mut acc_b = 0.0f32;
                let mut acc_a = 0.0f32;

                for sy in 0..2 {
                    for sx in 0..2 {
                        let u = ((px as f32 + (sx as f32 + 0.5) * 0.5) * inv_size) * 2.0 - 1.0;
                        let v = ((py as f32 + (sy as f32 + 0.5) * 0.5) * inv_size) * 2.0 - 1.0;
                        let (r, g, b, a) = sample_icon(u, v);
                        // Accumulate premultiplied for proper filtering
                        acc_r += r * a;
                        acc_g += g * a;
                        acc_b += b * a;
                        acc_a += a;
                    }
                }

                let a = (acc_a * 0.25).clamp(0.0, 1.0);
                let (r, g, b) = if a > 0.001 {
                    (
                        (acc_r * 0.25 / a).clamp(0.0, 1.0),
                        (acc_g * 0.25 / a).clamp(0.0, 1.0),
                        (acc_b * 0.25 / a).clamp(0.0, 1.0),
                    )
                } else {
                    (0.0, 0.0, 0.0)
                };

                // Windows 32-bit HICON expects BGRA (straight alpha)
                let a8 = (a * 255.0).round() as u32;
                let r8 = (r * 255.0).round() as u32;
                let g8 = (g * 255.0).round() as u32;
                let b8 = (b * 255.0).round() as u32;
                pixels[py * s + px] = (a8 << 24) | (r8 << 16) | (g8 << 8) | b8;
            }
        }

        // Empty 1bpp AND mask (alpha channel in hbmColor controls transparency)
        let hbm_mask = CreateBitmap(size, size, 1, 1, ptr::null());
        let icon_info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };

        let hicon = CreateIconIndirect(&icon_info);
        DeleteObject(hbm_color as HGDIOBJ);
        if !hbm_mask.is_null() {
            DeleteObject(hbm_mask as HGDIOBJ);
        }
        hicon
    }
}

/// Evaluates an icy circular badge + crisp 6-pointed crystalline snowflake in [-1, 1]^2.
fn sample_icon(x: f32, y: f32) -> (f32, f32, f32, f32) {
    let r = (x * x + y * y).sqrt();
    let badge_r = 0.94;
    let badge_alpha = smoothstep(badge_r + 0.05, badge_r - 0.03, r);
    if badge_alpha <= 0.001 {
        return (0.0, 0.0, 0.0, 0.0);
    }

    // Deep frosty midnight-blue to arctic-blue radial gradient
    let grad = (1.0 - r * 0.85).clamp(0.0, 1.0);
    let mut cr = 0.06 + 0.14 * grad;
    let mut cg = 0.16 + 0.30 * grad;
    let mut cb = 0.34 + 0.42 * grad;

    // Subtle frosted rim highlight so icon pops on dark & light taskbars
    let rim = smoothstep(0.76, 0.88, r) * smoothstep(0.96, 0.87, r);
    cr += rim * 0.45;
    cg += rim * 0.62;
    cb += rim * 0.78;

    // 6-fold rotational symmetry for the snowflake
    let mut angle = y.atan2(x);
    if angle < 0.0 {
        angle += std::f32::consts::TAU;
    }
    let sector = std::f32::consts::TAU / 6.0;
    let local_a = (angle % sector) - sector * 0.5;
    let sx = r * local_a.cos(); // distance along the arm
    let sy = (r * local_a.sin()).abs(); // perpendicular distance from arm

    // Main arm: from center (0, 0) to (0.68, 0)
    let d_main = sd_segment(sx, sy, 0.0, 0.0, 0.68, 0.0);
    // Outer chevron branch at 55 deg
    let d_b1 = sd_segment(sx, sy, 0.40, 0.0, 0.57, 0.19);
    // Inner chevron branch at 55 deg
    let d_b2 = sd_segment(sx, sy, 0.21, 0.0, 0.33, 0.13);
    // Small diamond core crystal
    let d_core = (r - 0.11).max(0.0);

    let d = d_main.min(d_b1).min(d_b2).min(d_core);

    // Soft icy cyan glow behind the snowflake
    let glow = smoothstep(0.24, 0.02, d) * 0.42;
    cr = (cr + glow * 0.35).min(1.0);
    cg = (cg + glow * 0.75).min(1.0);
    cb = (cb + glow * 1.00).min(1.0);

    // Crisp bright white-icy snowflake foreground
    let flake = smoothstep(0.068, 0.032, d);
    let fr = 0.92 + 0.08 * (1.0 - r * 0.5);
    let fg = 0.97 + 0.03 * (1.0 - r * 0.5);
    let fb = 1.0;

    cr = cr * (1.0 - flake) + fr * flake;
    cg = cg * (1.0 - flake) + fg * flake;
    cb = cb * (1.0 - flake) + fb * flake;

    (cr.min(1.0), cg.min(1.0), cb.min(1.0), badge_alpha)
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 0.0 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}
