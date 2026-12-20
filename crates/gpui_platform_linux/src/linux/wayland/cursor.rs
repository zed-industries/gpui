use std::{
    collections::hash_map::Entry,
    fs::File,
    io::Write as _,
    os::fd::{AsFd as _, FromRawFd as _},
};

use super::client::WaylandClientStatePtr;
use crate::linux::Globals;
use crate::linux::{DEFAULT_CURSOR_ICON_NAME, log_cursor_icon_warning};
use anyhow::{Context as _, anyhow};
use gpui::{CustomCursor, DevicePixels, Point, Size};
use gpui_util::{ResultExt, collections::FxHashMap};

use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_pointer::WlPointer, wl_shm, wl_shm::WlShm};
use wayland_client::{Connection, QueueHandle};
use wayland_cursor::{CursorImageBuffer, CursorTheme};

pub(crate) struct Cursor {
    loaded_theme: Option<LoadedTheme>,
    size: u32,
    scaled_size: u32,
    surface: WlSurface,
    shm: WlShm,
    connection: Connection,
    queue_handle: QueueHandle<WaylandClientStatePtr>,
    /// Custom cursors by the output scale they were made for.
    custom: FxHashMap<(CustomCursor, i32), CustomCursorBuffer>,
}

struct CustomCursorBuffer {
    buffer: WlBuffer,
    size: Size<DevicePixels>,
    hotspot: Point<DevicePixels>,
}

pub(crate) struct LoadedTheme {
    theme: CursorTheme,
    name: Option<String>,
    scaled_size: u32,
}

impl Drop for Cursor {
    fn drop(&mut self) {
        self.loaded_theme.take();
        for (_, custom) in self.custom.drain() {
            custom.buffer.destroy();
        }
        self.surface.destroy();
    }
}

impl Cursor {
    pub(super) fn new(connection: &Connection, globals: &Globals, size: u32) -> Self {
        let mut this = Self {
            loaded_theme: None,
            size,
            scaled_size: size,
            surface: globals.compositor.create_surface(&globals.qh, ()),
            shm: globals.shm.clone(),
            connection: connection.clone(),
            queue_handle: globals.qh.clone(),
            custom: FxHashMap::default(),
        };
        this.set_theme_internal(None);
        this
    }

    fn set_theme_internal(&mut self, theme_name: Option<String>) {
        if let Some(loaded_theme) = self.loaded_theme.as_ref()
            && loaded_theme.name == theme_name
            && loaded_theme.scaled_size == self.scaled_size
        {
            return;
        }
        let result = if let Some(theme_name) = theme_name.as_ref() {
            CursorTheme::load_from_name(
                &self.connection,
                self.shm.clone(),
                theme_name,
                self.scaled_size,
            )
        } else {
            CursorTheme::load(&self.connection, self.shm.clone(), self.scaled_size)
        };
        if let Some(theme) = result
            .context("Wayland: Failed to load cursor theme")
            .log_err()
        {
            self.loaded_theme = Some(LoadedTheme {
                theme,
                name: theme_name,
                scaled_size: self.scaled_size,
            });
        }
    }

    pub(super) fn set_theme(&mut self, theme_name: String) {
        self.set_theme_internal(Some(theme_name));
    }

    fn set_scaled_size(&mut self, scaled_size: u32) {
        self.scaled_size = scaled_size;
        let theme_name = self
            .loaded_theme
            .as_ref()
            .and_then(|loaded_theme| loaded_theme.name.clone());
        self.set_theme_internal(theme_name);
    }

    pub(super) fn set_size(&mut self, size: u32) {
        self.size = size;
        self.set_scaled_size(size);
    }

    pub(super) fn set_custom(
        &mut self,
        wl_pointer: &WlPointer,
        serial_id: u32,
        cursor: CustomCursor,
        scale: i32,
    ) -> anyhow::Result<()> {
        let CustomCursorBuffer {
            buffer,
            size,
            hotspot,
        } = match self.custom.entry((cursor, scale)) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(create_custom_cursor_buffer(
                &self.shm,
                &self.queue_handle,
                cursor,
                scale,
            )?),
        };
        self.surface.set_buffer_scale(scale);
        wl_pointer.set_cursor(
            serial_id,
            Some(&self.surface),
            hotspot.x.0 / scale,
            hotspot.y.0 / scale,
        );
        self.surface.attach(Some(buffer), 0, 0);
        self.surface.damage(0, 0, size.width.0, size.height.0);
        self.surface.commit();
        Ok(())
    }

    pub(super) fn set_icon(
        &mut self,
        wl_pointer: &WlPointer,
        serial_id: u32,
        cursor_icon_names: &[&str],
        scale: i32,
    ) {
        self.set_scaled_size(self.size * scale as u32);

        let Some(loaded_theme) = &mut self.loaded_theme else {
            log::warn!("Wayland: Unable to load cursor themes");
            return;
        };
        let theme = &mut loaded_theme.theme;

        let buffer: &CursorImageBuffer;
        'outer: {
            for cursor_icon_name in cursor_icon_names {
                if let Some(cursor) = theme.get_cursor(cursor_icon_name) {
                    buffer = &cursor[0];
                    break 'outer;
                }
            }

            if let Some(cursor) = theme.get_cursor(DEFAULT_CURSOR_ICON_NAME) {
                buffer = &cursor[0];
                log_cursor_icon_warning(anyhow!(
                    "wayland: Unable to get cursor icon {:?}. \
                    Using default cursor icon: '{}'",
                    cursor_icon_names,
                    DEFAULT_CURSOR_ICON_NAME
                ));
            } else {
                log_cursor_icon_warning(anyhow!(
                    "wayland: Unable to fallback on default cursor icon '{}' for theme '{}'",
                    DEFAULT_CURSOR_ICON_NAME,
                    loaded_theme.name.as_deref().unwrap_or("default")
                ));
                return;
            }
        }

        let (width, height) = buffer.dimensions();
        let (hot_x, hot_y) = buffer.hotspot();

        self.surface.set_buffer_scale(scale);

        wl_pointer.set_cursor(
            serial_id,
            Some(&self.surface),
            hot_x as i32 / scale,
            hot_y as i32 / scale,
        );

        self.surface.attach(Some(buffer), 0, 0);
        self.surface.damage(0, 0, width as i32, height as i32);
        self.surface.commit();
    }
}

fn create_custom_cursor_buffer(
    shm: &WlShm,
    queue_handle: &QueueHandle<WaylandClientStatePtr>,
    cursor: CustomCursor,
    scale: i32,
) -> anyhow::Result<CustomCursorBuffer> {
    let (image, hotspot) = cursor.image_at_scale(scale as f32);
    let (width, height) = (image.size.width.0, image.size.height.0);
    // The protocol's ARGB format is little-endian on every machine.
    let pixels = image.premultiplied_bgra();
    // SAFETY: The name is a C string literal, and the checked descriptor has no other owner.
    let mut file = unsafe {
        let descriptor = libc::memfd_create(c"gpui-cursor".as_ptr(), libc::MFD_CLOEXEC);
        if descriptor < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        File::from_raw_fd(descriptor)
    };
    file.write_all(&pixels)?;
    let pool = shm.create_pool(file.as_fd(), pixels.len().try_into()?, queue_handle, ());
    let buffer = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wl_shm::Format::Argb8888,
        queue_handle,
        (),
    );
    pool.destroy();
    Ok(CustomCursorBuffer {
        buffer,
        size: image.size,
        hotspot,
    })
}
