//! "Secret…" in the attach menu and `/secret`, as T3 Code's "Add a secret": a key or
//! password typed into a dialog of its own, then kept as a pasted one is.

use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::WindowExt as _;
use perihelion_engine::{PastedKey, key_name_problem, pasted_keys, saved_key_references};

/// The longest secret the dialog takes, as T3 Code.
const MOST: usize = 4096;

struct SecretForm {
    owner: WeakEntity<Workspace>,
    thread: ThreadId,
    /// The message as the dialog opened, and where in it the key goes.
    at: (SharedString, usize),
    /// The names the message's keys have.
    taken: Vec<String>,
    value: Entity<InputState>,
    name: Entity<InputState>,
    /// A name typed by hand is no longer guessed from the value.
    named: bool,
    _watch: [Subscription; 2],
}

impl SecretForm {
    fn problem(&self, cx: &App) -> Option<&'static str> {
        let name = self.name.read(cx).value();
        let name = name.trim();
        if name.is_empty() {
            None
        } else if self.taken.iter().any(|taken| taken == name) {
            Some("This message already has a key with that name.")
        } else {
            key_name_problem(name, &[]).map(
                |_| "Use letters, digits and underscores, starting with a letter or underscore.",
            )
        }
    }

    fn ready(&self, cx: &App) -> bool {
        let value = self.value.read(cx).value();
        !value.trim().is_empty()
            && value.len() <= MOST
            && !self.name.read(cx).value().trim().is_empty()
            && self.problem(cx).is_none()
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        let typed = self.value.read(cx).value().trim().to_owned();
        // A pasted `NAME=value` line saves only the key.
        let value = pasted_keys(&typed)
            .and_then(|(keys, _)| keys.into_iter().next())
            .map_or(typed, |key| key.value);
        let key = PastedKey {
            name: self.name.read(cx).value().trim().to_owned(),
            line: value.clone(),
            value,
        };
        let (thread, at) = (self.thread.clone(), self.at.clone());
        let _ = self.owner.update(cx, |owner, cx| {
            owner.add_secret(thread, key, at, window, cx)
        });
        window.close_dialog(cx);
    }

    fn buttons(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        h_flex()
            .gap_2()
            .child(
                Button::new("add-secret-cancel")
                    .ghost()
                    .label("Cancel")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("add-secret")
                    .primary()
                    .label("Add to message")
                    .disabled(!self.ready(cx))
                    .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
            )
    }
}

impl Render for SecretForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        let field = |id: &'static str, label: &'static str, input: Input| {
            v_flex()
                .gap_1p5()
                .child(div().text_sm().font_medium().child(label))
                .child(div().id(id).test_support().child(input.aria_label(label)))
        };
        v_flex()
            .gap_3()
            .child(field(
                "add-secret-value",
                "Value",
                Input::new(&self.value).mask_toggle(),
            ))
            .child(field("add-secret-name", "Name", Input::new(&self.name)))
            .children(
                self.problem(cx)
                    .map(|why| div().text_sm().text_color(palette.warning).child(why)),
            )
    }
}

impl Workspace {
    /// Opens the dialog; the key goes into the message at byte `at`.
    pub(super) fn open_add_secret(
        &mut self,
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let thread = open.thread.id.clone();
        let text = self.composer.read(cx).value();
        let mut taken: Vec<String> = saved_key_references(&text)
            .into_iter()
            .map(|(name, _)| name.to_owned())
            .collect();
        taken.extend(self.pending_key_names());
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste the secret")
                .masked(true)
        });
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("API_KEY"));
        let owner = cx.entity().downgrade();
        let form = cx.new(|cx: &mut Context<SecretForm>| {
            let typed = cx.subscribe_in(
                &value,
                window,
                |this: &mut SecretForm, value, event: &InputEvent, window, cx| match event {
                    InputEvent::Change if !this.named => {
                        let found = pasted_keys(value.read(cx).value().trim())
                            .and_then(|(keys, _)| keys.into_iter().next())
                            .map_or_else(String::new, |key| key.name);
                        this.name
                            .update(cx, |name, cx| name.set_value(found, window, cx));
                        cx.notify();
                    }
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => this.add(window, cx),
                    _ => {}
                },
            );
            let renamed = cx.subscribe_in(
                &name,
                window,
                |this: &mut SecretForm, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        this.named = true;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.add(window, cx),
                    _ => {}
                },
            );
            SecretForm {
                owner,
                thread,
                at: (text, at),
                taken,
                value: value.clone(),
                name: name.clone(),
                named: false,
                _watch: [typed, renamed],
            }
        });
        crate::dialogs::form(window, cx, move |dialog, _, cx| {
            dialog
                .title("Add a secret")
                .description(
                    "Kept out of chat, in a private file this agent's commands can read for \
                     24 hours",
                )
                .width(px(448.))
                .child(form.clone())
                .footer(form.update(cx, |form, cx| form.buttons(cx)))
        });
        value.update(cx, |input, cx| input.focus(window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_typed_secret_goes_into_the_message_as_a_private_file(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.executor().allow_parking();
        let value = "made up, typed by hand";
        cx.update_window(window, |_, w, app| {
            owner.update(app, |this, cx| {
                this.open_thread(&ids[0], w, cx);
                let composer = this.composer.clone();
                composer.update(cx, |state, cx| state.set_value("use /secret now", w, cx));
                composer.update(cx, |state, cx| {
                    state.set_selected_range(11..11, cx);
                    state.focus(w, cx);
                });
            });
            w.render_frame(app);
            w.press("enter", app);
            w.render_frame(app);
            assert!(w.has_active_dialog(app));
            assert_eq!(owner.read(app).composer.read(app).value(), "use  now");
            // Nothing to add yet.
            assert_eq!(w.find("add-secret").disabled(), Some(true));
            w.input(value, app);
            w.render_frame(app);
            assert_eq!(w.find("add-secret").disabled(), Some(true));
            w.click("add-secret-name", app);
            w.input("DEPLOY_PASSWORD", app);
            w.render_frame(app);
            w.click("add-secret", app);
            w.render_frame(app);
            assert!(!w.has_active_dialog(app));
        })
        .unwrap();
        for _ in 0..600 {
            cx.run_until_parked();
            if cx.update(|cx| owner.read(cx).pending_key_names().next().is_none()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let text = cx.update(|cx| owner.read(cx).composer.read(cx).value().to_string());
        assert!(!text.contains(value), "{text}");
        assert!(
            text.starts_with("use DEPLOY_PASSWORD (saved in `") && text.ends_with(" now"),
            "{text}"
        );
        let file = text.split('`').nth(1).unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), value);
    }
}
