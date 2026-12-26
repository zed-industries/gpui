use gpui::AppLifecyclePhase;

#[derive(Clone, Copy)]
pub(crate) enum ActivityEvent {
    Start,
    Resume,
    Focus(bool),
    Pause,
    Stop,
    Destroy,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Lifecycle {
    pub(crate) visible: bool,
    resumed: bool,
    focused: bool,
}

impl Lifecycle {
    pub(crate) fn active(self) -> bool {
        self.focused && self.resumed && self.visible
    }

    pub(crate) fn apply(&mut self, event: ActivityEvent) -> Option<AppLifecyclePhase> {
        use AppLifecyclePhase::*;
        Some(match event {
            ActivityEvent::Start => {
                self.visible = true;
                Foreground
            }
            ActivityEvent::Resume => {
                self.resumed = true;
                Active
            }
            ActivityEvent::Focus(focused) => {
                self.focused = focused;
                return None;
            }
            ActivityEvent::Pause => {
                self.resumed = false;
                Inactive
            }
            ActivityEvent::Stop => {
                *self = Self::default();
                Background
            }
            ActivityEvent::Destroy => {
                *self = Self::default();
                Disconnected
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ActivityEvent::*;
    use AppLifecyclePhase::*;

    #[test]
    fn transient_focus_changes_do_not_background_the_activity() {
        let mut state = Lifecycle::default();
        for (event, phase, visible, active) in [
            (Start, Some(Foreground), true, false),
            (Resume, Some(Active), true, false),
            (Focus(true), None, true, true),
            (Focus(false), None, true, false),
            (Focus(true), None, true, true),
            (Pause, Some(Inactive), true, false),
            (Resume, Some(Active), true, true),
            (Pause, Some(Inactive), true, false),
            (Stop, Some(Background), false, false),
            (Start, Some(Foreground), true, false),
            (Resume, Some(Active), true, false),
            (Focus(true), None, true, true),
            (Destroy, Some(Disconnected), false, false),
        ] {
            assert_eq!(state.apply(event), phase);
            assert_eq!(state.visible, visible);
            assert_eq!(state.active(), active);
        }
    }
}
