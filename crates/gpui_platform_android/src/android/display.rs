use anyhow::Result;
use gpui::{Bounds, DisplayId, Pixels, PlatformDisplay, Point, Size};
use std::{cell::Cell, rc::Rc, time::Duration};

/// The device's one display. Its size follows the host view's surface.
#[derive(Debug)]
pub(crate) struct AndroidDisplay {
    size: Rc<Cell<Size<Pixels>>>,
    uuid: uuid::Uuid,
}

impl AndroidDisplay {
    pub(crate) fn new(size: Rc<Cell<Size<Pixels>>>) -> Self {
        Self {
            size,
            uuid: uuid::Uuid::from_u128(0x6770_7569_616e_6472_6f69_6400_0000_0001),
        }
    }
}

impl PlatformDisplay for AndroidDisplay {
    fn id(&self) -> DisplayId {
        DisplayId::new(1)
    }

    fn uuid(&self) -> Result<uuid::Uuid> {
        Ok(self.uuid)
    }

    fn bounds(&self) -> Bounds<Pixels> {
        Bounds {
            origin: Point::default(),
            size: self.size.get(),
        }
    }

    fn refresh_interval(&self) -> Option<Duration> {
        None
    }
}
