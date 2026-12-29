use gpui::{Bounds, point, size};

#[test]
fn bounds_is_contained_within_allows_shared_edges() {
    let outer = Bounds::new(point(0, 0), size(20, 20));

    assert!(outer.is_contained_within(&outer));
    assert!(Bounds::new(point(10, 5), size(10, 5)).is_contained_within(&outer));
    assert!(Bounds::new(point(5, 10), size(5, 10)).is_contained_within(&outer));
    assert!(Bounds::new(point(5, 5), size(10, 10)).is_contained_within(&outer));

    assert!(!Bounds::new(point(-1, 5), size(10, 10)).is_contained_within(&outer));
    assert!(!Bounds::new(point(5, -1), size(10, 10)).is_contained_within(&outer));
    assert!(!Bounds::new(point(11, 5), size(10, 10)).is_contained_within(&outer));
    assert!(!Bounds::new(point(5, 11), size(10, 10)).is_contained_within(&outer));

    assert!(!outer.contains(&point(20, 5)));
    assert!(!outer.contains(&point(5, 20)));
}
