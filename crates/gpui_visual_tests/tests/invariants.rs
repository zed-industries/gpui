//! Properties of the scene catalog's rendering that hold on every platform without a reference
//! image: rendering is repeatable, translating a scene translates its pixels, cached views paint
//! like uncached ones, filling the sprite atlas doesn't change what is drawn after it, frames
//! don't need a forced redraw, a window changed while open looks like one opened that way, and
//! styles triggered by input look like the same styles applied directly.
//!
//! On a mismatch, the two images and a difference image are written to the test's temporary
//! directory, which the failure message names.

use std::path::PathBuf;

use anyhow::Result;
use gpui::{point, px, size};
use gpui_visual_tests::{
    Backdrop, InitialWindow, Redraw, RenderOptions, ScaleFactor, SceneRenderer, SceneSpec, Variant,
    ViewCaching, atlas_filler, catalog,
    compare::{ChannelTolerance, Comparison, PixelDifference, compare_images},
    style_cases,
};
use image::RgbaImage;

/// How much a channel may differ between a scene and the same scene translated. Gradient
/// dithering depends on a pixel's position in the window, and path rasterization on the
/// precision of the path's coordinates, so both change slightly when a scene moves.
const TRANSLATION_TOLERANCE: u8 = 2;

const VARIANT: Variant = Variant {
    scale: ScaleFactor(1.5),
    backdrop: Backdrop::Light,
};

#[test]
fn rendering_a_scene_twice_gives_identical_images() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    for scene in catalog() {
        let first = renderer.render(&scene, VARIANT)?;
        let second = renderer.render(&scene, VARIANT)?;
        for (first, second) in first.iter().zip(&second) {
            mismatches.extend(compare(
                &first.file_stem,
                "again",
                &first.image,
                &second.image,
                0,
            ));
        }
    }
    report(mismatches)
}

#[test]
fn translating_a_scene_translates_its_pixels_at_1x() -> Result<()> {
    translating_a_scene_translates_its_pixels(ScaleFactor(1.))
}

#[test]
fn translating_a_scene_translates_its_pixels_at_1_25x() -> Result<()> {
    translating_a_scene_translates_its_pixels(ScaleFactor(1.25))
}

#[test]
fn translating_a_scene_translates_its_pixels_at_1_5x() -> Result<()> {
    translating_a_scene_translates_its_pixels(ScaleFactor(1.5))
}

#[test]
fn translating_a_scene_translates_its_pixels_at_2x() -> Result<()> {
    translating_a_scene_translates_its_pixels(ScaleFactor(2.))
}

fn translating_a_scene_translates_its_pixels(scale: ScaleFactor) -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    // Four logical pixels are a whole number of device pixels at every scale factor, so the
    // translation doesn't change how anything is snapped to the pixel grid.
    let offset = point(px(4.), px(4.));
    let variant = Variant {
        scale,
        backdrop: Backdrop::Light,
    };
    let device_offset = (4. * scale.0) as u32;
    for scene in catalog() {
        let placed = renderer.render(&scene, variant)?;
        let translated = renderer.render_with(
            &scene,
            variant,
            RenderOptions {
                offset,
                ..RenderOptions::default()
            },
        )?;
        for (placed, translated) in placed.iter().zip(&translated) {
            let (width, height) = placed.image.dimensions();
            let translated = image::imageops::crop_imm(
                &translated.image,
                device_offset,
                device_offset,
                width,
                height,
            )
            .to_image();
            mismatches.extend(compare(
                &placed.file_stem,
                "translated",
                &placed.image,
                &translated,
                TRANSLATION_TOLERANCE,
            ));
        }
    }
    report(mismatches)
}

#[test]
fn cached_views_paint_like_uncached_views() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    for scene in catalog() {
        let uncached = renderer.render(&scene, VARIANT)?;
        let cached = renderer.render_with(
            &scene,
            VARIANT,
            RenderOptions {
                caching: ViewCaching::Cached,
                ..RenderOptions::default()
            },
        )?;
        for (uncached, cached) in uncached.iter().zip(&cached) {
            mismatches.extend(compare(
                &uncached.file_stem,
                "cached",
                &uncached.image,
                &cached.image,
                0,
            ));
        }
    }
    report(mismatches)
}

#[test]
fn filling_the_atlas_does_not_change_later_frames() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    let scenes = catalog();
    let fillers = [atlas_filler(0), atlas_filler(1), atlas_filler(2)];
    for name in ["sprites", "text_shaping", "kitchen_sink"] {
        let scene = find(&scenes, name);
        let sequence = [scene, &fillers[0], &fillers[1], &fillers[2], scene];
        let images = renderer.render_in_sequence(&sequence, VARIANT)?;
        let (Some(before), Some(after)) = (images.first(), images.last()) else {
            anyhow::bail!("render_in_sequence returned no images for {name}");
        };
        mismatches.extend(compare(name, "after_filling_atlas", before, after, 0));
    }
    report(mismatches)
}

#[test]
fn frames_do_not_need_a_forced_redraw() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    for scene in catalog() {
        let forced = renderer.render(&scene, VARIANT)?;
        let when_needed = renderer.render_with(
            &scene,
            VARIANT,
            RenderOptions {
                redraw: Redraw::WhenNeeded,
                ..RenderOptions::default()
            },
        )?;
        for (forced, when_needed) in forced.iter().zip(&when_needed) {
            mismatches.extend(compare(
                &forced.file_stem,
                "when_needed",
                &forced.image,
                &when_needed.image,
                0,
            ));
        }
    }
    report(mismatches)
}

