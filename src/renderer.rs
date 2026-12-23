use std::ptr;
use windows_sys::Win32::Foundation::{HWND, POINT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

use crate::frost::{FrostAtlas, FrostSprite};
use crate::snow::{SnowSystem, DRIFT_STEP};
use crate::tracker::{RectI, TrackedWindow};

/// Direct DIBSection-backed 32-bit premultiplied BGRA framebuffer.
pub struct OverlayRenderer {
    pub width: i32,
    pub height: i32,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u32,
    len: usize,
}

impl OverlayRenderer {
    pub fn new(width: i32, height: i32) -> Result<Self, &'static str> {
        unsafe {
            let screen_dc = GetDC(ptr::null_mut());
            if screen_dc.is_null() {
                return Err("GetDC failed");
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            ReleaseDC(ptr::null_mut(), screen_dc);
            if mem_dc.is_null() {
                return Err("CreateCompatibleDC failed");
            }

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = width;
            // Negative height = top-down DIB
            bmi.bmiHeader.biHeight = -height;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let mut bits_ptr: *mut std::ffi::c_void = ptr::null_mut();
            let bitmap = CreateDIBSection(
                mem_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits_ptr,
                ptr::null_mut(),
                0,
            );
            if bitmap.is_null() || bits_ptr.is_null() {
                DeleteDC(mem_dc);
                return Err("CreateDIBSection failed");
            }

            let old_obj = SelectObject(mem_dc, bitmap as HGDIOBJ);
            let len = (width as usize) * (height as usize);

            Ok(Self {
                width,
                height,
                mem_dc,
                bitmap,
                old_obj,
                bits: bits_ptr as *mut u32,
                len,
            })
        }
    }

    #[inline]
    fn buffer_mut(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.len) }
    }

    pub fn clear(&mut self) {
        self.buffer_mut().fill(0);
    }

    pub fn render(
        &mut self,
        windows: &[TrackedWindow],
        suppressed: &[RectI],
        snow: &SnowSystem,
        frost: &FrostAtlas,
        snow_enabled: bool,
        frost_enabled: bool,
    ) {
        self.clear();

        // Draw windows from back-to-front, clipping each against windows in front of it
        // (`windows[..idx]` are higher in Z-order) and any suppressed monitors.
        for (idx, win) in windows.iter().enumerate().rev() {
            let occluders = &windows[..idx];

            if frost_enabled {
                if let Some(state) = snow.drifts.get(&win.hwnd) {
                    if state.frost_level > 0.01 {
                        self.draw_window_frost(
                            win.rect,
                            occluders,
                            suppressed,
                            frost,
                            state.frost_level,
                        );
                    }
                }
            }

            if snow_enabled {
                if let Some(state) = snow.drifts.get(&win.hwnd) {
                    self.draw_window_snowdrift(win.rect, occluders, suppressed, &state.heights);
                }
            }
        }

        // Falling snow on top of everything (clipped out of suppressed monitors)
        if snow_enabled {
            for flake in &snow.flakes {
                self.draw_snowflake(flake.x, flake.y, flake.radius, flake.alpha, suppressed);
            }
        }
    }

    pub fn present(&self, hwnd: HWND, origin_x: i32, origin_y: i32) -> bool {
        let dst_pos = POINT {
            x: origin_x,
            y: origin_y,
        };
        let size = SIZE {
            cx: self.width,
            cy: self.height,
        };
        let src_pos = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        unsafe {
            // Pass NULL for hdcDst (default display format) to avoid acquiring/releasing
            // the global desktop screen DC every frame while DWM is compositing.
            UpdateLayeredWindow(
                hwnd,
                ptr::null_mut(),
                &dst_pos,
                &size,
                self.mem_dc,
                &src_pos,
                0,
                &blend,
                ULW_ALPHA,
            ) != 0
        }
    }

    fn draw_window_frost(
        &mut self,
        rect: RectI,
        occluders: &[TrackedWindow],
        suppressed: &[RectI],
        frost: &FrostAtlas,
        opacity: f32,
    ) {
        let w = rect.width();
        let h = rect.height();
        if w < 120 || h < 80 {
            return;
        }

        // Inset slightly so frost sits cleanly inside the window's rounded border
        let inset = 1;
        let left = rect.left + inset;
        let top = rect.top + inset;
        let right = rect.right - inset;
        let bottom = rect.bottom - inset;

        let max_cw = (w / 2).max(1);
        let max_ch = (h / 2).max(1);

        // Bottom-left & bottom-right corners (strongest, matching the screenshot!)
        self.blit_frost_corner(
            &frost.bottom_left,
            left,
            bottom - frost.bottom_left.height.min(max_ch as usize) as i32,
            frost.bottom_left.width.min(max_cw as usize),
            frost.bottom_left.height.min(max_ch as usize),
            0,
            frost.bottom_left.height - frost.bottom_left.height.min(max_ch as usize),
            occluders,
            suppressed,
            opacity,
        );

        let br_w = frost.bottom_right.width.min(max_cw as usize);
        let br_h = frost.bottom_right.height.min(max_ch as usize);
        self.blit_frost_corner(
            &frost.bottom_right,
            right - br_w as i32,
            bottom - br_h as i32,
            br_w,
            br_h,
            frost.bottom_right.width - br_w,
            frost.bottom_right.height - br_h,
            occluders,
            suppressed,
            opacity,
        );

        // Top-left & top-right corners (slightly subtler so title bar buttons stay crisp)
        let tl_w = frost.top_left.width.min(max_cw as usize);
        let tl_h = frost.top_left.height.min(max_ch as usize);
        self.blit_frost_corner(
            &frost.top_left,
            left,
            top,
            tl_w,
            tl_h,
            0,
            0,
            occluders,
            suppressed,
            opacity * 0.62,
        );

        let tr_w = frost.top_right.width.min(max_cw as usize);
        let tr_h = frost.top_right.height.min(max_ch as usize);
        self.blit_frost_corner(
            &frost.top_right,
            right - tr_w as i32,
            top,
            tr_w,
            tr_h,
            frost.top_right.width - tr_w,
            0,
            occluders,
            suppressed,
            opacity * 0.62,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_frost_corner(
        &mut self,
        sprite: &FrostSprite,
        dst_x: i32,
        dst_y: i32,
        copy_w: usize,
        copy_h: usize,
        src_x0: usize,
        src_y0: usize,
        occluders: &[TrackedWindow],
        suppressed: &[RectI],
        opacity: f32,
    ) {
        let fb_w = self.width;
        let fb_h = self.height;
        let op_u32 = (opacity.clamp(0.0, 1.0) * 256.0) as u32;
        if op_u32 == 0 {
            return;
        }

        let buf = self.buffer_mut();

        for sy in 0..copy_h {
            let py = dst_y + sy as i32;
            if py < 0 || py >= fb_h {
                continue;
            }

            let row_offset = (py as usize) * (fb_w as usize);
            let src_row = (src_y0 + sy) * sprite.width;

            // Collect horizontal occluded intervals on this scanline
            for sx in 0..copy_w {
                let px = dst_x + sx as i32;
                if px < 0 || px >= fb_w {
                    continue;
                }

                let sp = sprite.pixels[src_row + src_x0 + sx];
                if sp[3] == 0 {
                    continue;
                }

                // Skip if covered by a foreground window or suppressed monitor
                if is_occluded(px, py, occluders, suppressed) {
                    continue;
                }

                let sa = ((sp[3] as u32 * op_u32) >> 8).min(255);
                if sa == 0 {
                    continue;
                }

                let idx = row_offset + px as usize;
                buf[idx] = blend_straight_over_premul(buf[idx], sp[0], sp[1], sp[2], sa);
            }
        }
    }

    fn draw_window_snowdrift(
        &mut self,
        rect: RectI,
        occluders: &[TrackedWindow],
        suppressed: &[RectI],
        heights: &[f32],
    ) {
        if heights.is_empty() || rect.top <= 1 {
            return;
        }

        let fb_w = self.width;
        let fb_h = self.height;
        let win_w = rect.width();
        let corner_pad = 4; // Stay just inside Windows 11 rounded top corners
        let taper_w = 22.0; // Smooth horizontal fade distance at both ends
        let x_start = (rect.left + corner_pad).max(0);
        let x_end = (rect.right - corner_pad).min(fb_w);
        if x_start >= x_end {
            return;
        }

        let buf = self.buffer_mut();

        for px in x_start..x_end {
            if is_occluded(px, rect.top, occluders, suppressed) {
                continue;
            }

            let rel_x = px - rect.left;
            let bin_f = rel_x as f32 / DRIFT_STEP as f32;
            let b0 = (bin_f.floor() as usize).min(heights.len() - 1);
            let b1 = (b0 + 1).min(heights.len() - 1);
            let frac = bin_f - bin_f.floor();
            let mut h = heights[b0] * (1.0 - frac) + heights[b1] * frac;

            // Smooth rounded taper near the left and right top corners
            let dist_edge = (rel_x - corner_pad).min(win_w - corner_pad - rel_x);
            let edge_fade = if (dist_edge as f32) < taper_w {
                let t = (dist_edge as f32 / taper_w).clamp(0.0, 1.0);
                let s = t * t * (3.0 - 2.0 * t);
                h *= s;
                s
            } else {
                1.0
            };

            if h <= 0.02 || edge_fade <= 0.01 {
                continue;
            }

            // Fade opacity smoothly as snow height shrinks to zero so there is never a hard step
            let height_fade = (h / 1.2).clamp(0.0, 1.0);
            let end_alpha = edge_fade * height_fade;

            // Draw snow column from (rect.top - h) down to (rect.top + 1)
            let top_f = rect.top as f32 - h;
            let y_min = (top_f.floor() as i32).max(0);
            let y_max = (rect.top + 1).min(fb_h - 1);

            for py in y_min..=y_max {
                if is_occluded(px, py, occluders, suppressed) {
                    continue;
                }

                // Soft anti-aliased top edge of snowdrift
                let cov = if (py as f32) < top_f {
                    (1.0 - (top_f - py as f32)).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if cov <= 0.01 {
                    continue;
                }

                // Vertical shading: crisp bright snow on top, soft icy-blue shadow at base
                let depth = ((py as f32 - top_f) / h.max(1.0)).clamp(0.0, 1.0);
                let (r, g, b, base_a) = if py > rect.top {
                    // Subtle 1px contact lip overlapping the very top of the window
                    (175u8, 198u8, 228u8, 175.0 * end_alpha)
                } else {
                    let r = (244.0 - depth * 42.0) as u8;
                    let g = (249.0 - depth * 32.0) as u8;
                    let b = (255.0 - depth * 12.0) as u8;
                    (r, g, b, 245.0 * end_alpha)
                };

                let sa = (cov * base_a) as u32;
                if sa == 0 {
                    continue;
                }
                let idx = (py as usize) * (fb_w as usize) + (px as usize);
                buf[idx] = blend_straight_over_premul(buf[idx], b, g, r, sa);
            }
        }
    }

    fn draw_snowflake(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        alpha: f32,
        suppressed: &[RectI],
    ) {
        let fb_w = self.width;
        let fb_h = self.height;
        let r_ceil = (radius + 1.0).ceil() as i32;
        let ix0 = (cx.floor() as i32 - r_ceil).max(0);
        let ix1 = (cx.ceil() as i32 + r_ceil).min(fb_w - 1);
        let iy0 = (cy.floor() as i32 - r_ceil).max(0);
        let iy1 = (cy.ceil() as i32 + r_ceil).min(fb_h - 1);

        let buf = self.buffer_mut();

        for py in iy0..=iy1 {
            let dy = py as f32 + 0.5 - cy;
            let row = (py as usize) * (fb_w as usize);
            for px in ix0..=ix1 {
                if is_suppressed(px, py, suppressed) {
                    continue;
                }
                let dx = px as f32 + 0.5 - cx;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist >= radius + 0.8 {
                    continue;
                }
                let edge = ((radius + 0.8 - dist) / 1.1).clamp(0.0, 1.0);
                let sa = (edge * alpha * 255.0) as u32;
                if sa == 0 {
                    continue;
                }
                let idx = row + px as usize;
                buf[idx] = blend_straight_over_premul(buf[idx], 255, 246, 238, sa);
            }
        }
    }
}

impl Drop for OverlayRenderer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.old_obj);
            DeleteObject(self.bitmap as HGDIOBJ);
            DeleteDC(self.mem_dc);
        }
    }
}

