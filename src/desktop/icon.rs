//! Windows tray and window icons rendered from the shared origami honeycomb art.

pub use super::icon_render::IconState;

use super::icon_render;

pub const ICON_SIZE: u32 = 32;
pub const WINDOW_ICON_SIZE: u32 = 128;

impl IconState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Alert => "alert",
            Self::Paused => "paused",
        }
    }
}

/// A 32×32 tray icon for the requested runtime state.
pub fn tray_icon(state: IconState) -> tray_icon::Icon {
    tray_icon::Icon::from_rgba(rgba_for(state), ICON_SIZE, ICON_SIZE)
        .expect("generated tray icon has valid dimensions")
}

/// The 128×128 origami honeycomb used by both desktop windows.
pub fn window_icon() -> tao::window::Icon {
    tao::window::Icon::from_rgba(
        rgba_for_size(IconState::Normal, WINDOW_ICON_SIZE),
        WINDOW_ICON_SIZE,
        WINDOW_ICON_SIZE,
    )
    .expect("generated window icon has valid dimensions")
}

/// Straight-alpha RGBA bytes for a 32×32 tray icon state.
pub fn rgba_for(state: IconState) -> Vec<u8> {
    rgba_for_size(state, ICON_SIZE)
}

/// Straight-alpha RGBA bytes for a tray/window or asset-rendering target size.
pub fn rgba_for_size(state: IconState, size: u32) -> Vec<u8> {
    icon_render::rgba_for(state, size)
}

#[cfg(test)]
mod tests {
    use super::{
        ICON_SIZE, IconState, WINDOW_ICON_SIZE, rgba_for, rgba_for_size, tray_icon, window_icon,
    };
    use crate::desktop::icon_render;

