//! What the owner of many browser tabs asks of one.

use gpui_kit::{App, Context};

use super::BrowserView;

impl BrowserView {
    /// The page's title, as its document last said.
    pub(crate) fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Takes over the zoom and the viewport of `from`, for its duplicate.
    pub(crate) fn copy_look(&mut self, from: (u16, perihelion_engine::BrowserViewport)) {
        (self.zoom, self.viewport) = from;
    }

    pub(crate) fn look(&self) -> (u16, perihelion_engine::BrowserViewport) {
        (self.zoom, self.viewport.clone())
    }

    /// Whether the tab holds a web view.
    pub(crate) fn has_web_view(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.page.is_some();
        #[cfg(not(target_os = "macos"))]
        false
    }

    /// Whether its web view does something that ending it would break off: sound,
    /// a recording, or the camera or microphone in use.
    #[cfg(target_os = "macos")]
    pub(crate) fn busy(&self, cx: &App) -> bool {
        use objc2::msg_send;
        use wry::WebViewExtMacOS as _;
        let captures = self.page.as_ref().is_some_and(|page| {
            let webview = page.read(cx).raw().webview();
            // SAFETY: on the main thread; two `WKMediaCaptureState`s, zero for none.
            unsafe {
                let camera: isize = msg_send![&*webview, cameraCaptureState];
                let microphone: isize = msg_send![&*webview, microphoneCaptureState];
                camera != 0 || microphone != 0
            }
        });
        self.recording.is_some()
            || self.playing_sound()
            || captures
            || self.asks.asking()
            || self.mirrored
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) fn busy(&self, _: &App) -> bool {
        false
    }

    /// Gives up the web view; the address loads again when the tab is next drawn.
    pub(crate) fn unload(&mut self, cx: &mut Context<Self>) {
        self.reset_element_pick(cx);
        self.pause_visual_review();
        self.drop_page(cx);
        self.loading = false;
        cx.notify();
    }
}
