//! Window icons through `xdg-toplevel-icon-v1`.

use gpui::BgraImage;
use wayland_protocols::xdg::{
    shell::client::xdg_toplevel::XdgToplevel,
    toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1,
};

use crate::linux::{Globals, wayland::shm::create_image_buffer};

/// Sets `image` as the icon of `toplevel`, applied with the surface's next commit.
pub(super) fn set_toplevel_icon(
    globals: &Globals,
    manager: &XdgToplevelIconManagerV1,
    toplevel: &XdgToplevel,
    image: &BgraImage,
) -> anyhow::Result<()> {
    ensure_square(image)?;
    let buffer = create_image_buffer(&globals.shm, &globals.qh, image)?;
    let icon = manager.create_icon(&globals.qh, ());
    icon.add_buffer(&buffer, 1);
    manager.set_icon(toplevel, Some(&icon));

    // The toplevel keeps its icon after the icon object is gone. The buffer only has to outlive
    // that object, so it is destroyed after it.
    icon.destroy();
    buffer.destroy();
    Ok(())
}

/// The protocol takes only square buffers.
fn ensure_square(image: &BgraImage) -> anyhow::Result<()> {
    let size = image.size();
    anyhow::ensure!(
        size.width == size.height,
        "window icon not set: Wayland needs a square image, not {}x{}",
        size.width.0,
        size.height.0
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_an_image_that_is_not_square() {
        for (width, height) in [(2, 1), (1, 2)] {
            let image = BgraImage::from_bgra(width, height, vec![255; 8]).unwrap();

            assert!(ensure_square(&image).is_err(), "{width}x{height}");
        }
    }
}
