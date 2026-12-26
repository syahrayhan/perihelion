//! Whether the page plays sound, and muting it. WebKit has both only as private
//! methods, so the page is asked for them first; without them there is no mute.

#[cfg(target_os = "macos")]
use std::time::Duration;

use gpui_kit::Context;
#[cfg(target_os = "macos")]
use gpui_kit::Task;

use super::{BrowserEvent, BrowserView};

/// How often the page is asked whether it plays sound.
#[cfg(target_os = "macos")]
const WATCH: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Audio {
    /// The page can tell and can be muted.
    supported: bool,
    playing: bool,
    /// The user's choice; a new page of this pane takes it over.
    muted: bool,
    #[cfg(target_os = "macos")]
    watch: Option<Task<()>>,
}

impl BrowserView {
    /// Whether the tab has a mute to offer.
    pub(crate) fn can_mute(&self) -> bool {
        self.audio.supported
    }

    pub(crate) fn muted(&self) -> bool {
        self.audio.muted
    }

    /// Whether the page plays sound, muted or not.
    pub(crate) fn playing_sound(&self) -> bool {
        self.audio.playing
    }

    pub(crate) fn set_muted(&mut self, muted: bool, cx: &mut Context<Self>) {
        self.audio.muted = muted;
        #[cfg(target_os = "macos")]
        self.apply_muted(cx);
        cx.emit(BrowserEvent::AudioChanged);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn pretend_sound(&mut self, playing: bool, cx: &mut Context<Self>) {
        self.audio.supported = true;
        self.audio.playing = playing;
        cx.emit(BrowserEvent::AudioChanged);
        cx.notify();
    }
}

#[cfg(target_os = "macos")]
mod native {
    use objc2::runtime::AnyObject;
    use objc2::{msg_send, sel};
    use wry::WebViewExtMacOS as _;

    use super::*;

    impl BrowserView {
        /// Follows a page that was just made.
        pub(in super::super) fn watch_audio(&mut self, cx: &mut Context<Self>) {
            self.apply_muted(cx);
            self.audio.watch = Some(cx.spawn(async move |this, cx| {
                while this.update(cx, |this, cx| this.read_audio(cx)).is_ok() {
                    cx.background_executor().timer(WATCH).await;
                }
            }));
        }

        pub(super) fn apply_muted(&self, cx: &Context<Self>) {
            let Some(page) = &self.page else { return };
            let webview = page.read(cx).raw().webview();
            let webview: &AnyObject = webview.as_ref();
            // `_WKMediaAudioMuted`, or `_WKMediaNoneMuted`.
            let state = usize::from(self.audio.muted);
            // SAFETY: on the main thread; the method is asked for first and takes
            // one `NSUInteger`.
            unsafe {
                let has: bool = msg_send![webview, respondsToSelector: sel!(_setPageMuted:)];
                if has {
                    let _: () = msg_send![webview, _setPageMuted: state];
                }
            }
        }

        fn read_audio(&mut self, cx: &mut Context<Self>) {
            let read = self.page.as_ref().map(|page| {
                let webview = page.read(cx).raw().webview();
                let webview: &AnyObject = webview.as_ref();
                // SAFETY: as above; `_isPlayingAudio` returns a `BOOL`.
                unsafe {
                    let tells: bool = msg_send![webview, respondsToSelector: sel!(_isPlayingAudio)];
                    let mutes: bool = msg_send![webview, respondsToSelector: sel!(_setPageMuted:)];
                    if !(tells && mutes) {
                        return (false, false);
                    }
                    (true, msg_send![webview, _isPlayingAudio])
                }
            });
            let (supported, playing) = read.unwrap_or_default();
            if (supported, playing) != (self.audio.supported, self.audio.playing) {
                (self.audio.supported, self.audio.playing) = (supported, playing);
                cx.emit(BrowserEvent::AudioChanged);
                cx.notify();
            }
        }
    }
}
