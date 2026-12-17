//! Keep at most one drawable ahead of each window. `nextDrawable` can block
//! for a second and has no nonblocking variant or configurable timeout.
use crate::renderer::MetalRenderer;
use gpui::{BackgroundExecutor, DedicatedExecutor};
use objc2::{
    Message,
    rc::{Retained, autoreleasepool},
    runtime::ProtocolObject,
};
use objc2_foundation::NSSize;
use objc2_metal::MTLTexture;
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
use parking_lot::{Condvar, Mutex};
use std::{cell::OnceCell, sync::Arc, time::Duration};

type Drawable = Retained<ProtocolObject<dyn CAMetalDrawable>>;
const COLD_BUDGET: Duration = Duration::from_millis(2);

struct Layer(Retained<CAMetalLayer>);
struct AcquiredDrawable(Drawable);

// SAFETY: Only nextDrawable runs on the render thread, never AppKit or layer
// configuration. The layer is retained through that call, including if the
// window closes. This relies on Core Animation synchronizing acquisition with
// changes to drawableSize, contentsScale, opaque and presentsWithTransaction,
// and allowing release of the retained Metal layer on the worker.
unsafe impl Send for Layer {}
// SAFETY: Metal allows cross-thread drawable handoff. The worker relinquishes
// the retained drawable under the mutex before the window uses it.
unsafe impl Send for AcquiredDrawable {}

enum Phase {
    Queued(Layer),
    Acquiring { discard: bool },
    Complete(Option<AcquiredDrawable>),
}

struct Request {
    size: NSSize,
    phase: Phase,
}

#[derive(Default)]
struct Mailbox {
    request: Mutex<Option<Request>>,
    completed: Condvar,
}

/// Owns the only transition out of `Acquiring`. An early return or Rust
/// unwind publishes failure and wakes any waiting transaction.
struct Acquisition {
    mailbox: Arc<Mailbox>,
    layer: Layer,
    result: Option<AcquiredDrawable>,
}

impl Acquisition {
    fn run(mut self) {
        self.result = self.layer.0.nextDrawable().map(AcquiredDrawable);
    }
}

impl Drop for Acquisition {
    fn drop(&mut self) {
        let mut slot = self.mailbox.request.lock();
        let request = slot.as_mut().expect("in-flight request");
        if matches!(request.phase, Phase::Acquiring { discard: true }) {
            *slot = None;
        } else {
            request.phase = Phase::Complete(self.result.take());
        }
        drop(slot);
        self.mailbox.completed.notify_one();
    }
}

impl Mailbox {
    fn begin(self: &Arc<Self>) -> Option<Acquisition> {
        let mut slot = self.request.lock();
        let phase = &mut slot.as_mut()?.phase;
        // A transaction can cancel queued work before the worker runs.
        if !matches!(phase, Phase::Queued(_)) {
            return None;
        }
        let Phase::Queued(layer) = std::mem::replace(phase, Phase::Acquiring { discard: false })
        else {
            unreachable!()
        };
        Some(Acquisition {
            mailbox: self.clone(),
            layer,
            result: None,
        })
    }
}

pub(crate) enum Acquired {
    Drawable(Drawable),
    Synchronous,
    Pending,
    Failed,
}

#[derive(Default)]
pub(crate) struct DrawableRequest {
    worker: OnceCell<DedicatedExecutor>,
    mailbox: Arc<Mailbox>,
}

