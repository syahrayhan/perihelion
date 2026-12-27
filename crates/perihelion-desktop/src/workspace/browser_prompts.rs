//! What a page in the user's browser pane may only do once the user said yes.

use gpui_kit::TaskExt as _;
use gpui_kit::component::{WindowExt as _, h_flex};

use super::*;
use crate::browser_view::BrowserView;
use crate::motion::Button;

/// What a question of a page is answered with.
struct Choice {
    /// The labels that say no and yes.
    no: &'static str,
    yes: &'static str,
    /// What Enter says; Escape always says no.
    enter: bool,
}

/// Asks a yes-or-no question a page raised. Nothing is asked over another dialog, so
/// a page cannot stack them: false then, and `answer` is never called.
fn ask(
    window: &mut Window,
    cx: &mut App,
    title: SharedString,
    lines: Vec<SharedString>,
    choice: Choice,
    answer: impl FnOnce(bool, &mut Window, &mut App) + 'static,
) -> bool {
    if window.has_active_dialog(cx) {
        return false;
    }
    // The first word counts. A dialog that something else closes drops every sender,
    // which says no: whoever waits for the answer is never left waiting.
    let (give, given) = async_channel::bounded::<bool>(1);
    window
        .spawn(cx, async move |cx| {
            let yes = given.recv().await.unwrap_or(false);
            cx.update(|window, cx| answer(yes, window, cx))
        })
        .detach_and_log_err(cx);
    let Choice { no, yes, enter } = choice;
    crate::dialogs::alert(window, cx, move |alert, _, _| {
        let button = |id: &'static str, label: &'static str, yes: bool| {
            let give = give.clone();
            Button::new(id).label(label).on_click(move |_, window, cx| {
                let _ = give.try_send(yes);
                window.close_dialog(cx);
            })
        };
        let [confirm, escape] = [give.clone(), give.clone()];
        let mut alert = alert.title(title.clone());
        for (index, line) in lines.iter().enumerate() {
            // A long address scrolls; it is never cut.
            alert = alert.detail(
                div()
                    .id(("browser-ask-line", index))
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .child(line.clone()),
            );
        }
        alert
            .footer(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(button("browser-ask-no", no, false).outline())
                    .child(button("browser-ask-yes", yes, true).primary()),
            )
            .on_ok(move |_, _, _| {
                let _ = confirm.try_send(enter);
                true
            })
            .on_cancel(move |_, _, _| {
                let _ = escape.try_send(false);
                true
            })
    });
    true
}

/// How the trust given to a certificate in `profile` can be taken back.
#[cfg(target_os = "macos")]
fn trust_ends(profile: &str) -> &'static str {
    if profile == perihelion_engine::DEFAULT_PROFILE {
        "Clearing this profile's cookies forgets it, but the site can stay trusted until \
         Perihelion restarts."
    } else if crate::browser_view::trust::kept(profile) {
        "Clearing this profile's cookies ends it."
    } else {
        "It is forgotten when Perihelion quits."
    }
}

