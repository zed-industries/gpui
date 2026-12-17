// todo("windows"): remove
#![cfg_attr(windows, allow(dead_code))]

mod bounds_tree;

use bounds_tree::BoundsTree;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AtlasTextureId, AtlasTile, Background, Bounds, Corners, DevicePixels, Edges, Hsla, Path,
    PathCurve, PathTile, Pixels, Point, ScaledPixels, Size, TimedTransformation,
    TransformationMatrix, path::PathTiles,
};
use smallvec::SmallVec;
use std::{
    collections::VecDeque, fmt::Debug, iter::Peekable, ops::Range, rc::Rc, slice, time::Duration,
};

#[expect(missing_docs)]
pub type DrawOrder = u32;

/// Indicates which region of the window is visible. Content falling outside of this mask will not be
/// rendered. Currently, only rectangular content masks are supported, but we give the mask its own type
/// to leave room to support more complex shapes in the future.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct ContentMask<P: Clone + Debug + Default + PartialEq> {
    /// The bounds
    pub bounds: Bounds<P>,
}

impl ContentMask<Pixels> {
    /// Scale the content mask's pixel units by the given scaling factor.
    pub fn scale(&self, factor: f32) -> ContentMask<ScaledPixels> {
        ContentMask {
            bounds: self.bounds.scale(factor),
        }
    }

    /// Intersect the content mask with the given content mask.
    pub fn intersect(&self, other: &Self) -> Self {
        let bounds = self.bounds.intersect(&other.bounds);
        ContentMask { bounds }
    }
}

/// A boolean stored as a `u32` so that GPU-facing structs contain no
/// compiler-inserted padding bytes, which would be undefined behavior to
/// reinterpret as `&[u8]` when writing instance buffers. Guaranteed to be
/// `0` or `1` by construction; shaders read it as a `u32`/`uint`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct PaddedBool32(u32);

impl From<bool> for PaddedBool32 {
    fn from(value: bool) -> Self {
        PaddedBool32(value as u32)
    }
}

impl PaddedBool32 {
    /// The wrapped boolean.
    pub fn as_bool(self) -> bool {
        self.0 != 0
    }
}

struct Layer {
    /// Index of the layer's `StartLayer` in the scene's paint operations.
    start: usize,
    primitives: SmallVec<[Range<usize>; 1]>,
    bounds: Bounds<ScaledPixels>,
    max_kind: PrimitiveKind,
    max_shared_kind: PrimitiveKind,
    /// Whether a native view was painted in the layer, which then can't be
    /// drawn as one: what was painted after the view has to cover it.
    has_native_view: bool,
}

#[derive(Default)]
#[expect(missing_docs)]
pub struct Scene {
    pub(crate) paint_operations: Vec<PaintOperation>,
    primitive_bounds: BoundsTree,
    layer_stack: Vec<usize>,
    layers: VecDeque<Layer>,
    pub shadows: Vec<Shadow>,
    pub quads: Vec<Quad>,
    pub paths: Vec<PaintedPath>,
    pub underlines: Vec<Underline>,
    pub monochrome_sprites: Vec<MonochromeSprite>,
    pub subpixel_sprites: Vec<SubpixelSprite>,
    pub polychrome_sprites: Vec<PolychromeSprite>,
    pub surfaces: Vec<PaintSurface>,
    pub native_views: Vec<PaintNativeView>,
    animations: Vec<SpriteAnimation>,
}

#[expect(missing_docs)]
impl Scene {
    pub fn clear(&mut self) {
        self.paint_operations.clear();
        self.primitive_bounds.clear();
        self.layer_stack.clear();
        self.layers.clear();
        self.paths.clear();
        self.shadows.clear();
        self.quads.clear();
        self.underlines.clear();
        self.monochrome_sprites.clear();
        self.subpixel_sprites.clear();
        self.polychrome_sprites.clear();
        self.surfaces.clear();
        self.native_views.clear();
        self.animations.clear();
    }

    /// Inserts a sprite that [`Self::advance_animations`] keeps moving. The
    /// sprite's color is taken as its color before the animation's alpha.
    pub(crate) fn insert_animated_sprite(
        &mut self,
        mut sprite: MonochromeSprite,
        mut animation: SpriteAnimation,
    ) {
        sprite.animation = SpriteAnimationId(self.animations.len() as u32);
        animation.base_color = sprite.color;
        if self.try_insert_primitive(sprite.into()) {
            self.animations.push(animation);
        }
    }

    /// How long the window may wait between presents of this scene while only
    /// its animations need a frame: `None` when nothing in it animates, and
    /// zero when an animation wants every frame.
    pub(crate) fn animation_frame_interval(&self) -> Option<Duration> {
        self.animations
            .iter()
            .map(|animation| {
                animation
                    .transformation
                    .min_frame_interval()
                    .unwrap_or_default()
            })
            .min()
    }

    /// Moves every animated sprite to its pose at `elapsed` time on the app's
    /// synced animation clock, without the scene being rebuilt.
    pub(crate) fn advance_animations(&mut self, elapsed: Duration) {
        for animation in &self.animations {
            let Some(sprite) = self.monochrome_sprites.get_mut(animation.sprite_index) else {
                continue;
            };
            let pose = animation.transformation.at(elapsed);
            sprite.transformation = pose.into_matrix(animation.center, animation.scale_factor);
            sprite.color = animation.base_color.opacity(pose.alpha_factor());
        }
    }

    pub fn len(&self) -> usize {
        self.paint_operations.len()
    }

    pub fn push_layer(&mut self) {
        self.layer_stack.push(self.layers.len());
        self.layers.push_back(Layer {
            start: self.paint_operations.len(),
            primitives: SmallVec::new(),
            bounds: Bounds::default(),
            max_kind: PrimitiveKind::Shadow,
            max_shared_kind: PrimitiveKind::NativeView,
            has_native_view: false,
        });
        self.paint_operations.push(PaintOperation::StartLayer(None));
    }

    pub fn pop_layer(&mut self) {
        let layer = self.layer_stack.pop().map(|index| &self.layers[index]);
        // A layer whose primitives fill everything after its start has no
        // nested layers, so replaying it can insert them all with these bounds.
        if let Some(layer) = layer
            && !layer.has_native_view
            && layer.primitives.as_slice() == [layer.start + 1..self.paint_operations.len()]
        {
            self.paint_operations[layer.start] = PaintOperation::StartLayer(Some(LayerBounds {
                bounds: layer.bounds,
                max_kind: layer.max_kind,
                max_shared_kind: layer.max_shared_kind,
            }));
        }
        if self.layer_stack.is_empty() {
            let paint_operations = std::mem::take(&mut self.paint_operations);
            while let Some(layer) = self.layers.pop_front() {
                self.insert_layer(layer, &paint_operations);
            }
            self.paint_operations = paint_operations;
        }
        self.paint_operations.push(PaintOperation::EndLayer);
    }

    fn insert_layer(&mut self, layer: Layer, paint_operations: &[PaintOperation]) {
        if layer.primitives.is_empty() {
            return;
        }
        if layer.has_native_view {
            self.insert_layer_around_native_views(layer, paint_operations);
            return;
        }
        let order =
            self.primitive_bounds
                .insert(layer.bounds, layer.max_kind, layer.max_shared_kind);
        for range in layer.primitives {
            for operation in &paint_operations[range] {
                if let PaintOperation::Primitive(primitive) = operation {
                    self.push_primitive(primitive, order);
                }
            }
        }
    }

    /// Inserts a layer that a native view was painted in.
    ///
    /// A layer's primitives share one place in the drawing order, where they
    /// are drawn by kind and not in the order they were painted. A native
    /// view erases what is drawn before it, so the layer is inserted in parts:
    /// what was painted before each view, the view, and what was painted after.
    fn insert_layer_around_native_views(
        &mut self,
        layer: Layer,
        paint_operations: &[PaintOperation],
    ) {
        let mut part = Vec::new();
        for index in layer.primitives.into_iter().flatten() {
            let PaintOperation::Primitive(primitive) = &paint_operations[index] else {
                continue;
            };
            if primitive.kind() == PrimitiveKind::NativeView {
                self.insert_layer_part(&part);
                part.clear();
                self.insert_layer_part(&[primitive]);
            } else {
                part.push(primitive);
            }
        }
        self.insert_layer_part(&part);
    }

    fn insert_layer_part(&mut self, primitives: &[&Primitive]) {
        let Some(first) = primitives.first() else {
            return;
        };
        let mut bounds = first.clipped_bounds();
        let mut max_kind = PrimitiveKind::Shadow;
        let mut max_shared_kind = PrimitiveKind::NativeView;
        for primitive in primitives {
            let kind = primitive.kind();
            bounds = bounds.join(&primitive.clipped_bounds());
            max_kind = max_kind.max(kind);
            max_shared_kind = max_shared_kind.min(kind.max_shared_kind());
        }
        let order = self
            .primitive_bounds
            .insert(bounds, max_kind, max_shared_kind);
        for primitive in primitives {
            self.push_primitive(primitive, order);
        }
    }