impl DrawableRequest {
    fn queue(
        &self,
        slot: &mut Option<Request>,
        layer: &CAMetalLayer,
        executor: &BackgroundExecutor,
    ) {
        let worker = self.worker.get_or_init(|| {
            let worker = executor.dedicated_executor();
            if !executor.is_test() {
                worker
                    .spawn(async {
                        // SAFETY: Set only this worker's name and priority. The main
                        // thread may wait for it during an AppKit transaction.
                        unsafe {
                            libc::pthread_setname_np(c"gpui-metal-drawable".as_ptr());
                            libc::pthread_set_qos_class_self_np(
                                libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                                0,
                            );
                        }
                    })
                    .detach();
            }
            worker
        });
        *slot = Some(Request {
            size: layer.drawableSize(),
            phase: Phase::Queued(Layer(layer.retain())),
        });
        let mailbox = self.mailbox.clone();
        worker
            .spawn(async move {
                // Include the release of the layer and any unwanted drawable.
                autoreleasepool(move |_| {
                    if let Some(acquisition) = mailbox.begin() {
                        acquisition.run();
                    }
                });
            })
            .detach();
    }

    pub(crate) fn prefetch(&self, layer: &CAMetalLayer, executor: &BackgroundExecutor) {
        let mut slot = self.mailbox.request.lock();
        if slot.is_none() {
            self.queue(&mut slot, layer, executor);
        }
    }

    pub(crate) fn discard(&self) {
        let mut slot = self.mailbox.request.lock();
        if let Some(Request {
            phase: Phase::Acquiring { discard },
            ..
        }) = slot.as_mut()
        {
            // Metal can't cancel the call. A new draw may still reclaim it.
            *discard = true;
        } else {
            let unused = slot.take();
            drop(slot);
            drop(unused);
        }
    }

