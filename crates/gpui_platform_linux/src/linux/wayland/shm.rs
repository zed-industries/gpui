use std::{
    fs::File,
    io::{self, Write as _},
    os::fd::{AsFd as _, FromRawFd as _},
};

use anyhow::Context as _;
use gpui::BgraImage;
use wayland_client::{
    QueueHandle,
    protocol::{
        wl_buffer::WlBuffer,
        wl_shm::{Format, WlShm},
    },
};

use crate::linux::{WaylandClientStatePtr, premultiplied_bgra};

/// Copies `image` into a new buffer, which the caller must destroy.
pub(super) fn create_image_buffer(
    shm: &WlShm,
    qh: &QueueHandle<WaylandClientStatePtr>,
    image: &BgraImage,
) -> anyhow::Result<WlBuffer> {
    let size = image.size();
    let (width, height) = (size.width.0, size.height.0);
    let pixels = premultiplied_bgra(image);
    let len = pixels.len().try_into()?;
    let mut file = create_memfd().context("creating shared memory")?;
    file.write_all(&pixels).context("writing shared memory")?;

    let pool = shm.create_pool(file.as_fd(), len, qh, ());
    let buffer = pool.create_buffer(0, width, height, width * 4, Format::Argb8888, qh, ());
    pool.destroy();
    Ok(buffer)
}

fn create_memfd() -> io::Result<File> {
    // SAFETY: The name is a NUL-terminated string.
    let fd = unsafe { libc::memfd_create(c"gpui-image".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened and nothing else owns it.
    Ok(unsafe { File::from_raw_fd(fd) })
}