    pub fn insert_primitive(&mut self, primitive: impl Into<Primitive>) {
        self.try_insert_primitive(primitive.into());
    }

    /// Returns whether the primitive was kept, rather than clipped away.
    fn try_insert_primitive(&mut self, primitive: Primitive) -> bool {
        let clipped_bounds = primitive.clipped_bounds();
        if clipped_bounds.is_empty() {
            return false;
        }

        let kind = primitive.kind();
        if let Some(&layer) = self.layer_stack.last() {
            let layer = &mut self.layers[layer];
            layer.bounds = layer.bounds.join(&clipped_bounds);
            layer.max_kind = layer.max_kind.max(kind);
            layer.max_shared_kind = layer.max_shared_kind.min(kind.max_shared_kind());
            layer.has_native_view |= kind == PrimitiveKind::NativeView;
            let index = self.paint_operations.len();
            match layer.primitives.last_mut() {
                Some(range) if range.end == index => range.end += 1,
                _ => layer.primitives.push(index..index + 1),
            }
        } else {
            let order = self
                .primitive_bounds
                .insert(clipped_bounds, kind, kind.max_shared_kind());
            self.push_primitive(&primitive, order);
        }
        self.paint_operations
            .push(PaintOperation::Primitive(primitive));
        true
    }

    #[inline]
    fn push_primitive(&mut self, primitive: &Primitive, order: DrawOrder) {
        match primitive {
            Primitive::Shadow(shadow) => self.shadows.push(Shadow { order, ..*shadow }),
            Primitive::Quad(quad) => self.quads.push(Quad { order, ..*quad }),
            Primitive::Path(path) => {
                let mut path = path.clone();
                path.order = order;
                self.paths.push(path);
            }
            Primitive::Underline(underline) => self.underlines.push(Underline {
                order,
                ..*underline
            }),
            Primitive::MonochromeSprite(sprite) => self
                .monochrome_sprites
                .push(MonochromeSprite { order, ..*sprite }),
            Primitive::SubpixelSprite(sprite) => self
                .subpixel_sprites
                .push(SubpixelSprite { order, ..*sprite }),
            Primitive::PolychromeSprite(sprite) => self
                .polychrome_sprites
                .push(PolychromeSprite { order, ..*sprite }),
            Primitive::Surface(surface) => {
                let mut surface = surface.clone();
                surface.order = order;
                self.surfaces.push(surface);
            }
            Primitive::NativeView(native_view) => self.native_views.push(PaintNativeView {
                order,
                ..*native_view
            }),
        }
    }

    pub fn replay(&mut self, range: Range<usize>, prev_scene: &Scene) {
        let mut operations = &prev_scene.paint_operations[range];
        self.paint_operations.reserve(operations.len());
        while let [operation, rest @ ..] = operations {
            match operation {
                PaintOperation::Primitive(primitive) => {
                    // Animation ids index the scene they were inserted into.
                    if let Primitive::MonochromeSprite(sprite) = primitive
                        && let Some(animation) =
                            prev_scene.animations.get(sprite.animation.0 as usize)
                    {
                        self.insert_animated_sprite(*sprite, *animation);
                    } else {
                        self.insert_primitive(primitive.clone());
                    }
                    operations = rest;
                }
                PaintOperation::StartLayer(_) => {
                    match self.try_replay_flat_layer(operations, &prev_scene.animations) {
                        Some(consumed) => operations = &operations[consumed..],
                        None => {
                            self.push_layer();
                            operations = rest;
                        }
                    }
                }
                PaintOperation::EndLayer => {
                    self.pop_layer();
                    operations = rest;
                }
            }
        }
    }

    /// Replays a layer without nested layers in one insertion when it is at
    /// the top level, returning how many operations it consumed.
    ///
    /// `operations` starts at the layer's `StartLayer`.
    fn try_replay_flat_layer(
        &mut self,
        operations: &[PaintOperation],
        prev_animations: &[SpriteAnimation],
    ) -> Option<usize> {
        if !self.layer_stack.is_empty() {
            return None;
        }
        let [PaintOperation::StartLayer(Some(layer_bounds)), body @ ..] = operations else {
            return None;
        };
        // Animated sprites have to be registered with this scene.
        let is_animated = |primitive: &Primitive| {
            matches!(primitive, Primitive::MonochromeSprite(sprite)
                if prev_animations.get(sprite.animation.0 as usize).is_some())
        };
        let end = body.iter().position(|operation| {
            !matches!(operation, PaintOperation::Primitive(primitive) if !is_animated(primitive))
        })?;
        let (primitives, [PaintOperation::EndLayer, ..]) = body.split_at(end) else {
            return None;
        };
        if !primitives.is_empty() {
            let order = self.primitive_bounds.insert(
                layer_bounds.bounds,
                layer_bounds.max_kind,
                layer_bounds.max_shared_kind,
            );
            for operation in primitives {
                if let PaintOperation::Primitive(primitive) = operation {
                    self.push_primitive(primitive, order);
                }
            }
        }
        let consumed = end + 2;
        self.paint_operations
            .extend(operations[..consumed].iter().cloned());
        Some(consumed)
    }

    pub fn finish(&mut self) {
        debug_assert!(self.layer_stack.is_empty(), "unbalanced scene layers");
        let keys = &mut Vec::new();
        sort_in_place(&mut self.shadows, keys, |shadow| (shadow.order, 0));
        sort_in_place(&mut self.quads, keys, |quad| (quad.order, 0));
        self.paths.sort_by_key(|path| path.order);
        sort_in_place(&mut self.underlines, keys, |underline| (underline.order, 0));
        sort_in_place(&mut self.monochrome_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        sort_in_place(&mut self.subpixel_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        sort_in_place(&mut self.polychrome_sprites, keys, |sprite| {
            (sprite.order, sprite.tile.texture_id.index)
        });
        self.surfaces.sort_by_key(|surface| surface.order);
        self.native_views
            .sort_by_key(|native_view| native_view.order);
        self.keep_first_painted_native_views();

        // Sorting moved the sprites, so animations learn where theirs ended up.
        if !self.animations.is_empty() {
            for (index, sprite) in self.monochrome_sprites.iter().enumerate() {
                if let Some(animation) = self.animations.get_mut(sprite.animation.0 as usize) {
                    animation.sprite_index = index;
                }
            }
        }
    }

    /// Drops every occurrence of a native view but the one painted first,
    /// because a platform view can only be in one place.
    ///
    /// That is the occurrence whose hitbox takes the view's mouse input. It
    /// isn't always the first in the drawing order, which depends on what each
    /// occurrence overlaps.
    fn keep_first_painted_native_views(&mut self) {
        let native_views = &self.native_views;
        let is_repeated = native_views.iter().enumerate().any(|(index, native_view)| {
            native_views[..index]
                .iter()
                .any(|earlier| earlier.id == native_view.id)
        });
        if !is_repeated {
            return;
        }
        let mut first_painted: Vec<(NativeViewId, HitboxId)> = Vec::new();
        for operation in &self.paint_operations {
            if let PaintOperation::Primitive(Primitive::NativeView(native_view)) = operation
                && !first_painted.iter().any(|(id, _)| *id == native_view.id)
            {
                first_painted.push((native_view.id, native_view.hitbox_id));
            }
        }
        self.native_views
            .retain(|native_view| first_painted.contains(&(native_view.id, native_view.hitbox_id)));
    }

    #[cfg_attr(
        all(
            any(target_os = "linux", target_os = "freebsd"),
            not(any(feature = "x11", feature = "wayland"))
        ),
        allow(dead_code)
    )]
    pub fn batches(&self) -> impl Iterator<Item = PrimitiveBatch> + '_ {
        BatchIterator {
            shadows_start: 0,
            shadows_iter: self.shadows.iter().peekable(),
            quads_start: 0,
            quads_iter: self.quads.iter().peekable(),
            paths_start: 0,
            paths_iter: self.paths.iter().peekable(),
            underlines_start: 0,
            underlines_iter: self.underlines.iter().peekable(),
            monochrome_sprites_start: 0,
            monochrome_sprites_iter: self.monochrome_sprites.iter().peekable(),
            subpixel_sprites_start: 0,
            subpixel_sprites_iter: self.subpixel_sprites.iter().peekable(),
            polychrome_sprites_start: 0,
            polychrome_sprites_iter: self.polychrome_sprites.iter().peekable(),
            surfaces_start: 0,
            surfaces_iter: self.surfaces.iter().peekable(),
            native_views_start: 0,
            native_views_iter: self.native_views.iter().peekable(),
        }
    }
}

