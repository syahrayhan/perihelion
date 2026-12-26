//! The page shown for an address that did not load, as T3 Code's.

use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, button::ButtonVariants as _, h_flex,
    v_flex,
};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, assets::IconName, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_engine::PageFailure;

use super::BrowserView;
use crate::motion::Button;

/// The site of `url` with its port, or all of it.
fn site(url: &str) -> String {
    super::host(url).map_or_else(|| url.to_owned(), |host| host.to_string())
}

impl BrowserView {
    /// Whether the pane still shows the failed load `ask` is about.
    #[cfg(target_os = "macos")]
    pub(crate) fn waits_for(&self, ask: &super::trust::CertificateAsk) -> bool {
        self.agent.is_none()
            && ask.profile == self.profiles.current()
            && self
                .failure
                .as_ref()
                .and_then(|failure| url::Url::parse(&failure.url).ok())
                .and_then(|url| {
                    Some(perihelion_engine::certificate_origin(
                        url.host_str()?,
                        url.port_or_known_default()?,
                    ))
                })
                .is_some_and(|origin| origin == ask.origin)
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn failed_with(
        &mut self,
        failure: PageFailure,
        ask: super::trust::CertificateAsk,
        cx: &mut Context<Self>,
    ) {
        self.phase = super::Phase::Showing;
        self.on_message(super::PageMessage::Failed(failure), cx);
        self.on_message(super::PageMessage::Certificate(Box::new(ask)), cx);
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn page_left_for(&mut self, url: &str, cx: &mut Context<Self>) {
        self.on_message(super::PageMessage::External(url.to_owned()), cx);
    }

    /// What a page does on its own: loads itself again, then asks for a new window.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn page_moved_itself(&mut self, cx: &mut Context<Self>) {
        self.on_message(super::PageMessage::Started(String::new()), cx);
        let elsewhere = "https://c.invalid/".to_owned();
        self.on_message(super::PageMessage::OpenHere(elsewhere), cx);
    }

    /// Gives up on the address that failed for the page still loaded behind it.
    pub(super) fn leave_failure(&mut self, cx: &mut Context<Self>) -> bool {
        if self.failure.is_none() {
            return false;
        }
        #[cfg(target_os = "macos")]
        {
            let shown = self
                .page
                .as_ref()
                .and_then(|page| page.read(cx).raw().url().ok())
                .filter(|url| !url.is_empty() && url != "about:blank");
            if let Some(url) = shown {
                self.failure = None;
                self.url = Some(url.clone());
                self.requested = Some(url.clone());
                self.pending_address = Some(url.clone());
                cx.emit(super::BrowserEvent::Navigated(url));
                self.sync_native(cx);
                cx.notify();
            }
        }
        true
    }

    pub(super) fn render_unreachable(
        &self,
        failure: &PageFailure,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let open = self.failure_details;
        v_flex()
            .id("browser-unreachable")
            .size_full()
            .overflow_y_scroll()
            .items_center()
            .px_6()
            .py_8()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(440.))
                    .gap_3()
                    .child(
                        Icon::new(IconName::CircleAlert)
                            .size(px(32.))
                            .text_color(muted),
                    )
                    .child(
                        div()
                            .text_lg()
                            .font_semibold()
                            .child("This site can\u{2019}t be reached"),
                    )
                    .child(div().text_sm().text_color(muted).child(format!(
                        "{}: {}.",
                        site(&failure.url),
                        failure.message
                    )))
                    .when(open, |this| {
                        this.child(
                            v_flex()
                                .gap_1()
                                .p_3()
                                .border_1()
                                .border_color(cx.theme().border)
                                .rounded(cx.theme().radius)
                                .text_sm()
                                .child("Try:")
                                .children(
                                    [
                                        "Checking your connection",
                                        "Confirming the dev server is running",
                                        "Checking the proxy and the firewall",
                                    ]
                                    .map(|step| {
                                        div().text_color(muted).child(format!("\u{2022} {step}"))
                                    }),
                                ),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(failure.label.to_uppercase()),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .child(
                                Button::new("browser-failure-details")
                                    .outline()
                                    .small()
                                    .label(if open { "Hide details" } else { "Details" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.failure_details = !this.failure_details;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("browser-failure-reload")
                                    .primary()
                                    .small()
                                    .label("Reload")
                                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                            ),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::super::PageMessage;
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, base::Root, size};

    #[gpui_kit::test]
    fn a_page_that_does_not_load_says_why_until_it_is_reloaded(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(700.), px(600.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.navigate("https://nothing.invalid".into(), cx);
                let failure = perihelion_engine::page_failure(
                    "https://nothing.invalid/",
                    "NSURLErrorDomain",
                    -1003,
                    "",
                )
                .unwrap();
                view.on_message(PageMessage::Failed(failure), cx);
                assert!(view.failure().unwrap().contains("ERR_NAME_NOT_RESOLVED"));
                // WebKit's slash does not move the pane off the address asked for.
                assert_eq!(view.url(), Some("https://nothing.invalid"));
                // The page behind it moves on and never finishes: its own address shows.
                view.on_message(PageMessage::Started("https://a.invalid/evil".into()), cx);
                assert!(view.failure().is_none());
                assert_eq!(view.url(), Some("https://a.invalid/evil"));
                view.navigate("https://nothing.invalid".into(), cx);
                let failure = perihelion_engine::page_failure(
                    "https://nothing.invalid/",
                    "NSURLErrorDomain",
                    -1003,
                    "",
                );
                view.on_message(PageMessage::Failed(failure.unwrap()), cx);
            });
            window.render_frame(app);
            window.click("browser-failure-details", app);
            window.render_frame(app);
            assert!(view.read(app).failure_details);
            window.click("browser-failure-reload", app);
            assert!(view.read(app).failure.is_none());
        })
        .unwrap();
    }
}
