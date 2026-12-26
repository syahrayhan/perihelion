//! A Device tab's name and hover text, as in T3 Code: "Rename" or a double
//! click puts a field in the tab, and the text names the host and the system.

use super::right_panel::Surface;
use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::Escape;
use perihelion_engine::{LOCAL_DEVICE_SOURCE, Platform};

/// The field in the tab being renamed.
pub(super) struct Renaming {
    pub(super) thread: ThreadId,
    pub(super) slot: u8,
    /// The device being named, whichever chat is on screen when the field closes.
    device: String,
    input: Entity<InputState>,
    _events: Subscription,
}

impl Workspace {
    /// What the Device tab in `slot` is called: its own name, else the device's.
    pub(super) fn device_tab_title(&self, slot: u8, cx: &App) -> Option<SharedString> {
        let view = self.device_view(slot)?.read(cx);
        let own = self.shown_tabs()?.device_names.get(&slot);
        match (own, view.device_id()) {
            (Some((device, name)), Some(id)) if device == id => Some(name.clone()),
            _ => view.title(),
        }
    }

    /// Whether the Device tab in `slot` has a device to name.
    pub(super) fn can_rename_tab(&self, slot: u8, cx: &App) -> bool {
        self.device_view(slot)
            .is_some_and(|view| view.read(cx).device_id().is_some())
    }

    pub(super) fn rename_device_tab(
        &mut self,
        slot: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let device = self
            .device_view(slot)
            .and_then(|view| view.read(cx).device_id().map(str::to_owned));
        let Some(device) = device else {
            return;
        };
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        let title = self.device_tab_title(slot, cx).unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.finish_rename(true, window, cx);
            }
        });
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.right.renaming = Some(Renaming {
            thread,
            slot,
            device,
            input,
            _events: events,
        });
        cx.notify();
    }

    /// Takes the field away; with `keep`, its text names the tab.
    pub(super) fn finish_rename(
        &mut self,
        keep: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(renaming) = self.right.renaming.take() else {
            return;
        };
        let name = renaming.input.read(cx).value().trim().to_owned();
        if keep && let Some(tabs) = self.right.tabs.get_mut(&renaming.thread) {
            // An empty name goes back to the device's.
            if name.is_empty() {
                tabs.device_names.remove(&renaming.slot);
            } else {
                tabs.device_names
                    .insert(renaming.slot, (renaming.device, name.into()));
            }
        }
        // A click elsewhere keeps the focus it moved.
        if renaming.input.focus_handle(cx).is_focused(window) {
            self.focus_tab(Surface::Device(renaming.slot), window, cx);
        }
        cx.notify();
    }

    pub(super) fn renaming_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.right
            .renaming
            .as_ref()
            .is_some_and(|renaming| renaming.input.focus_handle(cx).is_focused(window))
    }

    /// The field in place of `tab`'s title, while it is renamed.
    pub(super) fn rename_field(&self, tab: Surface, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.open.as_ref()?;
        let renaming = self.right.renaming.as_ref().filter(|renaming| {
            tab == Surface::Device(renaming.slot) && renaming.thread == open.thread.id
        })?;
        Some(
            div()
                .id("panel-tab-rename")
                .test_support()
                .w(px(96.))
                .min_w_0()
                // The tab must not take the click.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                    cx.stop_propagation();
                    this.finish_rename(false, window, cx);
                }))
                .child(
                    Input::new(&renaming.input)
                        .xsmall()
                        .aria_label("Device tab name"),
                )
                .into_any_element(),
        )
    }

    /// The host and the system under the title of a Device tab's hover text.
    pub(super) fn device_tab_detail(&self, tab: Surface, cx: &App) -> Option<SharedString> {
        let Surface::Device(slot) = tab else {
            return None;
        };
        let device = self.device_view(slot)?.read(cx).device()?;
        let host = if device.source == LOCAL_DEVICE_SOURCE || device.source.is_empty() {
            "This machine".to_owned()
        } else {
            let sources = self.engine.devices().sources();
            let found = sources
                .into_iter()
                .find(|source| source.id == device.source);
            found.map_or_else(|| "Device host".to_owned(), |source| source.label)
        };
        let system = match (device.version.as_str(), device.platform) {
            ("", Platform::Ios) => "iOS",
            ("", Platform::Android) => "Android",
            (version, _) => version,
        };
        Some(format!("{host} · {system}").into())
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_device_tab_is_renamed_in_place_and_keeps_the_name(cx: &mut TestAppContext) {
        // The device view asks the hub on a thread of its own.
        cx.executor().allow_parking();
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let tab = Surface::Device(1);
        // A field's events arrive once the step that caused them is over.
        let step = |cx: &mut TestAppContext, act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let title = |cx: &mut TestAppContext| {
            cx.read(|app| {
                let view = owner.read(app);
                assert!(view.right.renaming.is_none());
                view.device_tab_title(1, app).unwrap()
            })
        };
        step(cx, &|window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(tab, window, cx);
                let device = view.device_view(1).unwrap().clone();
                device.update(cx, |device, _| device.show_for_test("Pixel 9"));
                assert_eq!(view.device_tab_title(1, cx).unwrap(), "Pixel 9");
                assert_eq!(
                    view.device_tab_detail(tab, cx).unwrap(),
                    "This machine · iOS"
                );
                let entity = cx.entity().downgrade();
                let rows = view.tab_entries(tab, &entity, cx);
                assert_eq!(crate::menus::outline(&rows)[0], "Rename");
                view.rename_device_tab(1, window, cx);
            });
        });
        // The field has the keyboard with its text selected.
        step(cx, &|window, app| window.input("Test phone", app));
        step(cx, &|window, app| window.press("enter", app));
        assert_eq!(title(cx), "Test phone");

        // A double click asks for the name again.
        step(cx, &|window, app| {
            window.double_click("panel-tab-device", app)
        });
        step(cx, &|window, app| {
            assert!(window.try_find("panel-tab-rename").is_some());
            window.press("escape", app);
        });
        assert_eq!(title(cx), "Test phone");

        // Escape leaves the name as it was.
        step(cx, &|window, app| {
            owner.update(app, |view, cx| view.rename_device_tab(1, window, cx));
        });
        step(cx, &|window, app| window.input("Other", app));
        step(cx, &|window, app| window.press("escape", app));
        assert_eq!(title(cx), "Test phone");

        step(cx, &|window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[1], window, cx);
                view.open_thread(&ids[0], window, cx);
            });
        });
        // Changing chats with the field open names the tab of the chat left behind.
        step(cx, &|window, app| {
            owner.update(app, |view, cx| view.rename_device_tab(1, window, cx));
        });
        step(cx, &|window, app| window.input("Left open", app));
        step(cx, &|window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[1], window, cx);
                view.open_surface(tab, window, cx);
                let other = view.device_view(1).unwrap().clone();
                other.update(cx, |device, _| device.show_for_test("Pixel 8"));
            });
        });
        step(cx, &|_, app| {
            owner.update(app, |view, cx| {
                assert_eq!(view.device_tab_title(1, cx).unwrap(), "Pixel 8");
                let name = view.right.tabs[&ids[0]].device_names[&1].1.clone();
                assert_eq!(name, "Left open");
            });
        });

        step(cx, &|window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                view.close_surface(tab, window, cx);
                let tabs = &view.right.tabs[&ids[0]];
                assert!(tabs.device_names.is_empty(), "the name goes with its tab");
            });
        });
    }
}