/// Sorts small `(key, index)` pairs instead of the primitives themselves, then moves each
/// primitive into place once. Primitives are large, so a comparison sort that shuffles them
/// directly spends most of its time copying. Ties keep insertion order, as `sort_by_key`
/// does, because the index is part of what is sorted.
fn sort_in_place<T: Copy>(
    primitives: &mut [T],
    keys: &mut Vec<(u64, u32)>,
    key: impl Fn(&T) -> (u32, u32),
) {
    if primitives.is_sorted_by_key(&key) {
        return;
    }
    keys.clear();
    keys.extend(primitives.iter().enumerate().map(|(index, primitive)| {
        let (major, minor) = key(primitive);
        ((major as u64) << 32 | minor as u64, index as u32)
    }));
    keys.sort_unstable();

    // `keys[target].1` is the source index for `target`. Follow each cycle of that
    // permutation, marking visited slots by pointing them at themselves.
    for start in 0..primitives.len() {
        if keys[start].1 as usize == start {
            continue;
        }
        let displaced = primitives[start];
        let mut target = start;
        loop {
            let source = keys[target].1 as usize;
            keys[target].1 = target as u32;
            if source == start {
                primitives[target] = displaced;
                break;
            }
            primitives[target] = primitives[source];
            target = source;
        }
    }
}

/// The depth step between consecutive quads in a frame with `quad_count` quads.
pub fn quad_depth_scale(quad_count: usize) -> f32 {
    let denominator = (quad_count.min((1 << 24) - 1) + 1).next_power_of_two();
    1.0 / denominator as f32
}

/// Maps a quad's index in [`Scene::quads`] to depth, with greater values closer.
pub fn quad_depth(quad_id: u32, scale: f32) -> f32 {
    ((quad_id + 1) as f32 * scale).min(1.0)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Default)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
enum PrimitiveKind {
    Shadow,
    #[default]
    Quad,
    Path,
    Underline,
    MonochromeSprite,
    SubpixelSprite,
    PolychromeSprite,
    Surface,
    NativeView,
}

impl PrimitiveKind {
    /// We guarantee that overlapping primitives are drawn in paint order.
    /// But, to improve GPU draw batching, the renderer sorts primitives that
    /// share a draw order by kind, then by atlas texture, and only then in
    /// paint order. So, a primitive can only share the draw order of the
    /// topmost primitive it overlaps if that primitive's kind is at most the
    /// one returned here. Otherwise, it needs a new draw order.
    fn max_shared_kind(self) -> Self {
        match self {
            Self::MonochromeSprite => Self::Underline,
            Self::SubpixelSprite => Self::MonochromeSprite,
            Self::PolychromeSprite => Self::SubpixelSprite,
            kind @ (Self::Shadow
            | Self::Quad
            | Self::Path
            | Self::Underline
            | Self::Surface
            | Self::NativeView) => kind,
        }
    }
}

#[derive(Clone)]
pub(crate) enum PaintOperation {
    Primitive(Primitive),
    /// Carries the layer's bounds once it's known to have no nested layers.
    StartLayer(Option<LayerBounds>),
    EndLayer,
}

#[derive(Clone)]
pub(crate) struct LayerBounds {
    bounds: Bounds<ScaledPixels>,
    max_kind: PrimitiveKind,
    max_shared_kind: PrimitiveKind,
}

#[derive(Clone)]
#[expect(missing_docs)]
pub enum Primitive {
    Shadow(Shadow),
    Quad(Quad),
    Path(PaintedPath),
    Underline(Underline),
    MonochromeSprite(MonochromeSprite),
    SubpixelSprite(SubpixelSprite),
    PolychromeSprite(PolychromeSprite),
    Surface(PaintSurface),
    NativeView(PaintNativeView),
}

#[expect(missing_docs)]
impl Primitive {
    fn kind(&self) -> PrimitiveKind {
        match self {
            Primitive::Shadow(_) => PrimitiveKind::Shadow,
            Primitive::Quad(_) => PrimitiveKind::Quad,
            Primitive::Path(_) => PrimitiveKind::Path,
            Primitive::Underline(_) => PrimitiveKind::Underline,
            Primitive::MonochromeSprite(_) => PrimitiveKind::MonochromeSprite,
            Primitive::SubpixelSprite(_) => PrimitiveKind::SubpixelSprite,
            Primitive::PolychromeSprite(_) => PrimitiveKind::PolychromeSprite,
            Primitive::Surface(_) => PrimitiveKind::Surface,
            Primitive::NativeView(_) => PrimitiveKind::NativeView,
        }
    }

    pub fn bounds(&self) -> &Bounds<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.bounds,
            Primitive::Quad(quad) => &quad.bounds,
            Primitive::Path(path) => &path.bounds,
            Primitive::Underline(underline) => &underline.bounds,
            Primitive::MonochromeSprite(sprite) => &sprite.bounds,
            Primitive::SubpixelSprite(sprite) => &sprite.bounds,
            Primitive::PolychromeSprite(sprite) => &sprite.bounds,
            Primitive::Surface(surface) => &surface.bounds,
            Primitive::NativeView(native_view) => &native_view.bounds,
        }
    }

    fn transformation(&self) -> TransformationMatrix {
        match self {
            Primitive::MonochromeSprite(sprite) => sprite.transformation,
            Primitive::SubpixelSprite(sprite) => sprite.transformation,
            Primitive::Shadow(_)
            | Primitive::Quad(_)
            | Primitive::Path(_)
            | Primitive::Underline(_)
            | Primitive::PolychromeSprite(_)
            | Primitive::Surface(_)
            | Primitive::NativeView(_) => TransformationMatrix::unit(),
        }
    }

    fn clipped_bounds(&self) -> Bounds<ScaledPixels> {
        self.transformation()
            .transform_bounds(*self.bounds())
            .intersect(&self.content_mask().bounds)
    }

    pub fn content_mask(&self) -> &ContentMask<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.content_mask,
            Primitive::Quad(quad) => &quad.content_mask,
            Primitive::Path(path) => &path.paint.content_mask,
            Primitive::Underline(underline) => &underline.content_mask,
            Primitive::MonochromeSprite(sprite) => &sprite.content_mask,
            Primitive::SubpixelSprite(sprite) => &sprite.content_mask,
            Primitive::PolychromeSprite(sprite) => &sprite.content_mask,
            Primitive::Surface(surface) => &surface.content_mask,
            Primitive::NativeView(native_view) => &native_view.content_mask,
        }
    }
}

#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
struct BatchIterator<'a> {
    shadows_start: usize,
    shadows_iter: Peekable<slice::Iter<'a, Shadow>>,
    quads_start: usize,
    quads_iter: Peekable<slice::Iter<'a, Quad>>,
    paths_start: usize,
    paths_iter: Peekable<slice::Iter<'a, PaintedPath>>,
    underlines_start: usize,
    underlines_iter: Peekable<slice::Iter<'a, Underline>>,
    monochrome_sprites_start: usize,
    monochrome_sprites_iter: Peekable<slice::Iter<'a, MonochromeSprite>>,
    subpixel_sprites_start: usize,
    subpixel_sprites_iter: Peekable<slice::Iter<'a, SubpixelSprite>>,
    polychrome_sprites_start: usize,
    polychrome_sprites_iter: Peekable<slice::Iter<'a, PolychromeSprite>>,
    surfaces_start: usize,
    surfaces_iter: Peekable<slice::Iter<'a, PaintSurface>>,
    native_views_start: usize,
    native_views_iter: Peekable<slice::Iter<'a, PaintNativeView>>,
}

impl<'a> Iterator for BatchIterator<'a> {
    type Item = PrimitiveBatch;

