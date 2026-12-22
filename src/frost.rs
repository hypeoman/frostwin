use crate::rng::Rng;

/// Pre-rendered procedural corner frost sprite (alpha + icy tint).
/// Stored as straight-alpha RGBA bytes (or premultiplied BGRA? We store
/// `(r, g, b, a)` as `u8` so we can scale opacity dynamically per window).
pub struct FrostSprite {
    pub width: usize,
    pub height: usize,
    /// Packed [b, g, r, a] per pixel (straight alpha, 0..=255).
    pub pixels: Vec<[u8; 4]>,
}

pub struct FrostAtlas {
    pub top_left: FrostSprite,
    pub top_right: FrostSprite,
    pub bottom_left: FrostSprite,
    pub bottom_right: FrostSprite,
}

impl FrostAtlas {
    pub fn generate() -> Self {
        // Each corner gets its own unique procedural ice pattern so windows
        // look organic and never mirrored/repetitive.
        let w = 230;
        let h = 155;
        Self {
            top_left: generate_corner(w, h, false, false, 0xA11C_E001),
            top_right: generate_corner(w, h, true, false, 0xB22D_F002),
            bottom_left: generate_corner(w, h, false, true, 0xC33E_0003),
            bottom_right: generate_corner(w, h, true, true, 0xD44F_1004),
        }
    }
}

#[inline]
fn hash2d(x: i32, y: i32, seed: u32) -> f32 {
    let mut n = (x.wrapping_mul(374_761_393))
        .wrapping_add(y.wrapping_mul(668_265_263))
        .wrapping_add((seed as i32).wrapping_mul(1_274_126_177)) as u32;
    n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
    ((n ^ (n >> 16)) & 0x00FF_FFFF) as f32 / 16_777_215.0
}

fn value_noise(x: f32, y: f32, seed: u32) -> f32 {
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let xf = x - xi as f32;
    let yf = y - yi as f32;
    let u = xf * xf * (3.0 - 2.0 * xf);
    let v = yf * yf * (3.0 - 2.0 * yf);

    let a = hash2d(xi, yi, seed);
    let b = hash2d(xi + 1, yi, seed);
    let c = hash2d(xi, yi + 1, seed);
    let d = hash2d(xi + 1, yi + 1, seed);

    let ab = a + (b - a) * u;
    let cd = c + (d - c) * u;
    ab + (cd - ab) * v
}

fn fbm(x: f32, y: f32, seed: u32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 0.55;
    let mut freq = 1.0;
    for oct in 0..4u32 {
        sum += amp * value_noise(x * freq, y * freq, seed.wrapping_add(oct * 101));
        freq *= 2.05;
        amp *= 0.5;
    }
    sum
}

