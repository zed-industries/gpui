use futures::channel::oneshot;
use gpui::{
    DispatchEventResult, EmptyView, Platform, PlatformInput, PlatformWindow, TouchPhase,
    WindowBounds, WindowHandle, WindowId, WindowKind, WindowParams,
};
use gpui_platform_web::{WebBackendPreference, WebPlatform};
use std::{cell::RefCell, rc::Rc};
use wasm_bindgen::prelude::*;

fn main() {}

#[wasm_bindgen]
pub struct PointerFixture {
    _window: Box<dyn PlatformWindow>,
    _platform: Rc<WebPlatform>,
    samples: Rc<RefCell<Vec<f32>>>,
}

#[wasm_bindgen]
impl PointerFixture {
    pub fn drain(&self) -> Vec<f32> {
        self.samples.take()
    }
}

#[wasm_bindgen]
pub async fn open_pointer_fixture() -> Result<PointerFixture, JsValue> {
    let platform = Rc::new(WebPlatform::new_with_backend(
        false,
        WebBackendPreference::WebGl,
    ));
    let (sender, receiver) = oneshot::channel();
    platform.run(Box::new({
        let platform = platform.clone();
        move || {
            let handle = WindowHandle::<EmptyView>::new(WindowId::default());
            let window = platform.open_window(
                handle.into(),
                WindowParams {
                    window_bounds: WindowBounds::default(),
                    titlebar: None,
                    kind: WindowKind::Normal,
                    is_movable: true,
                    app_owns_titlebar_drag: false,
                    is_resizable: true,
                    is_minimizable: true,
                    focus: false,
                    show: true,
                    icon: None,
                    display_id: None,
                    app_id: None,
                    window_min_size: None,
                },
            );
            let result = window.map(|window| {
                let samples = Rc::new(RefCell::new(Vec::new()));
                window.on_input(Box::new({
                    let samples = samples.clone();
                    move |input| {
                        if let PlatformInput::Touch(touch) = input {
                            let phase = match touch.phase {
                                TouchPhase::Started => 0.,
                                TouchPhase::Moved => 1.,
                                TouchPhase::Ended => 2.,
                                TouchPhase::Cancelled => 3.,
                            };
                            let (predicted_x, predicted_y) = touch
                                .predicted_position
                                .map_or((f32::NAN, f32::NAN), |point| {
                                    (point.x.into(), point.y.into())
                                });
                            samples.borrow_mut().extend([
                                phase,
                                touch.position.x.into(),
                                touch.position.y.into(),
                                predicted_x,
                                predicted_y,
                            ]);
                        }
                        DispatchEventResult {
                            propagate: true,
                            default_prevented: false,
                        }
                    }
                }));
                PointerFixture {
                    _platform: platform,
                    _window: window,
                    samples,
                }
            });
            let _ = sender.send(result);
        }
    }));
    receiver
        .await
        .map_err(|error| JsValue::from_str(&error.to_string()))?
        .map_err(|error| JsValue::from_str(&error.to_string()))
}