    fn next(&mut self) -> Option<Self::Item> {
        let mut orders_and_kinds = [
            (
                self.shadows_iter.peek().map(|s| s.order),
                PrimitiveKind::Shadow,
            ),
            (self.quads_iter.peek().map(|q| q.order), PrimitiveKind::Quad),
            (
                self.paths_iter.peek().map(|path| path.order),
                PrimitiveKind::Path,
            ),
            (
                self.underlines_iter.peek().map(|u| u.order),
                PrimitiveKind::Underline,
            ),
            (
                self.monochrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::MonochromeSprite,
            ),
            (
                self.subpixel_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::SubpixelSprite,
            ),
            (
                self.polychrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::PolychromeSprite,
            ),
            (
                self.surfaces_iter.peek().map(|s| s.order),
                PrimitiveKind::Surface,
            ),
            (
                self.native_views_iter
                    .peek()
                    .map(|native_view| native_view.order),
                PrimitiveKind::NativeView,
            ),
        ];
        orders_and_kinds.sort_by_key(|(order, kind)| (order.unwrap_or(u32::MAX), *kind));

        let first = orders_and_kinds[0];
        let second = orders_and_kinds[1];
        let (batch_kind, max_order_and_kind) = if first.0.is_some() {
            (first.1, (second.0.unwrap_or(u32::MAX), second.1))
        } else {
            return None;
        };

        match batch_kind {
            PrimitiveKind::Shadow => {
                let shadows_start = self.shadows_start;
                let mut shadows_end = shadows_start + 1;
                self.shadows_iter.next();
                while self
                    .shadows_iter
                    .next_if(|shadow| (shadow.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    shadows_end += 1;
                }
                self.shadows_start = shadows_end;
                Some(PrimitiveBatch::Shadows(shadows_start..shadows_end))
            }
            PrimitiveKind::Quad => {
                let quads_start = self.quads_start;
                let mut quads_end = quads_start + 1;
                self.quads_iter.next();
                while self
                    .quads_iter
                    .next_if(|quad| (quad.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    quads_end += 1;
                }
                self.quads_start = quads_end;
                Some(PrimitiveBatch::Quads(quads_start..quads_end))
            }
            PrimitiveKind::Path => {
                let paths_start = self.paths_start;
                let mut paths_end = paths_start + 1;
                self.paths_iter.next();
                while self
                    .paths_iter
                    .next_if(|path| (path.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    paths_end += 1;
                }
                self.paths_start = paths_end;
                Some(PrimitiveBatch::Paths(paths_start..paths_end))
            }
            PrimitiveKind::Underline => {
                let underlines_start = self.underlines_start;
                let mut underlines_end = underlines_start + 1;
                self.underlines_iter.next();
                while self
                    .underlines_iter
                    .next_if(|underline| (underline.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    underlines_end += 1;
                }
                self.underlines_start = underlines_end;
                Some(PrimitiveBatch::Underlines(underlines_start..underlines_end))
            }
            PrimitiveKind::MonochromeSprite => {
                let texture_id = self.monochrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.monochrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.monochrome_sprites_iter.next();
                while self
                    .monochrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.monochrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::MonochromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::SubpixelSprite => {
                let texture_id = self.subpixel_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.subpixel_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.subpixel_sprites_iter.next();
                while self
                    .subpixel_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.subpixel_sprites_start = sprites_end;
                Some(PrimitiveBatch::SubpixelSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::PolychromeSprite => {
                let texture_id = self.polychrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.polychrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.polychrome_sprites_iter.next();
                while self
                    .polychrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.polychrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::PolychromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::Surface => {
                let surfaces_start = self.surfaces_start;
                let mut surfaces_end = surfaces_start + 1;
                self.surfaces_iter.next();
                while self
                    .surfaces_iter
                    .next_if(|surface| (surface.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    surfaces_end += 1;
                }
                self.surfaces_start = surfaces_end;
                Some(PrimitiveBatch::Surfaces(surfaces_start..surfaces_end))
            }
            PrimitiveKind::NativeView => {
                let native_views_start = self.native_views_start;
                let mut native_views_end = native_views_start + 1;
                self.native_views_iter.next();
                while self
                    .native_views_iter
                    .next_if(|native_view| (native_view.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    native_views_end += 1;
                }
                self.native_views_start = native_views_end;
                Some(PrimitiveBatch::NativeViews(
                    native_views_start..native_views_end,
                ))
            }
        }
    }
}

#[derive(Debug)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
#[allow(missing_docs)]
pub enum PrimitiveBatch {
    Shadows(Range<usize>),
    Quads(Range<usize>),
    Paths(Range<usize>),
    Underlines(Range<usize>),
    MonochromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    SubpixelSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    PolychromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    Surfaces(Range<usize>),
    NativeViews(Range<usize>),
}

impl PrimitiveBatch {
    #[expect(missing_docs)]
    pub fn label(&self) -> String {
        match self {
            Self::Shadows(range) => format!("shadows ({})", range.len()),
            Self::Quads(range) => format!("quads ({})", range.len()),
            Self::Paths(range) => format!("paths ({})", range.len()),
            Self::Underlines(range) => format!("underlines ({})", range.len()),
            Self::MonochromeSprites { texture_id, range } => {
                format!(
                    "monochrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::SubpixelSprites { texture_id, range } => {
                format!(
                    "subpixel sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::PolychromeSprites { texture_id, range } => {
                format!(
                    "polychrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::Surfaces(range) => format!("surfaces ({})", range.len()),
            Self::NativeViews(range) => format!("native views ({})", range.len()),
        }
    }
}

#[derive(Default, Debug, Copy, Clone)]
#[cfg_attr(test, derive(PartialEq))]
#[repr(C)]
#[expect(missing_docs)]
pub struct Quad {
    pub order: DrawOrder,
    pub border_style: BorderStyle,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub background: Background,
    pub border_color: Hsla,
    pub corner_radii: Corners<ScaledPixels>,
    pub border_widths: Edges<ScaledPixels>,
}

impl From<Quad> for Primitive {
    fn from(quad: Quad) -> Self {
        Primitive::Quad(quad)
    }
}

#[derive(Debug, Copy, Clone)]
#[cfg_attr(test, derive(PartialEq))]
#[repr(C)]
#[expect(missing_docs)]
pub struct Underline {
    pub order: DrawOrder,
    /// The requested thickness in device pixels, before `thickness` is rounded to whole device
    /// pixels. A wavy underline's period and amplitude scale with it, so the wave keeps its
    /// logical size at every scale factor.
    pub wave_thickness: ScaledPixels,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub thickness: ScaledPixels,
    pub wavy: PaddedBool32,
}

impl From<Underline> for Primitive {
    fn from(underline: Underline) -> Self {
        Primitive::Underline(underline)
    }
}

#[derive(Debug, Copy, Clone)]
#[cfg_attr(test, derive(PartialEq))]
#[repr(C)]
#[expect(missing_docs)]
pub struct Shadow {
    pub order: DrawOrder,
    pub blur_radius: ScaledPixels,
    pub bounds: Bounds<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub shape_bounds: Bounds<ScaledPixels>,
    pub shape_corner_radii: Corners<ScaledPixels>,
    pub inset: PaddedBool32,
    pub pad: u32, // align to 8 bytes
}

impl From<Shadow> for Primitive {
    fn from(shadow: Shadow) -> Self {
        Primitive::Shadow(shadow)
    }
}

/// The style of a border.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[repr(C)]
pub enum BorderStyle {
    /// A solid border.
    #[default]
    Solid = 0,
    /// A dashed border.
    Dashed = 1,
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct MonochromeSprite {
    pub order: DrawOrder,
    pub animation: SpriteAnimationId,
    pub tile: AtlasTile,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub transformation: TransformationMatrix,
}

/// Refers to an animation of the scene a sprite is inserted into.
///
/// A single `u32` so it fits the sprite's existing padding and leaves the
/// instance layout unchanged on every backend; renderers ignore it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct SpriteAnimationId(u32);

impl SpriteAnimationId {
    /// No animation.
    pub const NONE: Self = Self(u32::MAX);
}

impl Default for SpriteAnimationId {
    fn default() -> Self {
        Self::NONE
    }
}

/// A [`TimedTransformation`] the window applies to a sprite right before
/// every present, so the scene can be presented again without being redrawn.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SpriteAnimation {
    transformation: TimedTransformation,
    center: Point<Pixels>,
    scale_factor: f32,
    base_color: Hsla,
    sprite_index: usize,
}

impl SpriteAnimation {
    pub(crate) fn new(
        transformation: TimedTransformation,
        center: Point<Pixels>,
        scale_factor: f32,
    ) -> Self {
        Self {
            transformation,
            center,
            scale_factor,
            base_color: Hsla::default(),
            sprite_index: usize::MAX,
        }
    }
}

impl From<MonochromeSprite> for Primitive {
    fn from(sprite: MonochromeSprite) -> Self {
        Primitive::MonochromeSprite(sprite)
    }
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct SubpixelSprite {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub tile: AtlasTile,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub transformation: TransformationMatrix,
}

impl From<SubpixelSprite> for Primitive {
    fn from(sprite: SubpixelSprite) -> Self {
        Primitive::SubpixelSprite(sprite)
    }
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PolychromeSprite {
    pub order: DrawOrder,
    pub pad: u32,
    pub tile: AtlasTile,
    pub grayscale: PaddedBool32,
    pub opacity: f32,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
}

impl From<PolychromeSprite> for Primitive {
    fn from(sprite: PolychromeSprite) -> Self {
        Primitive::PolychromeSprite(sprite)
    }
}

#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct PaintSurface {
    pub order: DrawOrder,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub image_buffer: objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer>,
}

impl From<PaintSurface> for Primitive {
    fn from(surface: PaintSurface) -> Self {
        Primitive::Surface(surface)
    }
}

/// Identifies a [`crate::Hitbox`] within its window.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct HitboxId(u64);

impl HitboxId {
    pub(crate) const FIRST: Self = Self(0);

    pub(crate) fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }

    /// A placeholder for tests where the identity of the hitbox does not matter.
    #[cfg(any(test, feature = "test-support"))]
    pub const fn placeholder() -> Self {
        Self::FIRST
    }
}

/// Identifies a [`crate::NativeView`] within its window.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct NativeViewId(u64);

impl NativeViewId {
    pub(crate) const FIRST: Self = Self(0);

    pub(crate) fn next(self) -> Self {
        Self(self.0 + 1)
    }

    /// Makes an ID for a test that needs one without a window to attach a view to.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(id: u64) -> Self {
        Self(id)
    }
}

/// Where a platform view shows through the scene.
///
/// The view sits beneath the window's rendered content, so the renderer
/// erases everything painted earlier within these bounds, and everything
/// painted later covers the view. The view is therefore treated as opaque.
#[derive(Clone, Copy, Debug)]
pub struct PaintNativeView {
    /// The view's position among the scene's other primitives.
    pub order: DrawOrder,
    /// The view these bounds belong to.
    pub id: NativeViewId,
    /// The hitbox that decides whether a mouse position reaches the view.
    pub hitbox_id: HitboxId,
    /// Where the view is laid out, before clipping.
    pub bounds: Bounds<ScaledPixels>,
    /// The clip applied to the view.
    pub content_mask: ContentMask<ScaledPixels>,
    /// The color to show where the view has not caught up with these bounds,
    /// or a transparent color for none.
    pub background: Hsla,
}

impl From<PaintNativeView> for Primitive {
    fn from(native_view: PaintNativeView) -> Self {
        Primitive::NativeView(native_view)
    }
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(test, derive(PartialEq))]
#[repr(C)]
#[expect(missing_docs)]
pub struct PathPaint {
    /// The path's bounds, in device pixels.
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Background,
    pub even_odd: PaddedBool32,
    pub pad: u32, // align to 8 bytes
}

#[derive(Clone, Debug)]
#[cfg_attr(test, derive(PartialEq))]
#[expect(missing_docs)]
pub struct PaintedPath {
    order: DrawOrder,
    bounds: Bounds<ScaledPixels>,
    tiles: Rc<PathTiles>,
    paint: PathPaint,
}

#[expect(missing_docs)]
impl PaintedPath {
    /// Bins `path` into tiles, to be filled with `color` within `content_mask`.
    pub fn new(
        path: Path,
        scale_factor: f32,
        content_mask: ContentMask<Pixels>,
        color: Background,
    ) -> Self {
        let content_mask = content_mask.scale(scale_factor);
        let mut tiles = path.bin(scale_factor);
        tiles.retain_visible(content_mask.bounds);
        let paint = PathPaint {
            bounds: tiles.bounds(),
            content_mask,
            color,
            even_odd: path.even_odd().into(),
            pad: 0,
        };
        Self {
            order: 0,
            bounds: tiles.painted_bounds(),
            tiles: Rc::new(tiles),
            paint,
        }
    }

    pub fn tile_count(&self) -> usize {
        self.tiles.tiles().len()
    }

    pub fn append_to(
        &self,
        paints: &mut Vec<PathPaint>,
        curves: &mut Vec<PathCurve>,
        tiles: &mut Vec<PathTile>,
    ) {
        let paint_index = paints.len() as u32;
        let curve_start = curves.len() as u32;
        paints.push(self.paint);
        curves.extend_from_slice(self.tiles.curves());
        tiles.extend(self.tiles.tiles().iter().map(|tile| PathTile {
            paint: paint_index,
            curve_start: curve_start + tile.curve_start,
            ..*tile
        }));
    }
}

impl From<PaintedPath> for Primitive {
    fn from(path: PaintedPath) -> Self {
        Primitive::Path(path)
    }
}

/// One sprite drawn into the translucent monochrome coverage mask texture.
#[derive(Copy, Clone, Debug, PartialEq)]
#[repr(C)]
pub struct MonochromeMaskSprite {
    /// Index into [`Scene::monochrome_sprites`].
    pub sprite_index: u32,
    /// Explicit padding for 8-byte alignment of `offset`.
    pub pad: u32,
    /// Shift from screen device pixels to mask-texture device pixels (`mask_origin - screen_origin`).
    pub offset: [f32; 2],
}

/// One screen-space region composited from the translucent monochrome coverage mask texture.
#[derive(Copy, Clone, Debug, PartialEq)]
#[repr(C)]
pub struct MonochromeMaskComposite {
    /// Screen-space region to composite in device pixels.
    pub bounds: Bounds<DevicePixels>,
    /// Origin of this region inside the coverage mask texture (`[x, y]` in device pixels).
    pub mask_origin: [i32; 2],
    /// Explicit padding for 16-byte alignment of `color`.
    pub pad: [u32; 2],
    /// Color (including alpha) applied once to the union coverage.
    pub color: Hsla,
}

/// A pre-pass draw of sprites sharing one atlas texture into the coverage mask texture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonochromeMaskPass {
    /// Atlas texture holding the glyphs referenced by `range`.
    pub texture_id: AtlasTextureId,
    /// Range in [`MonochromeMaskPlan::mask_sprites`].
    pub range: Range<usize>,
}

/// How one slice of a [`PrimitiveBatch::MonochromeSprites`] executes in the main pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonochromeDrawStep {
    /// Draw sprites `range` directly with the regular monochrome sprite pipeline.
    Direct(Range<usize>),
    /// Composite masked regions `range` from the coverage mask texture.
    Composite(Range<usize>),
}

/// Plan for flattening overlapping translucent monochrome sprites via a single coverage pre-pass.
///
/// Adjacent glyphs in joining scripts (such as Devanagari's *shirorekha* and Arabic cursive joins)
/// or overhanging italics intentionally overlap by a pixel or more. Drawing them individually with
/// `color.a < 1.0` blends the overlap twice (`a + a * (1 - a)`), producing visible seam dots.
/// This plan groups overlapping same-color translucent glyphs into compact shelf-packed regions
/// rendered into a single R8 coverage mask with `Max` blending before the main pass, then
/// composites each region once at its true alpha.
#[derive(Clone, Debug, Default)]
pub struct MonochromeMaskPlan {
    /// Required size of the R8 coverage mask texture (`0x0` when empty).
    pub mask_size: Size<DevicePixels>,
    /// Instance data for the coverage mask pre-pass.
    pub mask_sprites: Vec<MonochromeMaskSprite>,
    /// Per-atlas-texture draw ranges in `mask_sprites`.
    pub mask_passes: Vec<MonochromeMaskPass>,
    /// Instance data for compositing flattened regions in the main pass.
    pub composites: Vec<MonochromeMaskComposite>,
    batch_steps: Vec<Range<usize>>,
    steps: Vec<MonochromeDrawStep>,
}

impl MonochromeMaskPlan {
    /// Builds a coverage-mask plan for `scene` within `viewport_size`, packing masked regions up
    /// to `max_texture_size`. Returns an empty plan when no translucent monochrome sprites overlap.
    pub fn build(
        scene: &Scene,
        viewport_size: Size<DevicePixels>,
        max_texture_size: Size<DevicePixels>,
    ) -> Self {
        if viewport_size.width.0 <= 0
            || viewport_size.height.0 <= 0
            || !scene
                .monochrome_sprites
                .iter()
                .any(|sprite| sprite.color.a > 0.0 && sprite.color.a < 1.0)
        {
            return Self::default();
        }

        let mut packer = MaskShelfPacker::new(max_texture_size);
        let mut mask_sprites = Vec::new();
        let mut mask_passes: Vec<MonochromeMaskPass> = Vec::new();
        let mut composites = Vec::new();
        let mut batch_steps = Vec::new();
        let mut steps = Vec::new();

        for batch in scene.batches() {
            let PrimitiveBatch::MonochromeSprites { texture_id, range } = batch else {
                continue;
            };
            let steps_start = steps.len();

            // A batch with fewer than two translucent sprites cannot have overlapping translucent
            // glyphs, so keep it on the direct fast path without allocating.
            let translucent_count = scene.monochrome_sprites[range.clone()]
                .iter()
                .filter(|sprite| sprite.color.a > 0.0 && sprite.color.a < 1.0)
                .count();
            if translucent_count < 2 {
                push_draw_step(&mut steps, MonochromeDrawStep::Direct(range));
                batch_steps.push(steps_start..steps.len());
                continue;
            }

            // Collect screen-space rects for every sprite in the batch and sort by `min_x` for an
            // O(N log N) sweep-line connected-component grouping across all colors in the batch.
            // Including opaque/other-color sprites in the spatial components ensures we never
            // reorder a masked run across a different-colored sprite that physically overlaps it.
            let batch_len = range.len();
            let mut rects: Vec<Option<Bounds<DevicePixels>>> = Vec::with_capacity(batch_len);
            let mut sweep: Vec<(i32, usize)> = Vec::with_capacity(batch_len);
            for local in 0..batch_len {
                let rect = sprite_screen_bounds(
                    &scene.monochrome_sprites[range.start + local],
                    viewport_size,
                );
                if let Some(rect) = rect {
                    sweep.push((rect.origin.x.0, local));
                }
                rects.push(rect);
            }
            sweep.sort_unstable_by_key(|&(min_x, _)| min_x);

            let mut uf = UnionFind::new(batch_len);
            // Active sprites whose `max_x > current min_x`: `(max_x, local_index)`.
            let mut active: Vec<(i32, usize)> = Vec::new();
            for &(min_x, local) in &sweep {
                let rect = rects[local].unwrap();
                active.retain(|&(max_x, _)| max_x > min_x);
                for &(_, other) in &active {
                    if device_rects_overlap(rects[other].unwrap(), rect) {
                        uf.union(local, other);
                    }
                }
                active.push((rect.origin.x.0 + rect.size.width.0, local));
            }

            // Aggregate each connected component's union bounds, color uniformity, and sprite count.
            struct Component {
                bounds: Bounds<DevicePixels>,
                color: Hsla,
                uniform_translucent: bool,
                count: usize,
                composite_index: Option<usize>,
            }
            let mut root_to_component = vec![usize::MAX; batch_len];
            let mut components: Vec<Component> = Vec::new();
            for local in 0..batch_len {
                let Some(rect) = rects[local] else {
                    continue;
                };
                let root = uf.find(local);
                let color = scene.monochrome_sprites[range.start + local].color;
                let translucent = color.a > 0.0 && color.a < 1.0;
                if root_to_component[root] == usize::MAX {
                    root_to_component[root] = components.len();
                    components.push(Component {
                        bounds: rect,
                        color,
                        uniform_translucent: translucent,
                        count: 1,
                        composite_index: None,
                    });
                } else {
                    let comp = &mut components[root_to_component[root]];
                    comp.bounds = device_rect_union(comp.bounds, rect);
                    comp.uniform_translucent &= translucent && comp.color == color;
                    comp.count += 1;
                }
            }

            // Pack every multi-sprite uniform-translucent component into the coverage mask texture.
            let mut masked_flags = vec![false; batch_len];
            let comp_start = composites.len();
            let mut component_offsets: Vec<[f32; 2]> = vec![[0.0; 2]; components.len()];
            for (comp_id, comp) in components.iter_mut().enumerate() {
                if !comp.uniform_translucent || comp.count < 2 {
                    continue;
                }
                let Some(mask_origin) = packer.allocate(comp.bounds.size) else {
                    continue;
                };
                component_offsets[comp_id] = [
                    (mask_origin.x.0 - comp.bounds.origin.x.0) as f32,
                    (mask_origin.y.0 - comp.bounds.origin.y.0) as f32,
                ];
                comp.composite_index = Some(composites.len());
                composites.push(MonochromeMaskComposite {
                    bounds: comp.bounds,
                    mask_origin: [mask_origin.x.0, mask_origin.y.0],
                    pad: [0; 2],
                    color: comp.color,
                });
            }
            let comp_end = composites.len();

            if comp_start < comp_end {
                let mask_start = mask_sprites.len();
                for local in 0..batch_len {
                    if rects[local].is_none() {
                        continue;
                    }
                    let comp_id = root_to_component[uf.find(local)];
                    if components[comp_id].composite_index.is_some() {
                        masked_flags[local] = true;
                        mask_sprites.push(MonochromeMaskSprite {
                            sprite_index: (range.start + local) as u32,
                            pad: 0,
                            offset: component_offsets[comp_id],
                        });
                    }
                }
                let mask_end = mask_sprites.len();
                match mask_passes.last_mut() {
                    Some(last) if last.texture_id == texture_id && last.range.end == mask_start => {
                        last.range.end = mask_end;
                    }
                    _ => mask_passes.push(MonochromeMaskPass {
                        texture_id,
                        range: mask_start..mask_end,
                    }),
                }
            }

            // Emit unmasked sprites directly (none of which spatially overlap any composite in
            // this batch because mixed-color components were left unmasked), then the composites.
            let mut direct_start: Option<usize> = None;
            for (local, is_masked) in masked_flags.into_iter().enumerate() {
                let sprite_index = range.start + local;
                if is_masked {
                    if let Some(start) = direct_start.take() {
                        push_draw_step(&mut steps, MonochromeDrawStep::Direct(start..sprite_index));
                    }
                } else if direct_start.is_none() {
                    direct_start = Some(sprite_index);
                }
            }
            if let Some(start) = direct_start {
                push_draw_step(&mut steps, MonochromeDrawStep::Direct(start..range.end));
            }
            if comp_start < comp_end {
                push_draw_step(
                    &mut steps,
                    MonochromeDrawStep::Composite(comp_start..comp_end),
                );
            }
            batch_steps.push(steps_start..steps.len());
        }

        if composites.is_empty() {
            return Self::default();
        }

        Self {
            mask_size: packer.used_size(),
            mask_sprites,
            mask_passes,
            composites,
            batch_steps,
            steps,
        }
    }

    /// Returns `true` when no translucent monochrome sprites need a coverage mask pass.
    pub fn is_empty(&self) -> bool {
        self.composites.is_empty()
    }

    /// Returns the draw steps for the `batch_index`-th [`PrimitiveBatch::MonochromeSprites`] in
    /// [`Scene::batches`].
    pub fn steps_for_batch(&self, batch_index: usize) -> &[MonochromeDrawStep] {
        self.batch_steps
            .get(batch_index)
            .map_or(&[], |range| &self.steps[range.clone()])
    }
}

fn push_draw_step(steps: &mut Vec<MonochromeDrawStep>, next: MonochromeDrawStep) {
    match (steps.last_mut(), next) {
        (Some(MonochromeDrawStep::Direct(last)), MonochromeDrawStep::Direct(range))
            if last.end == range.start =>
        {
            last.end = range.end;
        }
        (Some(MonochromeDrawStep::Composite(last)), MonochromeDrawStep::Composite(range))
            if last.end == range.start =>
        {
            last.end = range.end;
        }
        (_, step) => steps.push(step),
    }
}

fn sprite_screen_bounds(
    sprite: &MonochromeSprite,
    viewport_size: Size<DevicePixels>,
) -> Option<Bounds<DevicePixels>> {
    let min_x;
    let min_y;
    let max_x;
    let max_y;
    if sprite.transformation == TransformationMatrix::unit() {
        min_x = sprite.bounds.origin.x.0;
        min_y = sprite.bounds.origin.y.0;
        max_x = min_x + sprite.bounds.size.width.0;
        max_y = min_y + sprite.bounds.size.height.0;
    } else {
        let x0 = sprite.bounds.origin.x.0;
        let y0 = sprite.bounds.origin.y.0;
        let x1 = x0 + sprite.bounds.size.width.0;
        let y1 = y0 + sprite.bounds.size.height.0;
        let m = sprite.transformation.rotation_scale;
        let t = sprite.transformation.translation;
        let transform = |x: f32, y: f32| {
            (
                x * m[0][0] + y * m[0][1] + t[0],
                x * m[1][0] + y * m[1][1] + t[1],
            )
        };
        let corners = [
            transform(x0, y0),
            transform(x1, y0),
            transform(x0, y1),
            transform(x1, y1),
        ];
        min_x = corners.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
        min_y = corners.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
        max_x = corners
            .iter()
            .map(|p| p.0)
            .fold(f32::NEG_INFINITY, f32::max);
        max_y = corners
            .iter()
            .map(|p| p.1)
            .fold(f32::NEG_INFINITY, f32::max);
    }

    let mask = sprite.content_mask.bounds;
    let left = min_x.max(mask.origin.x.0).max(0.0).floor() as i32;
    let top = min_y.max(mask.origin.y.0).max(0.0).floor() as i32;
    let right = max_x
        .min(mask.origin.x.0 + mask.size.width.0)
        .min(viewport_size.width.0 as f32)
        .ceil() as i32;
    let bottom = max_y
        .min(mask.origin.y.0 + mask.size.height.0)
        .min(viewport_size.height.0 as f32)
        .ceil() as i32;

    if right <= left || bottom <= top {
        return None;
    }
    Some(Bounds {
        origin: Point::new(DevicePixels(left), DevicePixels(top)),
        size: Size {
            width: DevicePixels(right - left),
            height: DevicePixels(bottom - top),
        },
    })
}

fn device_rects_overlap(a: Bounds<DevicePixels>, b: Bounds<DevicePixels>) -> bool {
    a.origin.x.0 < b.origin.x.0 + b.size.width.0
        && b.origin.x.0 < a.origin.x.0 + a.size.width.0
        && a.origin.y.0 < b.origin.y.0 + b.size.height.0
        && b.origin.y.0 < a.origin.y.0 + a.size.height.0
}

fn device_rect_union(a: Bounds<DevicePixels>, b: Bounds<DevicePixels>) -> Bounds<DevicePixels> {
    let left = a.origin.x.0.min(b.origin.x.0);
    let top = a.origin.y.0.min(b.origin.y.0);
    let right = (a.origin.x.0 + a.size.width.0).max(b.origin.x.0 + b.size.width.0);
    let bottom = (a.origin.y.0 + a.size.height.0).max(b.origin.y.0 + b.size.height.0);
    Bounds {
        origin: Point::new(DevicePixels(left), DevicePixels(top)),
        size: Size {
            width: DevicePixels(right - left),
            height: DevicePixels(bottom - top),
        },
    }
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(len: usize) -> Self {
        Self {
            parent: (0..len).collect(),
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent[rb] = ra;
        }
    }
}

struct MaskShelfPacker {
    max_size: Size<DevicePixels>,
    cursor_x: i32,
    cursor_y: i32,
    shelf_height: i32,
    used_width: i32,
    used_height: i32,
}

impl MaskShelfPacker {
    const PADDING: i32 = 1;

    fn new(max_size: Size<DevicePixels>) -> Self {
        Self {
            max_size,
            cursor_x: 0,
            cursor_y: 0,
            shelf_height: 0,
            used_width: 0,
            used_height: 0,
        }
    }

    fn allocate(&mut self, rect_size: Size<DevicePixels>) -> Option<Point<DevicePixels>> {
        let w = rect_size.width.0;
        let h = rect_size.height.0;
        if w <= 0 || h <= 0 || w > self.max_size.width.0 || h > self.max_size.height.0 {
            return None;
        }
        let x_pad = if self.cursor_x > 0 { Self::PADDING } else { 0 };
        if self.cursor_x + x_pad + w > self.max_size.width.0 {
            self.cursor_y += self.shelf_height + Self::PADDING;
            self.cursor_x = 0;
            self.shelf_height = 0;
        }
        if self.cursor_y + h > self.max_size.height.0 {
            return None;
        }
        let x = if self.cursor_x > 0 {
            self.cursor_x + Self::PADDING
        } else {
            0
        };
        let y = self.cursor_y;
        self.cursor_x = x + w;
        self.shelf_height = self.shelf_height.max(h);
        self.used_width = self.used_width.max(self.cursor_x);
        self.used_height = self.used_height.max(y + h);
        Some(Point::new(DevicePixels(x), DevicePixels(y)))
    }

    fn used_size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.used_width),
            height: DevicePixels(self.used_height),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{point, size};

    fn square(x: f32) -> Bounds<ScaledPixels> {
        Bounds {
            origin: point(ScaledPixels(x), ScaledPixels(0.)),
            size: size(ScaledPixels(10.), ScaledPixels(10.)),
        }
    }

    fn quad(x: f32) -> Quad {
        Quad {
            bounds: square(x),
            content_mask: ContentMask { bounds: square(x) },
            ..Default::default()
        }
    }

    fn underline(x: f32) -> Underline {
        Underline {
            order: 0,
            wave_thickness: ScaledPixels(1.),
            bounds: square(x),
            content_mask: ContentMask { bounds: square(x) },
            color: Hsla::default(),
            thickness: ScaledPixels(1.),
            wavy: false.into(),
        }
    }

    #[test]
    fn counts_finished_instances_not_layer_commands_or_batches() {
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(quad(0.));
        scene.insert_primitive(quad(100.));
        scene.insert_primitive(underline(200.));
        scene.pop_layer();
        scene.finish();
        let counts = scene.primitive_counts();
        assert_eq!(counts.quads, 2);
        assert_eq!(counts.underlines, 1);
        assert_eq!(counts.total(), 3);
        scene.clear();
        assert_eq!(scene.primitive_counts().total(), 0);
    }

    fn batch_labels(scene: &mut Scene) -> Vec<String> {
        scene.finish();
        scene.batches().map(|batch| batch.label()).collect()
    }

    /// Whether each layer, in paint order, recorded its bounds for replay.
    fn recorded_layer_bounds(scene: &Scene) -> Vec<bool> {
        scene
            .paint_operations
            .iter()
            .filter_map(|operation| match operation {
                PaintOperation::StartLayer(bounds) => Some(bounds.is_some()),
                PaintOperation::Primitive(_) | PaintOperation::EndLayer => None,
            })
            .collect()
    }

    fn draw_orders(scene: &Scene) -> [Vec<DrawOrder>; 3] {
        [
            scene.quads.iter().map(|quad| quad.order).collect(),
            scene
                .underlines
                .iter()
                .map(|underline| underline.order)
                .collect(),
            scene.native_views.iter().map(|view| view.order).collect(),
        ]
    }

    #[test]
    fn a_native_view_in_a_layer_is_covered_by_what_the_layer_paints_after_it() {
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(quad(0.));
        scene.insert_primitive(PaintNativeView {
            order: 0,
            id: NativeViewId::for_test(1),
            hitbox_id: HitboxId::placeholder(),
            bounds: square(0.),
            content_mask: ContentMask { bounds: square(0.) },
            background: Hsla::default(),
        });
        scene.insert_primitive(quad(0.));
        // A quad beside the view shares nothing with it, so it isn't held back.
        scene.insert_primitive(quad(20.));
        scene.pop_layer();
        assert_eq!(
            batch_labels(&mut scene),
            ["quads (1)", "native views (1)", "quads (2)"]
        );
    }

    #[test]
    fn a_native_view_painted_twice_is_kept_where_it_was_painted_first() {
        let native_view = |hitbox_id: HitboxId, x: f32| PaintNativeView {
            order: 0,
            id: NativeViewId::for_test(1),
            hitbox_id,
            bounds: square(x),
            content_mask: ContentMask { bounds: square(x) },
            background: Hsla::default(),
        };
        let first_hitbox = HitboxId::placeholder();
        let second_hitbox = first_hitbox.next();
        let mut scene = Scene::default();
        // The quad can't be drawn with the underline it covers, so the first
        // occurrence, painted over both, is drawn after the second, which
        // overlaps nothing.
        scene.insert_primitive(underline(0.));
        scene.insert_primitive(quad(0.));
        scene.insert_primitive(native_view(first_hitbox, 0.));
        scene.insert_primitive(native_view(second_hitbox, 20.));
        scene.finish();

        let shown = scene
            .native_views
            .iter()
            .map(|native_view| native_view.bounds)
            .collect::<Vec<_>>();
        assert_eq!(shown, [square(0.)]);
    }

    #[test]
    fn layers_are_drawn_in_paint_order() {
        // A quad painted after a layer goes above it.
        let mut scene = Scene::default();
        scene.insert_primitive(quad(0.));
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.insert_primitive(underline(5.));
        scene.pop_layer();
        scene.insert_primitive(quad(5.));
        assert_eq!(
            batch_labels(&mut scene),
            ["quads (1)", "underlines (2)", "quads (1)"]
        );

        // A layer goes above the layer painted before it.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.pop_layer();
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["underlines (1)", "quads (1)"]);
    }

    #[test]
    fn nested_layers_are_drawn_above_their_parents() {
        // A layer has one draw order, so what it paints after a nested layer
        // still goes below that layer.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        scene.insert_primitive(underline(5.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["underlines (2)", "quads (1)"]);

        // The same holds when the nested layer shares its parent's order.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.insert_primitive(quad(0.));
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        scene.insert_primitive(quad(8.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["quads (3)"]);
        assert_eq!(
            scene
                .quads
                .iter()
                .map(|quad| quad.bounds)
                .collect::<Vec<_>>(),
            [square(0.), square(8.), square(5.)]
        );

        // A layer goes above the layers nested in the layer before it.
        let mut scene = Scene::default();
        scene.push_layer();
        scene.push_layer();
        scene.insert_primitive(underline(0.));
        scene.pop_layer();
        scene.pop_layer();
        scene.push_layer();
        scene.insert_primitive(quad(5.));
        scene.pop_layer();
        assert_eq!(batch_labels(&mut scene), ["underlines (1)", "quads (1)"]);
    }

    #[test]
    fn replayed_layers_preserve_batching_across_frames() {
        let mut first = Scene::default();
        first.insert_primitive(quad(0.));
        // Flat layer (fast path on replay).
        first.push_layer();
        first.insert_primitive(underline(0.));
        first.insert_primitive(underline(5.));
        first.pop_layer();
        // Empty layer.
        first.push_layer();
        first.pop_layer();
        // Nested layer (fallback path on replay).
        first.push_layer();
        first.insert_primitive(underline(0.));
        first.push_layer();
        first.insert_primitive(quad(5.));
        first.pop_layer();
        first.insert_primitive(underline(5.));
        first.pop_layer();
        // Layer with a native view (fallback path on replay).
        first.push_layer();
        first.insert_primitive(quad(0.));
        first.insert_primitive(PaintNativeView {
            order: 0,
            id: NativeViewId::for_test(1),
            hitbox_id: HitboxId::placeholder(),
            bounds: square(0.),
            content_mask: ContentMask { bounds: square(0.) },
            background: Hsla::default(),
        });
        first.insert_primitive(quad(0.));
        first.pop_layer();

        // Only layers without nested layers or native views record their
        // bounds, which is what lets replay take the fast path.
        let flat_layers = [true, false, false, true, false];
        assert_eq!(recorded_layer_bounds(&first), flat_layers);

        let expected = batch_labels(&mut first);

        // Replay twice in a row to verify repeated replays preserve batching.
        let mut second = Scene::default();
        second.replay(0..first.len(), &first);
        assert_eq!(recorded_layer_bounds(&second), flat_layers);
        assert_eq!(batch_labels(&mut second), expected);
        assert_eq!(draw_orders(&second), draw_orders(&first));

        let mut third = Scene::default();
        third.replay(0..second.len(), &second);
        assert_eq!(recorded_layer_bounds(&third), flat_layers);
        assert_eq!(batch_labels(&mut third), expected);
        assert_eq!(draw_orders(&third), draw_orders(&first));

        // Replaying a flat layer inside an already-open layer falls back cleanly.
        let mut nested = Scene::default();
        nested.push_layer();
        nested.replay(0..first.len(), &first);
        nested.pop_layer();
        nested.finish();
        assert_eq!(nested.quads.len(), first.quads.len());
        assert_eq!(nested.underlines.len(), first.underlines.len());
        assert_eq!(nested.native_views.len(), first.native_views.len());
    }

    fn mono_sprite(x: f32, width: f32, alpha: f32) -> MonochromeSprite {
        MonochromeSprite {
            order: 0,
            animation: SpriteAnimationId::NONE,
            tile: AtlasTile {
                texture_id: AtlasTextureId {
                    index: 0,
                    kind: crate::AtlasTextureKind::Monochrome,
                },
                tile_id: crate::TileId(0),
                padding: 0,
                bounds: Bounds {
                    origin: point(DevicePixels(0), DevicePixels(0)),
                    size: size(DevicePixels(10), DevicePixels(10)),
                },
            },
            bounds: Bounds {
                origin: point(ScaledPixels(x), ScaledPixels(10.)),
                size: size(ScaledPixels(width), ScaledPixels(20.)),
            },
            content_mask: ContentMask {
                bounds: Bounds {
                    origin: point(ScaledPixels(0.), ScaledPixels(0.)),
                    size: size(ScaledPixels(500.), ScaledPixels(500.)),
                },
            },
            color: Hsla {
                h: 0.,
                s: 0.,
                l: 1.,
                a: alpha,
            },
            transformation: TransformationMatrix::unit(),
        }
    }

    #[test]
    fn monochrome_mask_plan_skips_opaque_and_non_overlapping_translucent_sprites() {
        let mut scene = Scene::default();
        scene.insert_primitive(mono_sprite(0., 10., 1.0));
        scene.insert_primitive(mono_sprite(8., 10., 1.0));
        scene.insert_primitive(mono_sprite(30., 10., 0.5));
        scene.insert_primitive(mono_sprite(45., 10., 0.5));
        scene.finish();

        let plan = MonochromeMaskPlan::build(
            &scene,
            size(DevicePixels(500), DevicePixels(500)),
            size(DevicePixels(2048), DevicePixels(2048)),
        );
        assert!(plan.is_empty());
    }

    #[test]
    fn monochrome_mask_plan_groups_overlapping_translucent_sprites_only() {
        let mut scene = Scene::default();
        // Two overlapping translucent glyphs (x=10..22 and x=20..32) + one isolated (x=50..60)
        scene.insert_primitive(mono_sprite(10., 12., 0.5));
        scene.insert_primitive(mono_sprite(20., 12., 0.5));
        scene.insert_primitive(mono_sprite(50., 10., 0.5));
        scene.finish();

        let plan = MonochromeMaskPlan::build(
            &scene,
            size(DevicePixels(500), DevicePixels(500)),
            size(DevicePixels(2048), DevicePixels(2048)),
        );
        assert!(!plan.is_empty());
        assert_eq!(plan.composites.len(), 1);
        assert_eq!(
            plan.composites[0].bounds,
            Bounds {
                origin: point(DevicePixels(10), DevicePixels(10)),
                size: size(DevicePixels(22), DevicePixels(20)),
            }
        );
        // Scene::finish() assigns non-overlapping sprites (x=10 and x=50) draw order 0 and the
        // overlapping sprite (x=20) draw order 1, so x=50 sits at index 1 between x=10 and x=20.
        assert_eq!(plan.mask_sprites.len(), 2);
        assert_eq!(
            plan.steps_for_batch(0),
            &[
                MonochromeDrawStep::Direct(1..2),
                MonochromeDrawStep::Composite(0..1),
            ]
        );
    }

    #[test]
    fn monochrome_mask_plan_handles_multi_color_interleaved_orders() {
        let mut scene = Scene::default();
        // Word 1 (white @ 0.5): two overlapping glyphs at x=10..22 and x=20..32
        scene.insert_primitive(mono_sprite(10., 12., 0.5));
        scene.insert_primitive(mono_sprite(20., 12., 0.5));
        // Word 2 (colored @ 0.5): two overlapping glyphs at x=100..112 and x=110..122
        let mut tinted_a = mono_sprite(100., 12., 0.5);
        tinted_a.color.h = 0.25;
        tinted_a.color.s = 1.0;
        let mut tinted_b = mono_sprite(110., 12., 0.5);
        tinted_b.color.h = 0.25;
        tinted_b.color.s = 1.0;
        scene.insert_primitive(tinted_a);
        scene.insert_primitive(tinted_b);
        scene.finish();

        // After finish(), order 0 holds [white@10, tinted@100] and order 1 holds
        // [white@20, tinted@110], interleaving colors across orders.
        let plan = MonochromeMaskPlan::build(
            &scene,
            size(DevicePixels(500), DevicePixels(500)),
            size(DevicePixels(2048), DevicePixels(2048)),
        );
        assert_eq!(plan.composites.len(), 2);
        assert_eq!(plan.mask_sprites.len(), 4);
        assert_eq!(
            plan.steps_for_batch(0),
            &[MonochromeDrawStep::Composite(0..2)]
        );
    }

    #[test]
    fn monochrome_mask_plan_preserves_order_for_overlapping_different_colors() {
        let mut scene = Scene::default();
        // Two overlapping sprites of DIFFERENT colors on the same pixels must stay direct.
        scene.insert_primitive(mono_sprite(10., 12., 0.5));
        let mut other = mono_sprite(14., 12., 0.5);
        other.color.h = 0.5;
        other.color.s = 1.0;
        scene.insert_primitive(other);
        scene.finish();

        let plan = MonochromeMaskPlan::build(
            &scene,
            size(DevicePixels(500), DevicePixels(500)),
            size(DevicePixels(2048), DevicePixels(2048)),
        );
        assert!(plan.is_empty());
    }

    #[test]
    fn monochrome_mask_plan_handles_layered_sprites_with_shared_draw_order() {
        let mut scene = Scene::default();
        // Text lines are painted inside a layer (`push_layer`/`pop_layer`), which gives every
        // glyph in the line the same `DrawOrder` even when adjacent glyphs overlap.
        scene.push_layer();
        scene.insert_primitive(mono_sprite(10., 12., 0.5));
        scene.insert_primitive(mono_sprite(20., 12., 0.5));
        scene.pop_layer();
        scene.finish();

        assert_eq!(
            scene.monochrome_sprites[0].order,
            scene.monochrome_sprites[1].order
        );
        let plan = MonochromeMaskPlan::build(
            &scene,
            size(DevicePixels(500), DevicePixels(500)),
            size(DevicePixels(2048), DevicePixels(2048)),
        );
        assert_eq!(plan.composites.len(), 1);
        assert_eq!(plan.mask_sprites.len(), 2);
        assert_eq!(
            plan.steps_for_batch(0),
            &[MonochromeDrawStep::Composite(0..1)]
        );
    }
}
