//! What a page in the user's browser pane may only do once the user said yes.

use std::rc::Rc;

use gpui_kit::component::{WindowExt as _, h_flex};

use super::*;
use crate::motion::Button;

/// Asks a yes-or-no question a page raised. Enter and Escape say no, so that typing into the
/// page cannot accept it. Nothing is asked over another dialog, so a page cannot stack them.
fn ask(
    window: &mut Window,
    cx: &mut App,
    title: SharedString,
    lines: Vec<SharedString>,
    yes: &'static str,
    answer: impl Fn(bool, &mut Window, &mut App) + 'static,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let answer = Rc::new(answer);
    crate::dialogs::alert(window, cx, move |alert, _, _| {
        let button = |id: &'static str, label: &'static str, yes: bool| {
            let answer = answer.clone();
            Button::new(id).label(label).on_click(move |_, window, cx| {
                window.close_dialog(cx);
                answer(yes, window, cx);
            })
        };
        let [enter, escape] = [answer.clone(), answer.clone()];
        let mut alert = alert.title(title.clone());
        for line in &lines {
            alert = alert.detail(div().child(line.clone()));
        }
        alert
            .footer(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(button("browser-ask-no", "Cancel", false).outline())
                    .child(button("browser-ask-yes", yes, true).primary()),
            )
            .on_ok(move |_, window, cx| {
                enter(false, window, cx);
                true
            })
            .on_cancel(move |_, window, cx| {
                escape(false, window, cx);
                true
            })
    });
}

impl Workspace {
    /// T3 Code's question for a certificate the system refused.
    #[cfg(target_os = "macos")]
    pub(super) fn ask_about_certificate(
        &mut self,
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
            "Trust it only if you know this certificate belongs to the site. Clearing this \
             browser profile's cookies forgets it."
                .to_owned(),
        ];
        let owner = cx.weak_entity();
        let asked = asked.clone();
        ask(
            window,
            cx,
            format!("{} has an untrusted certificate", asked.host()).into(),
            lines.into_iter().map(Into::into).collect(),
            "Trust and Remember",
            move |yes, _, cx| {
                if yes {
                    let _ = owner.update(cx, |this, cx| this.trust_certificate(&asked, cx));
                }
            },
        );
    }

    #[cfg(target_os = "macos")]
    fn trust_certificate(
        &mut self,
        asked: &crate::browser_view::trust::CertificateAsk,
        cx: &mut Context<Self>,
    ) {
        use crate::browser_view::trust;
        let Some((view, _)) = &self.browser else {
            return;
        };
        let view = view.clone();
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
                    this.browser.as_ref().unwrap().0.clone()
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
}
