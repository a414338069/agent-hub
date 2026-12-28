//! Pure geometry for the tray-adjacent popover.

/// Work area in physical pixels, excluding the taskbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkArea {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl WorkArea {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// The fitted popover rectangle in physical pixels. `width`/`height` may be
/// smaller than the requested logical size on a work area that is too short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Place a popover adjacent to the tray pointer (below when the pointer is
/// in the upper half of the work area, such as the macOS menu bar; above when
/// in the lower half, such as the Windows taskbar), centered horizontally when
/// there is room, then clamp the whole rectangle into the work area.
/// `logical_size` is the design size (420×600 for WP-07); `scale_factor`
/// converts it to physical pixels. If the scaled rectangle does not fit, it is
/// fitted to the work area rather than allowed to overflow any edge.
pub fn place_popover(
    pointer: (f64, f64),
    work_area: WorkArea,
    logical_size: (f64, f64),
    scale_factor: f64,
    gap_logical: f64,
) -> Placement {
    if work_area.width <= 0 || work_area.height <= 0 {
        return Placement {
            x: work_area.x,
            y: work_area.y,
            width: 0,
            height: 0,
        };
    }
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let requested_width = positive_pixels(logical_size.0, scale);
    let requested_height = positive_pixels(logical_size.1, scale);
    let width = requested_width.min(work_area.width).max(1);
    let height = requested_height.min(work_area.height).max(1);
    let gap = positive_pixels(gap_logical, scale);
    let pointer_x = finite_or(pointer.0, work_area.x as f64 + work_area.width as f64 / 2.0);
    let pointer_y = finite_or(pointer.1, work_area.y as f64 + work_area.height as f64);
    let desired_x = pointer_x.round() as i64 - i64::from(width) / 2;
    let mid_y = f64::from(work_area.y) + f64::from(work_area.height) / 2.0;
    let desired_y = if pointer_y < mid_y {
        pointer_y.round() as i64 + i64::from(gap)
    } else {
        pointer_y.round() as i64 - i64::from(height) - i64::from(gap)
    };
    let right = i64::from(work_area.x) + i64::from(work_area.width);
    let bottom = i64::from(work_area.y) + i64::from(work_area.height);
    let max_x = right - i64::from(width);
    let max_y = bottom - i64::from(height);
    Placement {
        x: desired_x.clamp(i64::from(work_area.x), max_x) as i32,
        y: desired_y.clamp(i64::from(work_area.y), max_y) as i32,
        width,
        height,
    }
}

fn positive_pixels(logical: f64, scale: f64) -> i32 {
    if !logical.is_finite() || logical <= 0.0 {
        return 0;
    }
    (logical * scale).round().clamp(0.0, f64::from(i32::MAX)) as i32
}

fn finite_or(value: f64, fallback: f64) -> f64 {
    if value.is_finite() { value } else { fallback }
}

#[cfg(test)]
mod tests {
    use super::{Placement, WorkArea, place_popover};

    fn contained(placement: Placement, area: WorkArea) -> bool {
        placement.x >= area.x
            && placement.y >= area.y
            && placement.x + placement.width <= area.x + area.width
            && placement.y + placement.height <= area.y + area.height
    }

    #[test]
    fn sits_above_a_bottom_right_tray_and_stays_within_the_work_area() {
        let area = WorkArea::new(0, 0, 1920, 1040);
        let placed = place_popover((1840.0, 1080.0), area, (420.0, 600.0), 1.0, 8.0);
        assert_eq!(
            placed,
            Placement {
                x: 1500,
                y: 440,
                width: 420,
                height: 600
            }
        );
        assert!(contained(placed, area));
    }

    #[test]
    fn dpi_scale_changes_the_physical_size_and_keeps_all_edges_inside() {
        let area = WorkArea::new(0, 0, 1500, 900);
        let placed = place_popover((1400.0, 900.0), area, (420.0, 600.0), 1.25, 8.0);
        assert_eq!(placed.width, 525);
        assert_eq!(placed.height, 750);
        assert_eq!(placed.x, 975);
        assert_eq!(placed.y, 140);
        assert!(contained(placed, area));
    }

    #[test]
    fn top_left_and_right_edges_clamp_instead_of_overflowing() {
        let area = WorkArea::new(100, 50, 1280, 680);
        let left = place_popover((0.0, 0.0), area, (420.0, 600.0), 1.0, 8.0);
        assert_eq!(left.x, 100);
        assert_eq!(left.y, 50);
        assert!(contained(left, area));
        let right = place_popover((99999.0, 99999.0), area, (420.0, 600.0), 1.5, 8.0);
        assert_eq!(right.width, 630);
        assert!(contained(right, area));
        assert_eq!(right.y + right.height, 730);
    }

    #[test]
    fn a_work_area_smaller_than_the_scaled_popover_shrinks_it_and_never_overflows() {
        let area = WorkArea::new(0, 0, 300, 200);
        let placed = place_popover((250.0, 240.0), area, (420.0, 600.0), 1.5, 8.0);
        assert_eq!(
            placed,
            Placement {
                x: 0,
                y: 0,
                width: 300,
                height: 200
            }
        );
        assert!(contained(placed, area));
    }

    #[test]
    fn invalid_scale_and_non_finite_pointer_fall_back_safely() {
        let area = WorkArea::new(0, 0, 1920, 1040);
        let placed = place_popover(
            (f64::NAN, f64::INFINITY),
            area,
            (420.0, 600.0),
            f64::NAN,
            8.0,
        );
        assert_eq!(placed.width, 420);
        assert_eq!(placed.height, 600);
        assert!(contained(placed, area));
    }

    #[test]
    fn sits_below_a_top_right_macos_menu_bar_and_stays_within_the_work_area() {
        let area = WorkArea::new(0, 25, 1440, 875);
        let placed = place_popover((1320.0, 24.0), area, (420.0, 600.0), 1.0, 8.0);
        assert_eq!(
            placed,
            Placement {
                x: 1020,
                y: 32,
                width: 420,
                height: 600
            }
        );
        assert!(contained(placed, area));
    }
}
