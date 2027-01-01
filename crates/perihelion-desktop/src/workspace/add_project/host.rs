//! "Add project" from a source host the user is signed in to: pick it, name the repository,
//! and the clone form comes up filled in.

use perihelion_git::{
    HostSignIn, PrHost, PublishHost, SOURCE_HOSTS, host_sign_in, lookup_repository,
};

use gpui_kit::Task;

use super::super::publish_repository::accounts_of;
use super::*;

/// The hosts that can be cloned from, and the repository being looked up.
pub(super) struct Hosts {
    pub(super) ready: Vec<PublishHost>,
    pub(super) repository: Entity<InputState>,
    pub(super) lookup: Option<Task<()>>,
    _scan: Option<Task<()>>,
}

impl Hosts {
    pub(super) fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            ready: Vec::new(),
            repository: cx.new(|cx| InputState::new(window, cx)),
            lookup: None,
            _scan: None,
        }
    }
}

fn row_id(to: PublishHost) -> SharedString {
    format!("add-host-{to:?}").into()
}

impl AddProjectView {
    /// Asks each host not in `off` who is signed in, adding its row as the answer comes.
    pub(super) fn scan_hosts(&mut self, off: Vec<PrHost>, cx: &mut Context<Self>) {
        // Tests must not reach the user's programs.
        if cfg!(test) {
            return;
        }
        self.hosts._scan = Some(cx.spawn(async move |this, cx| {
            for host in SOURCE_HOSTS.into_iter().filter(|host| !off.contains(host)) {
                let found = cx.background_spawn(async move { host_sign_in(host) }).await;
                let added = this.update(cx, |this, cx| this.signed_in(host, &found, cx));
                if added.is_err() {
                    break;
                }
            }
        }));
    }

    fn signed_in(&mut self, host: PrHost, found: &HostSignIn, cx: &mut Context<Self>) {
        let HostSignIn::SignedIn(accounts) = found else {
            return;
        };
        let ready = PublishHost::ALL
            .into_iter()
            .filter(|to| to.host() == host && !accounts_of(*to, accounts).is_empty());
        self.hosts.ready.extend(ready);
        cx.notify();
    }

    pub(super) fn host_rows(&self, cx: &mut Context<Self>) -> Vec<Button> {
        let ready = self.hosts.ready.iter().copied();
        ready
            .map(|to| {
                source(
                    row_id(to),
                    IconName::Link,
                    format!("{} repository", to.label()),
                    format!("Clone {} {}", to.label(), to.path_hint()),
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.hosts.repository.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                        input.set_placeholder(to.path_hint(), window, cx);
                    });
                    this.show(Step::Repository(to), window, cx);
                }))
            })
            .collect()
    }

    pub(super) fn look_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Step::Repository(to) = self.step else {
            return;
        };
        if self.hosts.lookup.is_some() {
            return;
        }
        let name = self.hosts.repository.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some("Enter a repository.".into());
            cx.notify();
            return;
        }
        self.error = None;
        self.hosts.lookup = Some(cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_spawn(async move { lookup_repository(to, &name) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match found {
                Ok(url) => {
                    this.url
                        .update(cx, |input, cx| input.set_value(url, window, cx));
                    this.folder_typed = false;
                    this.fill_folder(window, cx);
                    this.show(Step::Clone, window, cx);
                }
                Err(error) => {
                    this.hosts.lookup = None;
                    this.error = Some(format!("Repository lookup failed: {error}").into());
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn repository_form(&self, to: PublishHost, cx: &mut Context<Self>) -> gpui_kit::Div {
        let looking = self.hosts.lookup.is_some();
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(format!("{} repository", to.label())),
                    )
                    .child(Input::new(&self.hosts.repository).id("clone-repository")),
            )
            .children(self.error_line(cx))
            .child(
                self.actions(
                    Button::new("repository-continue")
                        .primary()
                        .disabled(looking)
                        .label(if looking { "Looking up…" } else { "Continue" })
                        .on_click(cx.listener(|this, _, window, cx| this.look_up(window, cx))),
                    cx,
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{
        TestAppContext,
        test::{TestEventExt as _, TestWindowExt as _},
    };

    #[gpui_kit::test]
    fn a_signed_in_host_is_offered_and_leads_to_the_clone_form(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let view = cx
            .update_window(window, |_, window, app| {
                window.render_frame(app);
                let view = owner.update(app, |owner, cx| {
                    owner.add_project_dialog(None, Step::Sources, window, cx)
                });
                window.render_frame(app);
                assert!(window.try_find("add-host-GitHub").is_none());
                view.update(app, |view, cx| {
                    let signed = |account: &str| HostSignIn::SignedIn(vec![account.into()]);
                    view.signed_in(PrHost::GitHub, &signed("me on github.com"), cx);
                    view.signed_in(PrHost::GitLab, &HostSignIn::SignedOut, cx);
                    view.signed_in(PrHost::Bitbucket, &signed("me on bb.example"), cx);
                });
                window.render_frame(app);
                assert!(window.try_find("add-host-GitLab").is_none());
                assert!(window.try_find("add-host-Bitbucket").is_none());
                assert!(window.try_find("add-host-BitbucketDataCenter").is_some());
                window.click("add-host-GitHub", app);
                window.render_frame(app);
                // A full address needs no host's program.
                view.update(app, |view, cx| {
                    view.hosts.repository.update(cx, |input, cx| {
                        input.set_value("https://github.com/me/harbor.git", window, cx)
                    });
                });
                window.render_frame(app);
                window.click("repository-continue", app);
                view
            })
            .unwrap();
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert!(view.step == Step::Clone);
            assert_eq!(
                view.url.read(cx).value(),
                "https://github.com/me/harbor.git"
            );
            assert!(view.folder.read(cx).value().ends_with("harbor"));
        });
    }

    #[gpui_kit::test]
    fn a_held_enter_does_not_accept_the_suggested_folder(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let view = cx
            .update_window(window, |_, window, app| {
                window.render_frame(app);
                let view = owner.update(app, |owner, cx| {
                    owner.add_project_dialog(None, Step::Clone, window, cx)
                });
                window.render_frame(app);
                view
            })
            .unwrap();
        cx.run_until_parked();
        // With no folder an Enter that gets through says so, and clones nothing.
        let mut enter = |held| {
            cx.update_window(window, |_, window, app| {
                view.update(app, |view, cx| {
                    view.url.update(cx, |url, cx| {
                        url.set_value("https://github.com/me/harbor.git", window, cx);
                        url.focus(window, cx);
                    });
                });
                window.key_down("enter", held, app);
            })
            .unwrap();
            cx.run_until_parked();
            view.read_with(cx, |view, _| view.error.is_some())
        };
        assert!(!enter(true));
        assert!(enter(false));
    }
}
