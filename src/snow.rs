use std::collections::HashMap;
use crate::rng::Rng;
use crate::tracker::{RectI, TrackedWindow};

pub const DRIFT_STEP: i32 = 2; // 1 height sample per 2 horizontal pixels
pub const MAX_DRIFT_HEIGHT: f32 = 13.0;

#[derive(Clone, Copy)]
pub struct Snowflake {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub radius: f32,
    pub alpha: f32,
    pub phase: f32,
    pub freq: f32,
}

pub struct WindowSnowState {
    pub last_rect: RectI,
    /// Snow height (in pixels) along the top border, sampled every DRIFT_STEP px.
    pub heights: Vec<f32>,
    /// 0.0..=1.0 gradual frost creep-in for newly appeared windows.
    pub frost_level: f32,
    pub seen_frame: u64,
}

pub struct SnowSystem {
    pub width: i32,
    pub height: i32,
    pub flakes: Vec<Snowflake>,
    pub drifts: HashMap<isize, WindowSnowState>,
    rng: Rng,
    frame: u64,
    time: f32,
}

impl SnowSystem {
    pub fn new(width: i32, height: i32, flake_count: usize) -> Self {
        let mut rng = Rng::new(0x5EED_C0DE_2026);
        let mut flakes = Vec::with_capacity(flake_count);
        for _ in 0..flake_count {
            flakes.push(spawn_flake(&mut rng, width as f32, height as f32, true));
        }
        Self {
            width,
            height,
            flakes,
            drifts: HashMap::new(),
            rng,
            frame: 0,
            time: 0.0,
        }
    }

    pub fn clear_snow(&mut self) {
        for state in self.drifts.values_mut() {
            for h in &mut state.heights {
                *h = 0.0;
            }
            state.frost_level = 0.0;
        }
    }

    pub fn resize(&mut self, width: i32, height: i32, flake_count: usize) {
        self.width = width;
        self.height = height;
        self.drifts.clear();
        self.flakes.clear();
        self.flakes.reserve(flake_count);
        for _ in 0..flake_count {
            self.flakes
                .push(spawn_flake(&mut self.rng, width as f32, height as f32, true));
        }
    }