impl Workspace {
    /// T3 Code's question before a page opens another app.
    pub(super) fn ask_to_open_external(
        &mut self,
        view: &Entity<BrowserView>,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scheme) = perihelion_engine::external_scheme(url) else {
            return;
        };
        let view = view.downgrade();
        let url = url.to_owned();
        ask(
            window,
            cx,
            format!("Open this {scheme} link?").into(),
            vec![
                "A page in the browser wants to open another application:".into(),
                url.clone().into(),
            ],
            // Enter says no, so that typing into the page cannot accept it.
            Choice {
                no: "Cancel",
                yes: "Open",
                enter: false,
            },
            move |yes, _, cx| {
                if yes {
                    cx.open_url(&url);
                } else {
                    let _ = view.update(cx, |view, _| view.told_no());
                }
            },
        );
    }

    /// T3 Code's question before a page with unsaved changes is left. Enter leaves, as
    /// there: it follows the user's own toolbar, not the page's asking.
    pub(super) fn ask_to_leave_page(
        &mut self,
        view: &Entity<BrowserView>,
        on_screen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = view.downgrade();
        let asked = on_screen
            && ask(
                window,
                cx,
                "Leave this page?".into(),
                vec!["Changes you made may not be saved.".into()],
                Choice {
                    no: "Stay",
                    yes: "Leave",
                    enter: true,
                },
                move |leave, _, cx| {
                    let _ = weak.update(cx, |view, cx| view.answer_leave(leave, cx));
                },
            );
        if !asked {
            view.update(cx, |view, cx| view.answer_leave(false, cx));
        }
    }

    /// A site's wish for the camera, the microphone or the location. A tab nobody sees,
    /// or one behind another question, is refused without it being remembered.
    pub(super) fn ask_for_site(
        &mut self,
        view: &Entity<BrowserView>,
        (serial, question): (u64, &str),
        on_screen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = view.downgrade();
        let asked = on_screen
            && ask(
                window,
                cx,
                question.to_owned().into(),
                Vec::new(),
                Choice {
                    no: "Block",
                    yes: "Allow",
                    enter: false,
                },
                move |allow, _, cx| {
                    let _ = weak.update(cx, |view, cx| view.answer_site(serial, Some(allow), cx));
                },
            );
        if !asked {
            view.update(cx, |view, cx| view.answer_site(serial, None, cx));
        }
    }

    /// What to do when macOS itself refuses a device a site was allowed.
    pub(super) fn tell_system_blocked(
        &mut self,
        message: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let message = SharedString::from(message.to_owned());
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            alert.title(message.clone()).description(
                "Allow Perihelion in System Settings › Privacy & Security, then restart \
                 Perihelion.",
            )
        });
    }

    /// T3 Code's question for a certificate the system refused.
    #[cfg(target_os = "macos")]
    pub(super) fn ask_about_certificate(
        &mut self,
        view: &Entity<BrowserView>,
        asked: &crate::browser_view::trust::CertificateAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let details = &asked.details;
        let lines = [
            asked.fault.reason().to_owned(),
            format!("Issued to: {}", details.subject),
            format!("Issued by: {}", details.issuer),
            format!("Valid: {} – {}", details.not_before, details.not_after),
            format!("Fingerprint: {}", details.fingerprint),
            format!(
                "Trust it only if you know this certificate belongs to the site. It then counts \
                 for every page in this browser profile, agents' tabs included. {}",
                trust_ends(&asked.profile)
            ),
        ];
        let owner = cx.weak_entity();
        let (view, asking) = (view.downgrade(), view.downgrade());
        let asked = asked.clone();
        ask(
            window,
            cx,
            format!("{} has an untrusted certificate", asked.host()).into(),
            lines.into_iter().map(Into::into).collect(),
            Choice {
                no: "Cancel",
                yes: "Trust and Remember",
                enter: false,
            },
            move |yes, _, cx| {
                if yes {
                    let _ = owner.update(cx, |this, cx| {
                        if let Some(view) = asking.upgrade() {
                            this.trust_certificate(&view, &asked, cx);
                        }
                    });
                } else {
                    let _ = view.update(cx, |view, _| view.told_no());
                }
            },
        );
    }

    #[cfg(target_os = "macos")]
    fn trust_certificate(
        &mut self,
        view: &Entity<BrowserView>,
        asked: &crate::browser_view::trust::CertificateAsk,
        cx: &mut Context<Self>,
    ) {
        use crate::browser_view::trust;
        // The page moved on while the question stood: nobody waits for this approval.
        if !view.read(cx).waits_for(asked) {
            return;
        }
        // Saved before it is trusted, so a failed write leaves the page blocked.
        if trust::kept(&asked.profile)
            && let Err(error) = self
                .engine
                .trust_certificate(&asked.profile, &asked.approval())
        {
            self.notice = Some(
                format!(
                    "Could not trust the certificate for {}: {error}. Check that the disk is \
                     not full and the data folder is writable, then try again.",
                    asked.host()
                )
                .into(),
            );
            cx.notify();
            return;
        }
        trust::remember(&asked.profile, asked.approval());
        view.update(cx, |view, cx| view.reload(cx));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use crate::browser_view::BrowserEvent;
    use crate::browser_view::trust::CertificateAsk;
    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt as _;
    use perihelion_engine::{CertificateDetails, CertificateFault, page_failure};

    #[gpui_kit::test]
    fn another_app_opens_only_after_yes_and_a_page_cannot_ask_in_a_loop(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let view = cx
            .update_window(window, |_, window, app| {
                owner.update(app, |this, cx| {
                    this.show_browser(window, cx);
                    this.browser_view(0).unwrap()
                })
            })
            .unwrap();
        cx.run_until_parked();
        let url = "zoommtg://example.invalid/join";
        // What the page's handler sends.
        let wish = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, _, app| {
                view.update(app, |view, cx| view.page_left_for(url, cx));
            })
            .unwrap();
            cx.run_until_parked();
        };
        let press = |cx: &mut TestAppContext, button: &'static str| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.click(button, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let asking = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| window.has_active_dialog(app))
                .unwrap()
        };
        wish(cx);
        assert!(asking(cx));
        assert_eq!(cx.opened_url(), None, "never without the question");
        press(cx, "browser-ask-no");
        wish(cx);
        press(cx, "browser-ask-no");
        wish(cx);
        assert!(!asking(cx), "told no twice");
        assert_eq!(cx.opened_url(), None);
        // Nothing the page does by itself makes it heard again.
        cx.update_window(window, |_, _, app| {
            view.update(app, |view, cx| view.page_moved_itself(cx));
        })
        .unwrap();
        wish(cx);
        assert!(!asking(cx), "still told no");
        // The user moving on does.
        cx.update_window(window, |_, _, app| {
            view.update(app, |view, cx| {
                view.navigate("https://b.invalid/".into(), cx)
            });
        })
        .unwrap();
        wish(cx);
        press(cx, "browser-ask-yes");
        assert_eq!(cx.opened_url().as_deref(), Some(url));
    }

    #[gpui_kit::test]
    fn a_question_closed_by_something_else_is_answered_no(cx: &mut TestAppContext) {
        let (_owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let given = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let question = |cx: &mut TestAppContext| {
            let given = given.clone();
            cx.update_window(window, |_, window, app| {
                let choice = Choice {
                    no: "Stay",
                    yes: "Leave",
                    enter: true,
                };
                let asked = ask(window, app, "Leave?".into(), Vec::new(), choice, {
                    move |yes, _, _| given.borrow_mut().push(yes)
                });
                assert!(asked);
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        question(cx);
        cx.update_window(window, |_, window, app| window.close_all_dialogs(app))
            .unwrap();
        // Two frames: the one on screen still holds the buttons.
        for _ in 0..2 {
            cx.update_window(window, |_, window, app| window.render_frame(app))
                .unwrap();
            cx.run_until_parked();
        }
        assert_eq!(*given.borrow(), [false]);
        // A button answers once, and the dialog's end adds nothing.
        question(cx);
        cx.update_window(window, |_, window, app| {
            window.click("browser-ask-yes", app)
        })
        .unwrap();
        cx.run_until_parked();
        for _ in 0..2 {
            cx.update_window(window, |_, window, app| window.render_frame(app))
                .unwrap();
            cx.run_until_parked();
        }
        assert_eq!(*given.borrow(), [false, true]);
    }

    #[gpui_kit::test]
    fn a_certificate_is_trusted_only_by_its_button(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let url = "https://localhost.invalid:8443/";
        let asked = CertificateAsk {
            profile: perihelion_engine::DEFAULT_PROFILE.into(),
            origin: "https://localhost.invalid:8443".into(),
            fault: CertificateFault::Authority,
            details: CertificateDetails {
                fingerprint: "sha256/x".into(),
                ..Default::default()
            },
        };
        let view = cx
            .update_window(window, |_, window, app| {
                owner.update(app, |this, cx| {
                    this.open_in_app_browser(url, window, cx);
                    this.browser_view(0).unwrap()
                })
            })
            .unwrap();
        let engine = cx.read(|app| owner.read(app).engine.clone());
        let ask_again = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, _, app| {
                view.update(app, |view, cx| {
                    let failure = page_failure(url, "NSURLErrorDomain", -1202, "").unwrap();
                    view.failed_with(failure, asked.clone(), cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
        };
        ask_again(cx);
        // Enter, as typed into a page, says no.
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.dispatch_action(
                Box::new(gpui_kit::base::actions::Confirm { secondary: false }),
                app,
            );
        })
        .unwrap();
        cx.run_until_parked();
        assert!(engine.certificate_approvals().is_empty());
        cx.update_window(window, |_, window, app| {
            assert!(!window.has_active_dialog(app))
        })
        .unwrap();
        ask_again(cx);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click("browser-ask-yes", app);
        })
        .unwrap();
        cx.run_until_parked();
        let kept = engine.certificate_approvals();
        assert_eq!(kept["default"], [asked.approval()]);
        // The event alone, for a page that is elsewhere by now, approves nothing.
        engine.forget_certificates("default").unwrap();
        cx.update_window(window, |_, window, app| {
            view.update(app, |_, cx| {
                cx.emit(BrowserEvent::Certificate(Box::new(asked.clone())))
            });
            window.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click("browser-ask-yes", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(engine.certificate_approvals().is_empty());
    }

    #[gpui_kit::test]
    fn a_page_cannot_ask_about_its_certificate_in_a_loop(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let url = "https://localhost.invalid:8443/";
        let asked = CertificateAsk {
            profile: perihelion_engine::DEFAULT_PROFILE.into(),
            origin: "https://localhost.invalid:8443".into(),
            fault: CertificateFault::Authority,
            details: CertificateDetails {
                fingerprint: "sha256/x".into(),
                ..Default::default()
            },
        };
        let view = cx
            .update_window(window, |_, window, app| {
                owner.update(app, |this, cx| {
                    this.open_in_app_browser(url, window, cx);
                    this.browser_view(0).unwrap()
                })
            })
            .unwrap();
        cx.run_until_parked();
        // What the page behind the failure does, again and again.
        let loads_it = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, _, app| {
                view.update(app, |view, cx| {
                    let failure = page_failure(url, "NSURLErrorDomain", -1202, "").unwrap();
                    view.failed_with(failure, asked.clone(), cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
        };
        let asking = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| window.has_active_dialog(app))
                .unwrap()
        };
        for _ in 0..2 {
            loads_it(cx);
            assert!(asking(cx));
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.click("browser-ask-no", app);
            })
            .unwrap();
            cx.run_until_parked();
        }
        loads_it(cx);
        assert!(!asking(cx), "told no twice");
        // The user's own Reload may ask again.
        cx.update_window(window, |_, _, app| {
            view.update(app, |view, cx| view.reload(cx))
        })
        .unwrap();
        loads_it(cx);
        assert!(asking(cx));
    }
}
