use std::ops::Deref;

use futures::channel::oneshot;

use crate::{
    AnyView, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, ParentElement, PromptButton, PromptLevel, Render,
    StatefulInteractiveElement, Styled, Subscription, div, opaque_grey, white,
};

use super::Window;

/// The event emitted when a prompt's option is selected.
/// The usize is the index of the selected option, from the actions
/// passed to the prompt.
pub struct PromptResponse(pub usize);

/// A prompt that can be rendered in the window.
pub trait Prompt: EventEmitter<PromptResponse> + Focusable {}

impl<V: EventEmitter<PromptResponse> + Focusable> Prompt for V {}

/// A handle to a prompt that can be used to interact with it.
pub struct PromptHandle {
    sender: oneshot::Sender<usize>,
}

impl PromptHandle {
    pub(crate) fn new(sender: oneshot::Sender<usize>) -> Self {
        Self { sender }
    }

    /// Construct a new prompt handle from a view of the appropriate types
    pub fn with_view<V: Prompt + Render>(
        self,
        view: Entity<V>,
        window: &mut Window,
        cx: &mut App,
    ) -> RenderablePromptHandle {
        let mut sender = Some(self.sender);
        // This prompt replaces the active one, whose focus handle is about to be dropped.
        let previous_focus = match &window.prompt {
            Some(active) => active.previous_focus.clone(),
            None => window.focused(cx),
        };
        let window_handle = window.window_handle();
        let response_subscription =
            cx.subscribe(&view, move |_: Entity<V>, e: &PromptResponse, cx| {
                if let Some(sender) = sender.take() {
                    sender.send(e.0).ok();
                    window_handle
                        .update(cx, |_, window, cx| {
                            if let Some(prompt) = window.prompt.take()
                                && let Some(previous_focus) = &prompt.previous_focus
                            {
                                window.focus(previous_focus, cx);
                            }
                        })
                        .ok();
                }
            });

        window.focus(&view.focus_handle(cx), cx);

        RenderablePromptHandle {
            view: Box::new(view),
            previous_focus,
            _response_subscription: response_subscription,
        }
    }
}

/// A prompt handle capable of being rendered in a window.
pub struct RenderablePromptHandle {
    pub(crate) view: Box<dyn PromptViewHandle>,
    /// What to focus once the user answers.
    previous_focus: Option<FocusHandle>,
    /// Owns the response sender, so replacing a prompt cancels its receiver and ignores any later
    /// response from its view.
    _response_subscription: Subscription,
}

/// Use this function in conjunction with [App::set_prompt_builder] to force
/// GPUI to always use the fallback prompt renderer.
pub fn fallback_prompt_renderer(
    level: PromptLevel,
    message: &str,
    detail: Option<&str>,
    actions: &[PromptButton],
    handle: PromptHandle,
    window: &mut Window,
    cx: &mut App,
) -> RenderablePromptHandle {
    let renderer = cx.new(|cx| FallbackPromptRenderer {
        _level: level,
        message: message.to_string(),
        detail: detail.map(ToString::to_string),
        actions: actions.to_vec(),
        focus: cx.focus_handle(),
    });

    handle.with_view(renderer, window, cx)
}

/// The default GPUI fallback for rendering prompts, when the platform doesn't support it.
pub struct FallbackPromptRenderer {
    _level: PromptLevel,
    message: String,
    detail: Option<String>,
    actions: Vec<PromptButton>,
    focus: FocusHandle,
}

impl Render for FallbackPromptRenderer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let prompt = div()
            .cursor_default()
            .track_focus(&self.focus)
            .w_72()
            .bg(white())
            .rounded_lg()
            .overflow_hidden()
            .p_3()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .justify_around()
                    .child(div().overflow_hidden().child(self.message.clone())),
            )
            .children(self.detail.clone().map(|detail| {
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .justify_around()
                    .text_sm()
                    .mb_2()
                    .child(div().child(detail))
            }))
            .children(self.actions.iter().enumerate().map(|(ix, action)| {
                div()
                    .flex()
                    .flex_row()
                    .justify_around()
                    .border_1()
                    .border_color(opaque_grey(0.2, 0.5))
                    .mt_1()
                    .rounded_xs()
                    .cursor_pointer()
                    .text_sm()
                    .child(action.label().clone())
                    .id(ix)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PromptResponse(ix));
                        cx.stop_propagation();
                    }))
            }));

        div()
            .size_full()
            .child(
                div()
                    .size_full()
                    .bg(opaque_grey(0.5, 0.6))
                    .absolute()
                    .top_0()
                    .left_0(),
            )
            .child(
                div()
                    .size_full()
                    .absolute()
                    .top_0()
                    .left_0()
                    .flex()
                    .flex_col()
                    .justify_around()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .justify_around()
                            .child(prompt),
                    ),
            )
    }
}

impl EventEmitter<PromptResponse> for FallbackPromptRenderer {}

impl Focusable for FallbackPromptRenderer {
    fn focus_handle(&self, _: &crate::App) -> FocusHandle {
        self.focus.clone()
    }
}

pub(crate) trait PromptViewHandle {
    fn any_view(&self) -> AnyView;
}

impl<V: Prompt + Render> PromptViewHandle for Entity<V> {
    fn any_view(&self) -> AnyView {
        self.clone().into()
    }
}

pub(crate) enum PromptBuilder {
    Default,
    Custom(
        Box<
            dyn Fn(
                PromptLevel,
                &str,
                Option<&str>,
                &[PromptButton],
                PromptHandle,
                &mut Window,
                &mut App,
            ) -> RenderablePromptHandle,
        >,
    ),
}

