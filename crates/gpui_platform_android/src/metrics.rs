use gpui::{Edges, WindowInsets, px};

pub(crate) fn scale_factor(dpi: Option<u32>) -> f32 {
    dpi.filter(|&dpi| dpi > 0).unwrap_or(160) as f32 / 160.0
}

pub(crate) fn content_insets(
    width: i32,
    height: i32,
    rect: Edges<i32>,
    scale: f32,
) -> WindowInsets {
    // A stale content rect can refer to the previous orientation. Reject
    // empty rectangles and intersect the rest with the current surface.
    let left = rect.left.clamp(0, width);
    let top = rect.top.clamp(0, height);
    let right = rect.right.clamp(0, width);
    let bottom = rect.bottom.clamp(0, height);
    if right <= left || bottom <= top {
        return WindowInsets::default();
    }
    WindowInsets {
        safe_area: Edges {
            top: px(top as f32 / scale),
            left: px(left as f32 / scale),
            bottom: px((height - bottom) as f32 / scale),
            right: px((width - right) as f32 / scale),
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_density_displays_keep_logical_insets_in_sync_with_input() {
        let scale = scale_factor(Some(120));
        assert_eq!(scale, 0.75);
        assert_eq!(scale_factor(None), 1.0);
        assert_eq!(scale_factor(Some(0)), 1.0);
        let rect = Edges {
            top: 12,
            left: 0,
            right: 300,
            bottom: 570,
        };
        let insets = content_insets(300, 600, rect, scale);
        assert_eq!(insets.safe_area.top, px(16.));
        assert_eq!(insets.safe_area.bottom, px(40.));
    }

    #[test]
    fn stale_or_uninitialized_content_rect_is_bounded() {
        assert_eq!(
            content_insets(300, 600, Edges::default(), 2.),
            WindowInsets::default()
        );
        let rect = Edges {
            top: -10,
            left: 0,
            right: 600,
            bottom: i32::MIN,
        };
        assert_eq!(content_insets(300, 600, rect, 2.), WindowInsets::default());
    }
}