    fn rgba_at(pixels: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * size + x) * 4) as usize;
        pixels[offset..offset + 4].try_into().expect("RGBA pixel")
    }

    #[test]
    fn all_three_states_are_non_empty_32x32_rgba_and_distinct() {
        let normal = rgba_for(IconState::Normal);
        let alert = rgba_for(IconState::Alert);
        let paused = rgba_for(IconState::Paused);
        for pixels in [&normal, &alert, &paused] {
            assert_eq!(pixels.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
            assert!(
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|pixel| pixel[3] > 0)
                    .count()
                    > 600,
                "icon must have a visible silhouette"
            );
        }
        assert_ne!(normal, alert);
        assert_ne!(normal, paused);
        assert_ne!(alert, paused);
        let center = rgba_at(&normal, ICON_SIZE, 6, 16);
        assert_eq!(center[3], 255);
        let _built_icon = tray_icon(IconState::Normal);
    }

    #[test]
    fn normal_has_an_amber_master_above_two_warm_white_workers() {
        let normal = rgba_for(IconState::Normal);
        let top = rgba_at(&normal, ICON_SIZE, 15, 11);
        assert_eq!(top[3], 255);
        assert!(
            top[0] > 220 && top[1] > 150 && top[2] < 140,
            "top master cell should be amber gold: {top:?}"
        );
        for (x, y) in [(11, 21), (21, 21)] {
            let worker = rgba_at(&normal, ICON_SIZE, x, y);
            assert_eq!(worker[3], 255);
            assert!(
                worker.iter().take(3).all(|channel| *channel > 215),
                "lower worker cells should be warm white at ({x},{y}): {worker:?}"
            );
        }
    }

    #[test]
    fn alert_has_the_red_top_right_badge_that_normal_lacks() {
        let normal = rgba_for(IconState::Normal);
        let alert = rgba_for(IconState::Alert);
        let is_red = |[red, green, blue, alpha]: [u8; 4]| {
            alpha > 200 && red > 180 && green < 100 && blue < 100
        };
        let mut red_pixels = Vec::new();
        for y in 0..ICON_SIZE {
            for x in 0..ICON_SIZE {
                if is_red(rgba_at(&alert, ICON_SIZE, x, y)) {
                    red_pixels.push((x, y));
                }
            }
        }
        assert!(!red_pixels.is_empty(), "alert mark must be visible");
        assert!(
            red_pixels.iter().all(|(x, y)| *x >= 18 && *y <= 13),
            "alert red dot must stay in the upper-right badge"
        );
        assert!(
            normal
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| !is_red(*pixel))
        );
    }

    #[test]
    fn paused_is_a_dark_copper_alternative_with_two_pause_bars() {
        let paused = rgba_for(IconState::Paused);
        let is_copper = |[red, green, blue, alpha]: [u8; 4]| {
            alpha == 255 && red > green && green > blue && blue < 120
        };
        let copper = paused
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| is_copper(**pixel))
            .count();
        assert!(copper > 300, "paused silhouette should be copper/amber");
        let is_cream = |[red, green, blue, alpha]: [u8; 4]| {
            alpha == 255 && red > 235 && green > 220 && blue > 170
        };
        let mut cream_columns = [0u32; ICON_SIZE as usize];
        for y in 0..ICON_SIZE {
            for x in 0..ICON_SIZE {
                if is_cream(rgba_at(&paused, ICON_SIZE, x, y)) {
                    cream_columns[x as usize] += 1;
                }
            }
        }
        let left = cream_columns[..16].iter().copied().max().unwrap_or(0);
        let right = cream_columns[16..].iter().copied().max().unwrap_or(0);
        assert!(
            left >= 12 && right >= 12,
            "two pause bars should be visible"
        );
        let normal = rgba_for(IconState::Normal);
        let green = normal
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|[red, green, blue, alpha]| *alpha == 255 && *green > *red && *green > *blue)
            .count();
        assert!(green > 300, "normal silhouette should be teal");
    }

    #[test]
    fn window_icon_is_built_from_the_128px_normal_honeycomb() {
        let _built_icon = window_icon();
        let pixels = rgba_for_size(IconState::Normal, WINDOW_ICON_SIZE);
        assert_eq!(
            pixels.len(),
            (WINDOW_ICON_SIZE * WINDOW_ICON_SIZE * 4) as usize
        );
        let center = rgba_at(&pixels, WINDOW_ICON_SIZE, 64, 64);
        assert!(center[3] > 0, "window icon center must be visible");
        assert_eq!(
            icon_render::rgba_for(IconState::Normal, 48).len(),
            48 * 48 * 4
        );
    }

    #[test]
    fn windows_ico_is_valid_and_matches_the_shared_normal_renderer() {
        let bytes = include_bytes!("../../assets/agent-hub.ico");
        assert!(bytes.len() >= 6 + 16 * 7);
        let u16_at = |offset: usize| u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
        let u32_at = |offset: usize| {
            u32::from_le_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ])
        };
        assert_eq!(u16_at(0), 0, "ICONDIR reserved field");
        assert_eq!(u16_at(2), 1, "ICONDIR type must be icon");
        let count = u16_at(4) as usize;
        assert!(count >= 6, "ICO must contain multiple resolutions");
        let expected_sizes = [16u32, 24, 32, 48, 64, 128, 256];
        assert_eq!(count, expected_sizes.len());
        let mut sizes = Vec::with_capacity(count);
        let mut entries = Vec::with_capacity(count);
        for index in 0..count {
            let entry = 6 + index * 16;
            let width = match bytes[entry] {
                0 => 256,
                value => value as u32,
            };
            let height = match bytes[entry + 1] {
                0 => 256,
                value => value as u32,
            };
            assert_eq!(width, height, "ICO entries must be square");
            assert_eq!(u16_at(entry + 4), 1, "one color plane");
            assert_eq!(u16_at(entry + 6), 32, "32-bit RGBA icon entry");
            let length = u32_at(entry + 8) as usize;
            let offset = u32_at(entry + 12) as usize;
            assert!(
                length >= 40 && offset + length <= bytes.len(),
                "bounded ICO payload"
            );
            assert_eq!(u32_at(offset), 40, "BITMAPINFOHEADER size");
            assert_eq!(u32_at(offset + 4) as i32, width as i32);
            assert_eq!(u32_at(offset + 8) as i32, (height * 2) as i32);
            assert_eq!(u16_at(offset + 12), 1);
            assert_eq!(u16_at(offset + 14), 32);
            sizes.push(width);
            entries.push((width, offset, length));
        }
        assert_eq!(sizes, expected_sizes, "seven ascending icon resolutions");
        assert_eq!(*sizes.last().expect("max size"), 256);
        assert!(sizes.iter().all(|size| expected_sizes.contains(size)));

        // Prove the checked-in asset was produced from the same renderer as the
        // runtime tray/window icons: compare the 32 px BGRA payload byte-for-byte.
        let (size, offset, _) = entries
            .iter()
            .copied()
            .find(|(size, _, _)| *size == 32)
            .expect("32 px icon entry");
        let dib = &bytes[offset + 40..offset + 40 + (size * size * 4) as usize];
        let rendered = rgba_for(IconState::Normal);
        for row in 0..size {
            for x in 0..size {
                let dib_offset = (((size - 1 - row) * size + x) * 4) as usize;
                let rgba_offset = ((row * size + x) * 4) as usize;
                assert_eq!(
                    [
                        dib[dib_offset + 2],
                        dib[dib_offset + 1],
                        dib[dib_offset],
                        dib[dib_offset + 3],
                    ],
                    [
                        rendered[rgba_offset],
                        rendered[rgba_offset + 1],
                        rendered[rgba_offset + 2],
                        rendered[rgba_offset + 3],
                    ],
                    "ICO pixel mismatch at ({x},{row})"
                );
            }
        }
    }
}
