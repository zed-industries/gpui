use crate::{Bounds, Primitive, ScaledPixels};
use std::ops::Range;

/// How far ahead to look for a match, so insertions and removals only damage themselves.
const RESYNC_WINDOW: usize = 32;

/// The region of the window that changed between two frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SceneDamage {
    /// Everything must be redrawn.
    Full,
    /// Only this region changed, in device pixels.
    Rect(Bounds<ScaledPixels>),
    /// Nothing changed.
    Unchanged,
}

/// One step of painting a scene, recorded in paint order. Unlike draw orders, entries don't
/// shift when something is painted earlier, and unlike frame records, they don't depend on
/// which views were reused.
#[derive(Clone)]
pub(crate) enum PaintLogEntry {
    Primitive(Primitive),
    StartLayer,
    EndLayer,
}

impl SceneDamage {
    /// The region where `next` renders differently from `prev`, excluding animated sprites.
    pub(crate) fn between(prev: &[PaintLogEntry], next: &[PaintLogEntry]) -> Self {
        let common = prev.len().min(next.len());
        let prefix = (0..common)
            .take_while(|&index| operations_equal(&prev[index], &next[index]))
            .count();
        let suffix = (0..common - prefix)
            .take_while(|&offset| {
                operations_equal(
                    &prev[prev.len() - 1 - offset],
                    &next[next.len() - 1 - offset],
                )
            })
            .count();

        let mut damage = Bounds::default();
        let mut prev_index = prefix;
        let mut next_index = prefix;
        let prev_end = prev.len() - suffix;
        let next_end = next.len() - suffix;
        while prev_index < prev_end && next_index < next_end {
            if operations_equal(&prev[prev_index], &next[next_index]) {
                prev_index += 1;
                next_index += 1;
                continue;
            }
            match resync(&prev[prev_index..prev_end], &next[next_index..next_end]) {
                Resync::Removed(count) => {
                    damage_operations(prev, prev_index..prev_index + count, &mut damage);
                    prev_index += count;
                }
                Resync::Inserted(count) => {
                    damage_operations(next, next_index..next_index + count, &mut damage);
                    next_index += count;
                }
                Resync::Replaced => {
                    damage_operations(prev, prev_index..prev_index + 1, &mut damage);
                    damage_operations(next, next_index..next_index + 1, &mut damage);
                    prev_index += 1;
                    next_index += 1;
                }
            }
        }
        damage_operations(prev, prev_index..prev_end, &mut damage);
        damage_operations(next, next_index..next_end, &mut damage);

        if damage.is_empty() {
            Self::Unchanged
        } else {
            Self::Rect(damage)
        }
    }

    /// The region covering both.
    pub fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Full, _) | (_, Self::Full) => Self::Full,
            (Self::Unchanged, damage) | (damage, Self::Unchanged) => damage,
            (Self::Rect(a), Self::Rect(b)) => Self::Rect(a.union(&b)),
        }
    }

    /// Adds `bounds` to the damage, ignoring empty bounds.
    pub fn with_bounds(self, bounds: Bounds<ScaledPixels>) -> Self {
        if bounds.is_empty() {
            self
        } else {
            self.union(Self::Rect(bounds))
        }
    }
}

enum Resync {
    Removed(usize),
    Inserted(usize),
    Replaced,
}

fn resync(prev: &[PaintLogEntry], next: &[PaintLogEntry]) -> Resync {
    for distance in 1..=RESYNC_WINDOW {
        if prev
            .get(distance)
            .is_some_and(|operation| operations_equal(operation, &next[0]))
        {
            return Resync::Removed(distance);
        }
        if next
            .get(distance)
            .is_some_and(|operation| operations_equal(&prev[0], operation))
        {
            return Resync::Inserted(distance);
        }
    }
    Resync::Replaced
}

