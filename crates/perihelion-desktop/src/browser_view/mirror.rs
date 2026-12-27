//! What a view does while its page is shown in a window of its own: it goes on drawing
//! off screen, hides secrets as a recording does, and gives pictures of the page itself,
//! never of the screen.

use async_channel::Receiver;
use gpui_kit::Context;

use super::automation::Picture;
use super::{BrowserView, Phase};

impl BrowserView {
    /// The separate window opens or closes.
    pub(crate) fn set_mirrored(&mut self, mirrored: bool, cx: &mut Context<Self>) {
        if self.mirrored == mirrored {
            return;
        }
        self.mirrored = mirrored;
        self.mirror_dressed.set(false);
        // Dressed for it, or as a recording alone wants it again.
        self.redress(cx);
        self.sync_native(cx);
        cx.notify();
    }

    /// A picture of the page, or none while one must not be taken: before its secrets
    /// are hidden, and while there is no page to see.
    pub(crate) fn mirror_frame(
        &self,
        width: f64,
        cx: &Context<Self>,
    ) -> Option<Receiver<Option<Picture>>> {
        let ready = self.mirrored
            && self.mirror_dressed.get()
            && self.phase == Phase::Showing
            && self.failure.is_none()
            && self.page.is_some();
        ready.then(|| self.picture(width, cx))
    }
}