    pub(crate) fn for_draw(
        &self,
        renderer: &MetalRenderer,
        executor: &BackgroundExecutor,
    ) -> Acquired {
        let layer = renderer.layer().expect("window renderer has a layer");
        let size = layer.drawableSize();
        let mut slot = self.mailbox.request.lock();
        // A resize must cover the new bounds in this refresh, even if the
        // display link beats AppKit's transaction callback to the draw.
        let synchronous = renderer.presents_with_transaction()
            || slot.as_ref().is_some_and(|request| request.size != size);
        let cold = match slot.as_mut().map(|request| &mut request.phase) {
            None if synchronous => return Acquired::Synchronous,
            None => {
                self.queue(&mut slot, layer, executor);
                true
            }
            Some(Phase::Acquiring { discard }) => std::mem::take(discard),
            Some(Phase::Queued(_) | Phase::Complete(_)) => false,
        };
        if synchronous {
            // Cancel queued work, but never race an acquisition already in Metal.
            while matches!(
                slot.as_ref().map(|r| &r.phase),
                Some(Phase::Acquiring { .. })
            ) {
                self.mailbox.completed.wait(&mut slot);
            }
        } else {
            // Only wait after idle. A pending prefetch never blocks animation.
            if cold && !executor.is_test() {
                self.mailbox.completed.wait_for(&mut slot, COLD_BUDGET);
            }
            if !matches!(slot.as_ref().map(|r| &r.phase), Some(Phase::Complete(_))) {
                return Acquired::Pending;
            }
        }
        let request = slot
            .take()
            .expect("request cannot be discarded during a draw");
        drop(slot);
        match request.phase {
            Phase::Complete(Some(AcquiredDrawable(drawable))) => {
                let texture = drawable.texture();
                if texture.width() == size.width as usize
                    && texture.height() == size.height as usize
                {
                    Acquired::Drawable(drawable)
                } else {
                    Acquired::Synchronous
                }
            }
            // Metal already attempted this frame. Don't pay a second timeout
            // during a transaction or keep retrying a static scene every tick.
            // The last image remains visible until the next invalidation.
            Phase::Complete(None) => Acquired::Failed,
            Phase::Queued(_) => Acquired::Synchronous,
            Phase::Acquiring { .. } => unreachable!("acquisition still in progress"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{DevicePixels, TestAppContext, size};

    #[gpui::test]
    fn drawable_lifecycle(cx: &mut TestAppContext) {
        let mut renderer = MetalRenderer::new(Default::default(), false, false).unwrap();
        renderer.update_drawable_size(size(DevicePixels(64), DevicePixels(64)));
        let layer = renderer.layer().unwrap().retain();
        let executor = &cx.background_executor;
        let request = DrawableRequest::default();
        let prefetch = || request.prefetch(&layer, executor);
        let draw = |renderer: &MetalRenderer| request.for_draw(renderer, executor);
        let resize = |width| layer.setDrawableSize(NSSize::new(width, 64.));
        let check_drawable = |renderer: &MetalRenderer, width| {
            let Acquired::Drawable(drawable) = draw(renderer) else {
                panic!("expected a drawable of width {width}");
            };
            assert_eq!(drawable.texture().width(), width);
        };

        // The first tick is too early. The next consumes the same request.
        prefetch();
        assert!(matches!(draw(&renderer), Acquired::Pending));
        cx.run_until_parked();
        check_drawable(&renderer, 64);

        // Resize both after the worker finishes and before it starts.
        prefetch();
        cx.run_until_parked();
        resize(80.);
        assert!(matches!(draw(&renderer), Acquired::Synchronous));
        prefetch();
        resize(96.);
        assert!(matches!(draw(&renderer), Acquired::Synchronous));
        prefetch();
        cx.run_until_parked();
        check_drawable(&renderer, 96);

        // Stand in for Metal returning nil. Report it once, then recover.
        prefetch();
        drop(request.mailbox.begin().unwrap());
        assert!(matches!(draw(&renderer), Acquired::Failed));
        assert!(matches!(draw(&renderer), Acquired::Pending));
        cx.run_until_parked();
        check_drawable(&renderer, 96);

        // Occlusion while inside Metal must discard the late result and
        // prevent a second acquisition until the first one returns.
        prefetch();
        let acquiring = request.mailbox.begin().unwrap();
        request.discard();
        prefetch();
        cx.run_until_parked();
        autoreleasepool(move |_| acquiring.run());
        assert!(request.mailbox.request.lock().is_none());

        renderer.set_presents_with_transaction(true);
        // Dropping an unfinished acquisition must publish failure, even for
        // a transaction. Check before drawing so a missing guard fails rather
        // than leaving the test waiting forever.
        prefetch();
        drop(request.mailbox.begin().unwrap());
        assert!(matches!(
            request.mailbox.request.lock().as_ref().map(|r| &r.phase),
            Some(Phase::Complete(None))
        ));
        assert!(matches!(draw(&renderer), Acquired::Failed));

        prefetch();
        cx.run_until_parked();
        check_drawable(&renderer, 96);
        prefetch();
        cx.run_until_parked();
        resize(112.);
        assert!(matches!(draw(&renderer), Acquired::Synchronous));
        prefetch();
        assert!(matches!(draw(&renderer), Acquired::Synchronous));
        cx.run_until_parked();
        assert!(request.mailbox.request.lock().is_none());

        // AppKit stops the link before a transaction. Finish only after the
        // transaction reclaims the call. Both outcomes must wake the waiter.
        let real =
            gpui::ForegroundExecutor::new(Arc::new(gpui_platform_apple::AppleDispatcher::new()))
                .background_executor();
        for fail in [false, true] {
            prefetch();
            let acquiring = request.mailbox.begin().unwrap();
            request.discard();
            real.dedicated()
                .name("test-drawable")
                .spawn(move |_| async move {
                    while matches!(
                        acquiring.mailbox.request.lock().as_ref().map(|r| &r.phase),
                        Some(Phase::Acquiring { discard: true })
                    ) {
                        std::thread::yield_now();
                    }
                    autoreleasepool(move |_| {
                        if fail {
                            drop(acquiring);
                        } else {
                            acquiring.run();
                        }
                    });
                })
                .detach();
            if fail {
                assert!(matches!(draw(&renderer), Acquired::Failed));
            } else {
                check_drawable(&renderer, 112);
            }
        }
    }
}