/// A changed layer marker reorders its layer, so it damages the whole layer.
fn damage_operations(
    operations: &[PaintLogEntry],
    range: Range<usize>,
    damage: &mut Bounds<ScaledPixels>,
) {
    for index in range {
        let layer = match &operations[index] {
            PaintLogEntry::Primitive(primitive) => {
                *damage = damage.join(&primitive.clipped_bounds());
                continue;
            }
            PaintLogEntry::StartLayer => layer_after(operations, index),
            PaintLogEntry::EndLayer => layer_before(operations, index),
        };
        for operation in &operations[layer] {
            if let PaintLogEntry::Primitive(primitive) = operation {
                *damage = damage.join(&primitive.clipped_bounds());
            }
        }
    }
}

fn layer_after(operations: &[PaintLogEntry], start: usize) -> Range<usize> {
    let mut depth = 0usize;
    for (index, operation) in operations.iter().enumerate().skip(start) {
        match operation {
            PaintLogEntry::StartLayer => depth += 1,
            PaintLogEntry::EndLayer => {
                depth -= 1;
                if depth == 0 {
                    return start..index;
                }
            }
            PaintLogEntry::Primitive(_) => {}
        }
    }
    start..operations.len()
}

fn layer_before(operations: &[PaintLogEntry], end: usize) -> Range<usize> {
    let mut depth = 0usize;
    for index in (0..=end).rev() {
        match operations[index] {
            PaintLogEntry::EndLayer => depth += 1,
            PaintLogEntry::StartLayer => {
                depth -= 1;
                if depth == 0 {
                    return index..end;
                }
            }
            PaintLogEntry::Primitive(_) => {}
        }
    }
    0..end
}

fn operations_equal(a: &PaintLogEntry, b: &PaintLogEntry) -> bool {
    match a {
        PaintLogEntry::Primitive(a) => {
            matches!(b, PaintLogEntry::Primitive(b) if primitives_equal(a, b))
        }
        PaintLogEntry::StartLayer => matches!(b, PaintLogEntry::StartLayer),
        PaintLogEntry::EndLayer => matches!(b, PaintLogEntry::EndLayer),
    }
}

