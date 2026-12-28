//! Shared vector renderer for the "origami honeycomb" Agent Hub identity.
//!
//! Coordinates use a 36×36 design grid. Every output pixel is sampled on a
//! 4×4 grid, so the same geometry works for tray icons, window icons and the
//! multi-resolution Windows `.ico` asset without resampling a bitmap.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconState {
    Normal,
    Alert,
    Paused,
}

const SAMPLES_PER_AXIS: u32 = 4;
const TOP_HEX_CENTER: (f32, f32) = (18.0, 12.85);
const LOWER_LEFT_HEX_CENTER: (f32, f32) = (12.05, 23.15);
const LOWER_RIGHT_HEX_CENTER: (f32, f32) = (23.95, 23.15);
const HEX_RADIUS: f32 = 6.0;
const BADGE_CENTER: (f32, f32) = (25.5, 10.0);

type Color = [f32; 3];

/// Straight-alpha RGBA bytes in row-major order for one of the three states.
pub fn rgba_for(state: IconState, size: u32) -> Vec<u8> {
    let dimension = size as usize;
    if dimension == 0 {
        return Vec::new();
    }
    let mut rgba = Vec::with_capacity(dimension * dimension * 4);
    let sample_count = (SAMPLES_PER_AXIS * SAMPLES_PER_AXIS) as f32;
    for y in 0..dimension {
        for x in 0..dimension {
            let mut sum = [0.0f32; 3];
            let mut covered = 0u32;
            for sub_y in 0..SAMPLES_PER_AXIS {
                for sub_x in 0..SAMPLES_PER_AXIS {
                    let px = (x as f32 + (sub_x as f32 + 0.5) / SAMPLES_PER_AXIS as f32) * 36.0
                        / size as f32;
                    let py = (y as f32 + (sub_y as f32 + 0.5) / SAMPLES_PER_AXIS as f32) * 36.0
                        / size as f32;
                    if let Some(color) = sample(state, px, py) {
                        covered += 1;
                        for channel in 0..3 {
                            sum[channel] += color[channel];
                        }
                    }
                }
            }
            if covered == 0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let color_count = covered as f32;
            for channel in sum {
                rgba.push((channel / color_count).round().clamp(0.0, 255.0) as u8);
            }
            rgba.push((covered as f32 / sample_count * 255.0).round() as u8);
        }
    }
    rgba
}

fn sample(state: IconState, x: f32, y: f32) -> Option<Color> {
    // The rounded square is the silhouette for all three states. The alert
    // badge is deliberately placed inside its rounded corner.
    if !inside_rounded_rect(x, y, 1.0, 1.0, 35.0, 35.0, 10.0) {
        return None;
    }
    Some(match state {
        IconState::Normal => normal_art(x, y),
        IconState::Alert => alert_art(x, y),
        IconState::Paused => paused_art(x, y),
    })
}

fn normal_art(x: f32, y: f32) -> Color {
    let background = lerp_color(
        [10.0, 107.0, 87.0],
        [14.0, 143.0, 116.0],
        diagonal_fraction(x, y),
    );
    honeycomb_color(x, y).unwrap_or(background)
}

fn alert_art(x: f32, y: f32) -> Color {
    let distance = ((x - BADGE_CENTER.0).powi(2) + (y - BADGE_CENTER.1).powi(2)).sqrt();
    if distance <= 4.0 {
        [214.0, 52.0, 48.0]
    } else if distance <= 5.9 {
        [255.0, 255.0, 255.0]
    } else if distance <= 6.3 {
        // A hairline dark edge keeps the white ring readable over the amber
        // master cell without overpowering the honeycomb at 16 px.
        [6.0, 61.0, 50.0]
    } else {
        normal_art(x, y)
    }
}

fn paused_art(x: f32, y: f32) -> Color {
    let background = lerp_color(
        [71.0, 43.0, 20.0],
        [161.0, 98.0, 34.0],
        diagonal_fraction(x, y),
    );
    if inside_rounded_rect(x, y, 9.9, 9.4, 16.3, 26.6, 2.8)
        || inside_rounded_rect(x, y, 19.7, 9.4, 26.1, 26.6, 2.8)
    {
        [255.0, 246.0, 226.0]
    } else {
        background
    }
}

fn honeycomb_color(x: f32, y: f32) -> Option<Color> {
    if inside_pointy_hex(x, y, TOP_HEX_CENTER, HEX_RADIUS) {
        return Some(if x < TOP_HEX_CENTER.0 {
            [255.0, 211.0, 106.0]
        } else {
            [244.0, 185.0, 66.0]
        });
    }
    for center in [LOWER_LEFT_HEX_CENTER, LOWER_RIGHT_HEX_CENTER] {
        if inside_pointy_hex(x, y, center, HEX_RADIUS) {
            return Some(if x < center.0 {
                [247.0, 252.0, 248.0]
            } else {
                [227.0, 239.0, 233.0]
            });
        }
    }
    None
}

fn diagonal_fraction(x: f32, y: f32) -> f32 {
    ((x + y - 2.0) / 68.0).clamp(0.0, 1.0)
}

fn lerp_color(from: Color, to: Color, amount: f32) -> Color {
    [
        from[0] + (to[0] - from[0]) * amount,
        from[1] + (to[1] - from[1]) * amount,
        from[2] + (to[2] - from[2]) * amount,
    ]
}

fn inside_pointy_hex(x: f32, y: f32, center: (f32, f32), radius: f32) -> bool {
    let dx = (x - center.0).abs();
    let dy = (y - center.1).abs();
    dx <= radius * 3.0f32.sqrt() / 2.0 && dy <= radius - dx / 3.0f32.sqrt()
}

fn inside_rounded_rect(
    x: f32,
    y: f32,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
) -> bool {
    let half_width = (right - left) / 2.0;
    let half_height = (bottom - top) / 2.0;
    let qx = (x - (left + half_width)).abs() - (half_width - radius);
    let qy = (y - (top + half_height)).abs() - (half_height - radius);
    let outside = qx.max(0.0).powi(2) + qy.max(0.0).powi(2);
    outside.sqrt() + qx.max(qy).min(0.0) <= radius
}

#[cfg(test)]
mod tests {
    use super::{IconState, rgba_for};

    #[test]
    fn renderer_supports_arbitrary_nonzero_sizes() {
        for size in [0, 1, 16, 31, 48, 128, 256] {
            let pixels = rgba_for(IconState::Normal, size);
            assert_eq!(pixels.len(), (size as usize) * (size as usize) * 4);
        }
    }

    #[test]
    fn normal_art_contains_teal_gold_and_warm_white_pixels() {
        let pixels = rgba_for(IconState::Normal, 64);
        let pixel = |x: usize, y: usize| {
            let offset = (y * 64 + x) * 4;
            [
                pixels[offset],
                pixels[offset + 1],
                pixels[offset + 2],
                pixels[offset + 3],
            ]
        };
        let gold = pixel(30, 24);
        let white = pixel(16, 44);
        let teal = pixel(6, 32);
        assert!(
            gold[3] == 255 && gold[0] > 220 && gold[1] > 150 && gold[2] < 130,
            "top master should be amber gold: {gold:?}"
        );
        assert!(
            white[3] == 255 && white.iter().take(3).all(|channel| *channel > 220),
            "lower worker cell should be warm white: {white:?}"
        );
        assert!(
            teal[3] == 255 && teal[1] > teal[0] && teal[1] > teal[2],
            "canvas should be teal: {teal:?}"
        );
    }
}