    pub fn update(&mut self, dt: f32, windows: &[TrackedWindow], snow_enabled: bool) {
        self.frame += 1;
        self.time += dt;

        // 1. Sync per-window snowdrifts & frost level
        for win in windows {
            let bins = ((win.rect.width().max(1) + DRIFT_STEP - 1) / DRIFT_STEP) as usize;
            let entry = self.drifts.entry(win.hwnd).or_insert_with(|| {
                // Start with a thin natural snow lip so the effect is visible immediately
                let mut heights = vec![0.0f32; bins];
                for (i, h) in heights.iter_mut().enumerate() {
                    let t = i as f32 / bins.max(1) as f32;
                    let edge_taper = (t * 14.0).min(1.0).min(((1.0 - t) * 14.0).min(1.0));
                    let wave = 0.65
                        + 0.25 * (i as f32 * 0.13).sin()
                        + 0.15 * (i as f32 * 0.31 + 1.7).cos();
                    *h = (2.6 * wave * edge_taper).max(0.0);
                }
                WindowSnowState {
                    last_rect: win.rect,
                    heights,
                    frost_level: 0.25,
                    seen_frame: self.frame,
                }
            });

            entry.seen_frame = self.frame;
            entry.frost_level = (entry.frost_level + dt * 0.28).min(1.0);

            // Detect fast movement or resize -> shake off some snow!
            let dx = (win.rect.left - entry.last_rect.left).abs();
            let dy = (win.rect.top - entry.last_rect.top).abs();
            if entry.heights.len() != bins {
                entry.heights.resize(bins, 1.5);
            } else if dx + dy > 18 {
                let shake = ((dx + dy) as f32 * 0.015).min(0.65);
                for h in &mut entry.heights {
                    *h *= 1.0 - shake;
                }
            }
            entry.last_rect = win.rect;

            // Gentle avalanche / smoothing pass so snowdrifts look pillowy and natural
            if self.frame % 3 == 0 && entry.heights.len() >= 3 {
                for i in 1..entry.heights.len() - 1 {
                    let avg = (entry.heights[i - 1] + entry.heights[i] * 2.0 + entry.heights[i + 1])
                        * 0.25;
                    entry.heights[i] = entry.heights[i] * 0.82 + avg * 0.18;
                }
            }
        }

        // Remove closed/hidden windows
        let cur_frame = self.frame;
        self.drifts.retain(|_, v| v.seen_frame == cur_frame);

        if !snow_enabled {
            return;
        }

        // 2. Update falling snowflakes and collide with topmost visible window top-edges
        let wind = (self.time * 0.27).sin() * 14.0;
        let wf = self.width as f32;
        let hf = self.height as f32;

        for flake in &mut self.flakes {
            let sway = (self.time * flake.freq + flake.phase).sin() * 16.0;
            let prev_y = flake.y;
            flake.x += (flake.vx + wind + sway) * dt;
            flake.y += flake.vy * dt;

            // Wrap horizontally
            if flake.x < -8.0 {
                flake.x += wf + 16.0;
            } else if flake.x > wf + 8.0 {
                flake.x -= wf + 16.0;
            }

            // Check collision with visible window top edges (front-to-back Z-order)
            let fx = flake.x as i32;
            let fy = flake.y as i32;
            let mut landed = false;

            for (idx, win) in windows.iter().enumerate() {
                // Skip windows whose top is above screen
                if win.rect.top <= 2 {
                    continue;
                }
                if fx >= win.rect.left + 6 && fx < win.rect.right - 6 {
                    // Check if the flake crossed the top edge of this window
                    if prev_y <= (win.rect.top + 3) as f32 && flake.y >= (win.rect.top - 3) as f32 {
                        // Make sure no higher-Z window occludes this point
                        let occluded = windows[..idx]
                            .iter()
                            .any(|front| front.rect.contains(fx, win.rect.top));
                        if !occluded {
                            // Deposit snow into the heightmap!
                            if let Some(state) = self.drifts.get_mut(&win.hwnd) {
                                let bin = ((fx - win.rect.left) / DRIFT_STEP) as usize;
                                if bin < state.heights.len() {
                                    let amount = 0.55 + flake.radius * 0.35;
                                    // Spread smoothly across neighboring bins
                                    for offset in -2i32..=2 {
                                        let b = bin as i32 + offset;
                                        if b >= 0 && (b as usize) < state.heights.len() {
                                            let w = match offset.abs() {
                                                0 => 1.0,
                                                1 => 0.65,
                                                _ => 0.3,
                                            };
                                            let target = state.heights[b as usize] + amount * w;
                                            state.heights[b as usize] =
                                                target.min(MAX_DRIFT_HEIGHT);
                                        }
                                    }
                                }
                            }
                            landed = true;
                            break;
                        }
                    }
                }
                // If flake is already inside a front window, don't let it land on a hidden top edge behind it
                if win.rect.contains(fx, fy) {
                    break;
                }
            }

            if landed || flake.y > hf + 8.0 {
                *flake = spawn_flake(&mut self.rng, wf, hf, false);
            }
        }
    }
}

fn spawn_flake(rng: &mut Rng, w: f32, h: f32, random_y: bool) -> Snowflake {
    let radius = rng.range_f32(1.0, 2.8);
    let speed_scale = 0.55 + (radius / 2.8) * 0.75;
    Snowflake {
        x: rng.range_f32(0.0, w),
        y: if random_y {
            rng.range_f32(0.0, h)
        } else {
            rng.range_f32(-18.0, -2.0)
        },
        vx: rng.range_f32(-8.0, 8.0),
        vy: rng.range_f32(28.0, 62.0) * speed_scale,
        radius,
        alpha: rng.range_f32(0.45, 0.95),
        phase: rng.range_f32(0.0, std::f32::consts::TAU),
        freq: rng.range_f32(0.8, 2.1),
    }
}