#[inline]
fn is_suppressed(x: i32, y: i32, suppressed: &[RectI]) -> bool {
    for r in suppressed {
        if r.contains(x, y) {
            return true;
        }
    }
    false
}

#[inline]
fn is_occluded(x: i32, y: i32, occluders: &[TrackedWindow], suppressed: &[RectI]) -> bool {
    if is_suppressed(x, y, suppressed) {
        return true;
    }
    for w in occluders {
        if w.rect.contains(x, y) {
            return true;
        }
    }
    false
}

/// Blends straight-alpha source (b, g, r, sa) over premultiplied BGRA dst pixel.
#[inline]
fn blend_straight_over_premul(dst: u32, sb: u8, sg: u8, sr: u8, sa: u32) -> u32 {
    let pb = (sb as u32 * sa) / 255;
    let pg = (sg as u32 * sa) / 255;
    let pr = (sr as u32 * sa) / 255;

    if dst == 0 {
        return (sa << 24) | (pr << 16) | (pg << 8) | pb;
    }

    let inv = 255 - sa;
    let db = dst & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let da = (dst >> 24) & 0xFF;

    let ob = (pb + (db * inv) / 255).min(255);
    let og = (pg + (dg * inv) / 255).min(255);
    let or = (pr + (dr * inv) / 255).min(255);
    let oa = (sa + (da * inv) / 255).min(255);

    (oa << 24) | (or << 16) | (og << 8) | ob
}