#[test]
fn changing_an_open_window_looks_like_opening_it_that_way() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    for scene in catalog() {
        let opened = renderer.render(&scene, VARIANT)?;
        for (label, initial_window) in [
            ("resized", InitialWindow::Larger(size(px(160.), px(120.)))),
            ("rescaled", InitialWindow::AtScale(ScaleFactor(2.))),
            ("rem_size_changed", InitialWindow::WithRemSize(px(20.))),
        ] {
            let changed = renderer.render_with(
                &scene,
                VARIANT,
                RenderOptions {
                    caching: ViewCaching::Cached,
                    redraw: Redraw::WhenNeeded,
                    initial_window,
                    ..RenderOptions::default()
                },
            )?;
            for (opened, changed) in opened.iter().zip(&changed) {
                mismatches.extend(compare(
                    &opened.file_stem,
                    label,
                    &opened.image,
                    &changed.image,
                    0,
                ));
            }
        }
    }
    report(mismatches)
}

#[test]
fn triggered_styles_look_like_applied_styles() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    for case in style_cases() {
        let applied = renderer.render(&case.applied, VARIANT)?;
        let plain = renderer.render(&case.plain, VARIANT)?;
        for (label, caching) in [
            ("uncached", ViewCaching::Uncached),
            ("cached", ViewCaching::Cached),
        ] {
            let triggered = renderer.render_with(
                &case.triggered,
                VARIANT,
                RenderOptions {
                    caching,
                    redraw: Redraw::WhenNeeded,
                    ..RenderOptions::default()
                },
            )?;
            for (index, triggered) in triggered.iter().enumerate() {
                let (applied, plain) = (&applied[index].image, &plain[index].image);
                assert_ne!(applied, plain, "{}: the style changes nothing", case.name);
                let expected = if case.is_triggered_in(index) {
                    applied
                } else {
                    plain
                };
                mismatches.extend(compare(
                    &format!("{}.{}", case.name, triggered.frame),
                    label,
                    expected,
                    &triggered.image,
                    0,
                ));
            }
        }
    }
    report(mismatches)
}

fn find<'a>(scenes: &'a [SceneSpec], name: &str) -> &'a SceneSpec {
    scenes
        .iter()
        .find(|scene| scene.name.as_ref() == name)
        .unwrap_or_else(|| panic!("the catalog has no scene named {name}"))
}

/// How two images that should be identical differ.
struct Mismatch {
    name: String,
    differing_pixels: u64,
    max_channel_difference: u8,
    saved_to: PathBuf,
}

/// Compares `expected` with `actual`, allowing each channel to differ by `tolerance`, and on a
/// larger difference saves both and a difference image.
fn compare(
    name: &str,
    actual_label: &str,
    expected: &RgbaImage,
    actual: &RgbaImage,
    tolerance: u8,
) -> Option<Mismatch> {
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("visual_invariants");
    let saved_to = directory.join(format!("{name}.{actual_label}"));
    if expected.dimensions() != actual.dimensions() {
        save(&saved_to, expected, actual, None);
        return Some(Mismatch {
            name: format!(
                "{name} ({actual_label}): size {:?} instead of {:?}",
                actual.dimensions(),
                expected.dimensions()
            ),
            differing_pixels: u64::MAX,
            max_channel_difference: u8::MAX,
            saved_to,
        });
    }
    if expected
        .as_raw()
        .iter()
        .zip(actual.as_raw())
        .all(|(&a, &b)| a.abs_diff(b) <= tolerance)
    {
        return None;
    }
    let difference = match compare_images(expected, actual, ChannelTolerance(tolerance)) {
        Comparison::DifferentSizes { .. } => unreachable!("the sizes were compared above"),
        Comparison::SameSize(difference) => difference,
    };
    let PixelDifference {
        differing_pixels,
        total_pixels: _,
        max_channel_difference,
        image: difference,
    } = difference;
    debug_assert_ne!(differing_pixels, 0);
    save(&saved_to, expected, actual, Some(&difference));
    Some(Mismatch {
        name: format!("{name} ({actual_label})"),
        differing_pixels,
        max_channel_difference,
        saved_to,
    })
}

fn save(
    stem: &std::path::Path,
    expected: &RgbaImage,
    actual: &RgbaImage,
    difference: Option<&RgbaImage>,
) {
    if let Some(directory) = stem.parent() {
        std::fs::create_dir_all(directory).ok();
    }
    let path = |suffix: &str| {
        let mut path = stem.as_os_str().to_owned();
        path.push(suffix);
        PathBuf::from(path)
    };
    expected.save(path(".expected.png")).ok();
    actual.save(path(".actual.png")).ok();
    if let Some(difference) = difference {
        difference.save(path(".difference.png")).ok();
    }
}

fn report(mismatches: Vec<Mismatch>) -> Result<()> {
    if mismatches.is_empty() {
        return Ok(());
    }
    let lines: Vec<String> = mismatches
        .iter()
        .map(
            |Mismatch {
                 name,
                 differing_pixels,
                 max_channel_difference,
                 saved_to,
             }| {
                format!(
                    "{name}: {differing_pixels} pixels differ, by up to {max_channel_difference}; \
                     see {}.*.png",
                    saved_to.display()
                )
            },
        )
        .collect();
    anyhow::bail!("{} images differ:\n{}", mismatches.len(), lines.join("\n"))
}