/// Generates a frost texture anchored at `(0, 0)` (top-left) and flips it as needed.
fn generate_corner(
    width: usize,
    height: usize,
    flip_x: bool,
    flip_y: bool,
    seed: u64,
) -> FrostSprite {
    let mut rng = Rng::new(seed);
    let mut intensity = vec![0.0f32; width * height];
    let mut crystal = vec![0.0f32; width * height];

    let wf = width as f32;
    let hf = height as f32;
    let seed32 = (seed & 0xFFFF_FFFF) as u32;

    // 1. Base frosted haze & fine icy speckle along the corner and edges
    for y in 0..height {
        let ny = y as f32 / hf;
        for x in 0..width {
            let nx = x as f32 / wf;

            // Distance from corner (0,0) and from both edges (nx=0, ny=0)
            let corner_d = (nx * nx + ny * ny).sqrt();
            let edge_x = (1.0 - nx * 1.15).clamp(0.0, 1.0);
            let edge_y = (1.0 - ny * 1.25).clamp(0.0, 1.0);

            let n_low = fbm(x as f32 * 0.032, y as f32 * 0.032, seed32);
            let n_high = fbm(x as f32 * 0.14, y as f32 * 0.14, seed32.wrapping_add(777));

            // Organic corner vignette + creeping edge frost
            let corner_mask = (1.0 - corner_d * (1.05 + 0.35 * (1.0 - n_low))).clamp(0.0, 1.0);
            let edge_creep = (edge_x.powf(3.2) * (1.0 - ny).powf(0.8)
                + edge_y.powf(3.2) * (1.0 - nx).powf(0.8))
                * 0.55;

            let base = (corner_mask.powf(1.55) * 0.52 + edge_creep * 0.35)
                * (0.45 + 0.85 * n_low)
                * (0.65 + 0.55 * n_high);

            // Crisp rime grain (tiny crystalline frost speckles)
            let grain_raw = hash2d(x as i32, y as i32, seed32.wrapping_add(9999));
            let grain = if grain_raw > 0.78 {
                ((grain_raw - 0.78) / 0.22) * (corner_mask.powf(1.2) * 0.7 + edge_creep * 0.5)
            } else {
                0.0
            };

            intensity[y * width + x] = (base + grain * 0.65).clamp(0.0, 1.0);
        }
    }

    // 2. Crystalline frost needles / frozen glass scratches radiating from edges & corner
    let draw_needle = |buf: &mut [f32],
                       x0: f32,
                       y0: f32,
                       angle: f32,
                       len: f32,
                       strength: f32,
                       w: usize,
                       h: usize| {
        let steps = (len * 1.6).ceil() as i32;
        if steps <= 0 {
            return;
        }
        let dx = angle.cos();
        let dy = angle.sin();
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let px = x0 + dx * (t * len);
            let py = y0 + dy * (t * len);
            let ix = px.round() as i32;
            let iy = py.round() as i32;
            if ix < 0 || iy < 0 || ix >= w as i32 || iy >= h as i32 {
                break;
            }
            // Fade smoothly along the needle tip and with distance from corner
            let nx = ix as f32 / w as f32;
            let ny = iy as f32 / h as f32;
            let radial = (1.0 - (nx * nx + ny * ny).sqrt() * 0.98).clamp(0.0, 1.0);
            let tip_fade = (1.0 - t).powf(0.75) * (0.35 + 0.65 * radial);
            let val = strength * tip_fade;

            let idx = iy as usize * w + ix as usize;
            if val > buf[idx] {
                buf[idx] = val;
            }
            // Subtle 1px anti-aliased neighbor halo
            if ix + 1 < w as i32 {
                let idx2 = iy as usize * w + (ix + 1) as usize;
                buf[idx2] = buf[idx2].max(val * 0.35);
            }
        }
    };

    // Main ice needles starting near the corner & both borders
    for _ in 0..175 {
        let mode = rng.next_f32();
        let (sx, sy, base_angle) = if mode < 0.45 {
            // Near the corner
            let sx = rng.range_f32(0.0, wf * 0.38);
            let sy = rng.range_f32(0.0, hf * 0.38);
            (sx, sy, rng.range_f32(-0.4, 2.0))
        } else if mode < 0.75 {
            // Along top edge
            let sx = rng.range_f32(0.0, wf * 0.85);
            let sy = rng.range_f32(0.0, hf * 0.14);
            (sx, sy, rng.range_f32(0.25, 2.85))
        } else {
            // Along side edge
            let sx = rng.range_f32(0.0, wf * 0.14);
            let sy = rng.range_f32(0.0, hf * 0.85);
            (sx, sy, rng.range_f32(-1.1, 1.4))
        };

        let len = rng.range_f32(16.0, 78.0);
        let strength = rng.range_f32(0.28, 0.82);
        draw_needle(&mut crystal, sx, sy, base_angle, len, strength, width, height);

        // Delicate frost fern branches splitting at +/- 35..60 degrees
        let branches = rng.range_usize(1, 4);
        for _ in 0..branches {
            let frac = rng.range_f32(0.18, 0.72);
            let bx = sx + base_angle.cos() * len * frac;
            let by = sy + base_angle.sin() * len * frac;
            let sign = if rng.next_f32() < 0.5 { 1.0 } else { -1.0 };
            let branch_angle = base_angle + sign * rng.range_f32(0.45, 1.05);
            let branch_len = len * rng.range_f32(0.22, 0.52);
            draw_needle(
                &mut crystal,
                bx,
                by,
                branch_angle,
                branch_len,
                strength * 0.72,
                width,
                height,
            );
        }
    }

    // 3. Combine haze + crystals into BGRA pixels with icy tint
    let mut pixels = vec![[0u8; 4]; width * height];
    for y in 0..height {
        let dy = if flip_y { height - 1 - y } else { y };
        for x in 0..width {
            let dx = if flip_x { width - 1 - x } else { x };
            let idx = y * width + x;

            let haze = intensity[idx];
            let crys = crystal[idx];
            let combined = (haze * 0.75 + crys * 0.85).clamp(0.0, 1.0);

            // Fade smoothly to 0 at the inner bounding box edges so there is never a hard seam
            let edge_fade_x = ((width - 1 - x) as f32 / 24.0).clamp(0.0, 1.0);
            let edge_fade_y = ((height - 1 - y) as f32 / 24.0).clamp(0.0, 1.0);
            let a_f = (combined * edge_fade_x * edge_fade_y * 0.72).clamp(0.0, 0.85);
            let a = (a_f * 255.0) as u8;

            // Color: bright icy-white on crystals, cool frosty blue-white in haze
            let c_mix = crys.clamp(0.0, 1.0);
            let r = (205.0 + 50.0 * c_mix).min(255.0) as u8;
            let g = (224.0 + 31.0 * c_mix).min(255.0) as u8;
            let b = (246.0 + 9.0 * c_mix).min(255.0) as u8;

            pixels[dy * width + dx] = [b, g, r, a];
        }
    }

    FrostSprite {
        width,
        height,
        pixels,
    }
}
