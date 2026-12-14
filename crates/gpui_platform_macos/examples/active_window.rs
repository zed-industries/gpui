//! Native regression test for GPUI #188. Run in an unlocked macOS GUI session:
//! `cargo run -j 3 -p gpui_platform_macos --example active_window`

#[cfg(target_os = "macos")]
fn main() {
    macos::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This example requires a macOS GUI session.");
}

#[cfg(target_os = "macos")]
mod macos {
    use std::{rc::Rc, time::Duration};

    use anyhow::{Context as _, Result, ensure};
    use futures::{FutureExt as _, channel::oneshot, select};
    use gpui::{
        AppContext as _, Application, AsyncApp, Context, IntoElement, Render, TitlebarOptions,
        Window, WindowHandle, WindowKind, WindowOptions, div,
    };
    use gpui_platform_macos::MacPlatform;
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;

    struct View;

    impl Render for View {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    pub(super) fn run() {
        Application::with_platform(Rc::new(MacPlatform::new(false))).run(|cx| {
            cx.activate(true);
            cx.spawn(async move |cx| {
                if let Err(error) = check_focus(cx).await {
                    eprintln!("{error:#}");
                    std::process::exit(1);
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }

    async fn check_focus(cx: &mut AsyncApp) -> Result<()> {
        let app = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
        ensure!(
            cx.update(|cx| cx.active_window().is_none()),
            "expected no active window before opening any windows"
        );
        let normal = open(cx, WindowKind::Normal).await?;
        check_active(cx, normal, "normal window")?;
        let normal_native = app.keyWindow().context("missing normal key window")?;

        for kind in [WindowKind::Dialog, WindowKind::PopUp] {
            let panel = open(cx, kind.clone()).await?;
            let panel_native = app.keyWindow().context("missing panel key window")?;
            ensure!(
                panel_native.windowNumber() != normal_native.windowNumber(),
                "{kind:?} did not replace the normal window as key"
            );
            check_active(cx, panel, &format!("{kind:?} is key"))?;

            normal_native.makeMainWindow();
            ensure!(
                normal_native.isMainWindow() && panel_native.isKeyWindow(),
                "expected the normal window to be main and {kind:?} to stay key"
            );
            check_active(cx, panel, &format!("{kind:?} is key while normal is main"))?;
            panel.update(cx, |_, window, _| window.remove_window())?;
        }
        Ok(())
    }

    async fn open(cx: &mut AsyncApp, kind: WindowKind) -> Result<WindowHandle<View>> {
        let title = format!("Active window regression: {kind:?}");
        let (sender, activated) = oneshot::channel();
        let window = cx
            .open_window(
                WindowOptions {
                    kind: kind.clone(),
                    titlebar: Some(TitlebarOptions {
                        title: Some(title.into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |window, cx| {
                    cx.new(|cx| {
                        if window.is_window_active() {
                            let _ = sender.send(());
                        } else {
                            let mut sender = Some(sender);
                            cx.observe_window_activation(window, move |_, window, _| {
                                if window.is_window_active()
                                    && let Some(sender) = sender.take()
                                {
                                    let _ = sender.send(());
                                }
                            })
                            .detach();
                        }
                        View
                    })
                },
            )
            .await?;
        select! {
            result = activated.fuse() => result?,
            () = cx.background_executor().timer(Duration::from_secs(5)).fuse() => {
                anyhow::bail!("{kind:?} never became active; run in an unlocked macOS GUI session");
            }
        }
        Ok(window)
    }

    fn check_active(cx: &mut AsyncApp, expected: WindowHandle<View>, scenario: &str) -> Result<()> {
        let expected = expected.window_id();
        let actual = cx.update(|cx| cx.active_window().map(|window| window.window_id()));
        ensure!(
            actual == Some(expected),
            "{scenario}: expected {expected:?}, got {actual:?}"
        );
        println!("{scenario}: {expected:?}");
        Ok(())
    }
}