fn primitives_equal(a: &Primitive, b: &Primitive) -> bool {
    match a {
        Primitive::Shadow(a) => matches!(b, Primitive::Shadow(b) if a == b),
        Primitive::Quad(a) => matches!(b, Primitive::Quad(b) if a == b),
        Primitive::Path(a) => matches!(b, Primitive::Path(b) if a == b),
        Primitive::Underline(a) => matches!(b, Primitive::Underline(b) if a == b),
        Primitive::MonochromeSprite(a) => matches!(b, Primitive::MonochromeSprite(b) if a == b),
        Primitive::SubpixelSprite(a) => matches!(b, Primitive::SubpixelSprite(b) if a == b),
        Primitive::PolychromeSprite(a) => matches!(b, Primitive::PolychromeSprite(b) if a == b),
        // Surfaces and native views show external content that can change at any time.
        Primitive::Surface(_) | Primitive::NativeView(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContentMask, Hsla, Point, Quad, Scene, Size};

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds {
            origin: Point {
                x: ScaledPixels(x),
                y: ScaledPixels(y),
            },
            size: Size {
                width: ScaledPixels(width),
                height: ScaledPixels(height),
            },
        }
    }

    fn quad(bounds: Bounds<ScaledPixels>, lightness: f32) -> Quad {
        Quad {
            bounds,
            content_mask: ContentMask {
                bounds: rect(0., 0., 1000., 1000.),
            },
            background: Hsla {
                h: 0.,
                s: 0.,
                l: lightness,
                a: 1.,
            }
            .into(),
            ..Default::default()
        }
    }

    enum Op {
        Quad(Quad),
        Layer(Vec<Quad>),
    }

    fn scene_of(operations: &[Op]) -> Vec<PaintLogEntry> {
        let mut scene = Scene::default();
        scene.record_paint_log = true;
        for operation in operations {
            match operation {
                Op::Quad(quad) => scene.insert_primitive(*quad),
                Op::Layer(quads) => {
                    scene.push_layer();
                    for quad in quads {
                        scene.insert_primitive(*quad);
                    }
                    scene.pop_layer();
                }
            }
        }
        scene.finish();
        scene.paint_log
    }

    fn quads(quads: &[Quad]) -> Vec<PaintLogEntry> {
        scene_of(&quads.iter().map(|quad| Op::Quad(*quad)).collect::<Vec<_>>())
    }

    #[test]
    fn identical_scenes_are_unchanged() {
        let a = quads(&[quad(rect(0., 0., 100., 100.), 0.5)]);
        let b = quads(&[quad(rect(0., 0., 100., 100.), 0.5)]);
        assert_eq!(SceneDamage::between(&a, &b), SceneDamage::Unchanged);
    }

    #[test]
    fn changed_quad_damages_its_bounds() {
        let unchanged = quad(rect(0., 0., 100., 100.), 0.1);
        let before = quads(&[unchanged, quad(rect(200., 200., 10., 20.), 0.5)]);
        let after = quads(&[unchanged, quad(rect(200., 200., 10., 20.), 0.9)]);
        assert_eq!(
            SceneDamage::between(&before, &after),
            SceneDamage::Rect(rect(200., 200., 10., 20.))
        );
    }

    #[test]
    fn inserted_and_removed_quads_damage_only_themselves() {
        let a = quad(rect(0., 0., 50., 50.), 0.1);
        let cursor = quad(rect(60., 0., 2., 20.), 0.5);
        let c = quad(rect(100., 0., 50., 50.), 0.9);
        let without = quads(&[a, c]);
        let with = quads(&[a, cursor, c]);
        let cursor_damage = SceneDamage::Rect(rect(60., 0., 2., 20.));
        assert_eq!(SceneDamage::between(&without, &with), cursor_damage);
        assert_eq!(SceneDamage::between(&with, &without), cursor_damage);
    }

    /// Moving a highlight must not damage every row painted after it.
    #[test]
    fn moved_highlight_damages_only_the_rows_between() {
        let rows: Vec<Quad> = (0..10)
            .map(|row| quad(rect(0., row as f32 * 20., 100., 20.), 0.2))
            .collect();
        let highlight = |row: usize| quad(rect(0., row as f32 * 20., 100., 20.), 0.8);
        let with_highlight_at = |row: usize| {
            let mut scene_quads = rows.clone();
            scene_quads.insert(row + 1, highlight(row));
            quads(&scene_quads)
        };
        assert_eq!(
            SceneDamage::between(&with_highlight_at(1), &with_highlight_at(8)),
            SceneDamage::Rect(rect(0., 20., 100., 160.))
        );

        let damage = match SceneDamage::between(&with_highlight_at(1), &with_highlight_at(2)) {
            SceneDamage::Rect(damage) => damage,
            other => panic!("expected rect damage, got {other:?}"),
        };
        assert_eq!(damage, rect(0., 20., 100., 40.));
    }

    #[test]
    fn changed_layer_damages_the_whole_layer() {
        let first = quad(rect(0., 0., 10., 10.), 0.1);
        let second = quad(rect(50., 0., 10., 10.), 0.1);
        let before = scene_of(&[Op::Quad(first), Op::Quad(second)]);
        let after = scene_of(&[Op::Layer(vec![first, second])]);
        assert_eq!(
            SceneDamage::between(&before, &after),
            SceneDamage::Rect(rect(0., 0., 60., 10.))
        );
    }

    #[test]
    fn union_combines_damage() {
        assert_eq!(
            SceneDamage::Full.union(SceneDamage::Rect(rect(0., 0., 1., 1.))),
            SceneDamage::Full
        );
        assert_eq!(
            SceneDamage::Unchanged.union(SceneDamage::Unchanged),
            SceneDamage::Unchanged
        );
        assert_eq!(
            SceneDamage::Rect(rect(0., 0., 10., 10.))
                .union(SceneDamage::Rect(rect(20., 20., 10., 10.))),
            SceneDamage::Rect(rect(0., 0., 30., 30.))
        );
        assert_eq!(
            SceneDamage::Unchanged.with_bounds(Bounds::default()),
            SceneDamage::Unchanged
        );
    }
}