impl Deref for PromptBuilder {
    type Target = dyn Fn(
        PromptLevel,
        &str,
        Option<&str>,
        &[PromptButton],
        PromptHandle,
        &mut Window,
        &mut App,
    ) -> RenderablePromptHandle;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Default => &fallback_prompt_renderer,
            Self::Custom(f) => f.as_ref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TestAppContext, WindowHandle};
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    struct Editor(FocusHandle);

    impl Render for Editor {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().track_focus(&self.0)
        }
    }

    struct TestPrompt {
        focus: FocusHandle,
        on_render: Rc<dyn Fn(&mut Window, &mut App)>,
    }

    impl Render for TestPrompt {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            (self.on_render)(window, cx);
            div().size_full().track_focus(&self.focus)
        }
    }

    impl EventEmitter<PromptResponse> for TestPrompt {}

    impl Focusable for TestPrompt {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus.clone()
        }
    }

    /// Opens a window with a focused editor. Returns the prompts that it opens, which stay alive
    /// even when they are no longer shown.
    fn open_editor(
        cx: &mut TestAppContext,
        on_render: impl Fn(&mut Window, &mut App) + 'static,
    ) -> (WindowHandle<Editor>, Rc<RefCell<Vec<Entity<TestPrompt>>>>) {
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let on_render: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(on_render);
        cx.update(|cx| {
            let prompts = prompts.clone();
            cx.set_prompt_builder(move |_, _, _, _, handle, window, cx| {
                let prompt = cx.new(|cx| TestPrompt {
                    focus: cx.focus_handle(),
                    on_render: on_render.clone(),
                });
                prompts.borrow_mut().push(prompt.clone());
                handle.with_view(prompt, window, cx)
            });
        });
        let window = cx.add_window(|_, cx| Editor(cx.focus_handle()));
        window
            .update(cx, |editor, window, cx| window.focus(&editor.0, cx))
            .unwrap();
        cx.run_until_parked_with_frame();
        (window, prompts)
    }

    fn prompt(window: &mut Window, cx: &mut App) -> oneshot::Receiver<usize> {
        window.prompt(PromptLevel::Info, "message", None, &["Ok", "Cancel"], cx)
    }

    fn open_prompt(
        window: WindowHandle<Editor>,
        cx: &mut TestAppContext,
    ) -> oneshot::Receiver<usize> {
        let receiver = window
            .update(cx, |_, window, cx| prompt(window, cx))
            .unwrap();
        cx.run_until_parked_with_frame();
        receiver
    }

    fn respond(prompt: &Entity<TestPrompt>, answer: usize, cx: &mut TestAppContext) {
        prompt.update(cx, |_, cx| cx.emit(PromptResponse(answer)));
        cx.run_until_parked_with_frame();
    }

    #[gpui::test]
    fn answering_a_replacement_prompt_restores_the_original_focus(cx: &mut TestAppContext) {
        for replacements in 0..3 {
            let (window, prompts) = open_editor(cx, |_, _| {});
            let mut receiver = open_prompt(window, cx);
            for _ in 0..replacements {
                let mut replaced = std::mem::replace(&mut receiver, open_prompt(window, cx));
                assert_eq!(replaced.try_recv(), Err(oneshot::Canceled));
            }

            let shown = prompts.borrow().last().unwrap().clone();
            window
                .update(cx, |_, window, cx| {
                    assert!(shown.focus_handle(cx).is_focused(window));
                })
                .unwrap();
            respond(&shown, 1, cx);

            assert_eq!(receiver.try_recv(), Ok(Some(1)));
            window
                .update(cx, |editor, window, _| {
                    assert!(!window.has_active_prompt());
                    assert!(editor.0.is_focused(window), "{replacements} replacements");
                })
                .unwrap();
        }
    }

    #[gpui::test]
    fn a_replaced_prompt_cannot_dismiss_its_replacement(cx: &mut TestAppContext) {
        let (window, prompts) = open_editor(cx, |_, _| {});
        let _replaced = open_prompt(window, cx);
        let mut receiver = open_prompt(window, cx);
        let [replaced, shown] = prompts.borrow().clone().try_into().ok().unwrap();

        respond(&replaced, 0, cx);
        assert_eq!(receiver.try_recv(), Ok(None));
        window
            .update(cx, |_, window, cx| {
                assert!(window.has_active_prompt());
                assert!(shown.focus_handle(cx).is_focused(window));
            })
            .unwrap();
    }

    #[gpui::test]
    fn a_prompt_opened_while_another_renders_replaces_it(cx: &mut TestAppContext) {
        let opened = Rc::new(Cell::new(false));
        let receiver = Rc::new(RefCell::new(None));
        let (window, prompts) = open_editor(cx, {
            let receiver = receiver.clone();
            move |window, cx| {
                if !opened.replace(true) {
                    *receiver.borrow_mut() = Some(prompt(window, cx));
                }
            }
        });
        let _replaced = open_prompt(window, cx);
        let [_, shown] = prompts.borrow().clone().try_into().ok().unwrap();

        respond(&shown, 1, cx);
        assert_eq!(
            receiver.borrow_mut().as_mut().unwrap().try_recv(),
            Ok(Some(1))
        );
        window
            .update(cx, |editor, window, _| {
                assert!(!window.has_active_prompt());
                assert!(editor.0.is_focused(window));
            })
            .unwrap();
    }
}
