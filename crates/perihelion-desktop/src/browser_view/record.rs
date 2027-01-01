//! Records the pane to a video: pictures of the page itself, never of the screen, so nothing
//! of Perihelion's own around it is in them.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::{Duration, Instant};

use block2::RcBlock;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, button::ButtonVariants as _,
};
use gpui_kit::{App, AppContext as _, Context, Task};
use objc2::runtime::AnyObject;
use objc2_app_kit::NSImage;
use objc2_foundation::NSError;
use perihelion_core::ThreadId;
use perihelion_engine::AppSettings;
use wry::WebViewExtMacOS as _;

use super::video::{self, Frame, Picture};
use super::{BrowserEvent, BrowserView, Phase, native_js};
use crate::motion::Button;

const SCRIPT: &str = include_str!("record.js");
/// T3 Code has no limit. Pictures go straight to the file, so memory does not grow
/// with length, but the file does: 1 to 22 GB an hour at the writer's 2.5 to 50
/// Mbit/s. So one that is forgotten ends, and no recording takes the disk's last room.
const LIMIT: Duration = Duration::from_secs(2 * 60 * 60);
const MIN_FREE: u64 = 2 << 30;
const SPACE_EVERY: Duration = Duration::from_secs(5);
const AT_LIMIT: &str = "Recording stopped after 2 hours, the longest one recording runs.";
const DISK_LOW: &str = "Recording stopped because less than 2 GB of disk space is left.";
const HIDDEN: &str = "Recording stopped because its window is no longer on screen.";
const LEFT: &str = "Recording stopped because its page left the screen.";
const NO_SPACE: &str = "Couldn't start recording: less than 2 GB of disk space is left.";
/// A snapshot with no answer for this long no longer holds back the next.
const STUCK: Duration = Duration::from_secs(2);
const NO_START: &str = "Couldn't start recording. Reload the page and try again.";

/// The Browser settings a recording takes over, and where it goes.
pub(super) struct Options {
    rate: u16,
    keys: bool,
    mouse: bool,
    pub(super) folder: PathBuf,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            rate: 30,
            keys: false,
            mouse: false,
            folder: PathBuf::new(),
        }
    }
}

/// Free space that could not be asked for stops nothing.
fn low_on_space(free: Option<u64>) -> bool {
    free.is_some_and(|free| free < MIN_FREE)
}

pub(super) struct Recording {
    frames: SyncSender<Frame>,
    /// No pictures until the page is dressed again, so no secret shows meanwhile.
    dressed: Rc<Cell<bool>>,
    capture: Task<()>,
}

/// The theme's primary colour for a page script.
pub(super) fn primary_css(cx: &App) -> String {
    let color = gpui_kit::Rgba::from(cx.theme().primary);
    let channel = |value: f32| (value * 255.).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        channel(color.r),
        channel(color.g),
        channel(color.b)
    )
}

/// A recording still running when Perihelion quits is finished, waiting at most this long.
/// The wait is in the hook itself: GPUI gives the future it returns only a moment.
const QUIT_WAIT: Duration = Duration::from_secs(3);

pub(crate) fn finish_recordings_on_quit(cx: &mut App) {
    cx.on_app_quit(|_| {
        video::finish_all(QUIT_WAIT);
        std::future::ready(())
    })
    .detach();
}

impl BrowserView {
    pub(super) fn follow_recording_settings(&mut self, settings: &AppSettings) {
        self.record_options.rate = settings.browser_recording_frame_rate;
        self.record_options.keys = settings.browser_recording_show_keys;
        self.record_options.mouse = settings.browser_recording_show_mouse;
    }

    /// Where recordings are written.
    pub(crate) fn set_recording_folder(&mut self, folder: PathBuf) {
        self.record_options.folder = folder;
    }

    pub(super) fn record_button(&self, cx: &mut Context<Self>) -> Button {
        let recording = self.recording.is_some();
        let label = if recording {
            "Stop recording"
        } else {
            "Start recording"
        };
        let button = Button::new("browser-record")
            .xsmall()
            .icon(IconName::Video)
            .accessibility_label(label)
            .tooltip(label)
            .on_click(cx.listener(|this, _, _, cx| match this.recording {
                Some(_) => this.stop_recording(cx),
                None => this.start_recording(cx),
            }));
        match recording {
            true => button.danger().label("Stop"),
            false => button
                .ghost()
                .disabled(self.page.is_none() || self.phase != Phase::Showing),
        }
    }

    /// Runs `record.js` and answers whether it did. `recording` draws the pointer and
    /// what the settings ask for; without it only secrets are hidden.
    pub(super) fn dress(
        &self,
        start: bool,
        recording: bool,
        cx: &Context<Self>,
        then: impl Fn(bool) + 'static,
    ) -> bool {
        let Some(page) = &self.page else { return false };
        let color = primary_css(cx);
        let flag = |on: bool| if on && recording { "1" } else { "0" };
        native_js::call(
            page.read(cx).raw(),
            SCRIPT,
            &[
                ("op", if start { "start" } else { "stop" }),
                ("keys", flag(self.record_options.keys)),
                ("mouse", flag(self.record_options.mouse)),
                ("cursor", flag(true)),
                ("color", &color),
            ],
            move |answer| then(answer.as_deref() == Some("ok")),
        )
    }

    fn start_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording.is_some() || self.page.is_none() || self.phase != Phase::Showing {
            return;
        }
        if self.record_options.folder.as_os_str().is_empty() {
            return cx.emit(BrowserEvent::Failed(NO_START));
        }
        let path = self.record_options.folder.join(format!(
            "browser-recording-{}.mp4",
            perihelion_core::now_ms()
        ));
        if low_on_space(perihelion_engine::free_disk_space(
            &self.record_options.folder,
        )) {
            return cx.emit(BrowserEvent::Failed(NO_SPACE));
        }
        let rate = self.record_options.rate.clamp(1, 60);
        let (frames, result) = video::start(path, rate);
        let dressed = Rc::new(Cell::new(false));
        let ready = dressed.clone();
        if !self.dress(true, true, cx, move |ok| ready.set(ok)) {
            return cx.emit(BrowserEvent::Failed(NO_START));
        }
        let capture = self.capture_frames(frames.clone(), dressed.clone(), rate, cx);
        self.recording = Some(Recording {
            frames,
            dressed,
            capture,
        });
        // The owner waits for the file, however the recording ends.
        cx.emit(BrowserEvent::RecordingStarted(result));
        cx.notify();
    }

    fn capture_frames(
        &self,
        frames: SyncSender<Frame>,
        dressed: Rc<Cell<bool>>,
        rate: u16,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let step = Duration::from_secs(1) / u32::from(rate);
        let folder = self.record_options.folder.clone();
        cx.spawn(async move |this, cx| {
            let started = Instant::now();
            let mut space_asked = started;
            // When the snapshot still being taken was asked for.
            let asked: Rc<Cell<Option<Instant>>> = Rc::default();
            // The writer gave up: it says why to whoever waits for the file.
            let failed: Rc<Cell<bool>> = Rc::default();
            let ended = loop {
                if started.elapsed() >= LIMIT {
                    break Some(AT_LIMIT);
                }
                if space_asked.elapsed() >= SPACE_EVERY {
                    space_asked = Instant::now();
                    let folder = folder.clone();
                    let free = cx
                        .background_spawn(
                            async move { perihelion_engine::free_disk_space(&folder) },
                        )
                        .await;
                    if low_on_space(free) {
                        break Some(DISK_LOW);
                    }
                }
                cx.background_executor().timer(step).await;
                // A closed or minimised window is not one the user watches.
                let seen = this.update(cx, |this, cx| {
                    this.page.as_ref().is_some_and(|page| {
                        let window = page.read(cx).raw().webview().window();
                        window.is_some_and(|window| window.isVisible())
                    })
                });
                if failed.get() {
                    break None;
                }
                if !matches!(seen, Ok(true)) {
                    break Some(HIDDEN);
                }
                if !dressed.get() || asked.get().is_some_and(|at| at.elapsed() < STUCK) {
                    continue;
                }
                let (frames, asked, dressed) = (frames.clone(), asked.clone(), dressed.clone());
                let failed = failed.clone();
                let took = this.update(cx, |this, cx| {
                    let Some(page) = &this.page else { return };
                    asked.set(Some(Instant::now()));
                    let completion =
                        RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
                            asked.set(None);
                            // Dressing lost while this was taken: it may show a secret.
                            if !dressed.get() || !error.is_null() {
                                return;
                            }
                            // SAFETY: WebKit passes nil or a valid image.
                            let image = unsafe { image.cast::<AnyObject>().as_ref() };
                            if let Some(picture) = image.and_then(Picture::of) {
                                let at = started.elapsed();
                                if let Err(TrySendError::Disconnected(_)) =
                                    frames.try_send(Frame { picture, at })
                                {
                                    failed.set(true);
                                }
                            }
                        });
                    // SAFETY: on the main thread; WebKit copies the completion block.
                    unsafe {
                        page.read(cx)
                            .raw()
                            .webview()
                            .takeSnapshotWithConfiguration_completionHandler(None, &completion);
                    }
                });
                if took.is_err() {
                    return;
                }
            };
            let _ = this.update(cx, |this, cx| match ended {
                Some(why) => this.end_recording(why, cx),
                None => this.stop_recording(cx),
            });
        })
    }

    /// [`Self::stop_recording`] by something other than the user, who is told why.
    fn end_recording(&mut self, why: &'static str, cx: &mut Context<Self>) {
        if self.recording.is_some() {
            self.stop_recording(cx);
            cx.emit(BrowserEvent::RecordingEnded(why));
        }
    }

    /// A new document has no dressing: pictures stop until it has.
    pub(super) fn recording_page_left(&mut self) {
        self.mirror_dressed.set(false);
        if let Some(recording) = &self.recording {
            recording.dressed.set(false);
        }
    }

    /// Dresses the page for whoever takes pictures of it, or undresses it for nobody.
    pub(super) fn redress(&self, cx: &Context<Self>) {
        let recording = self.recording.as_ref().map(|r| r.dressed.clone());
        let mirror = self.mirrored.then(|| self.mirror_dressed.clone());
        // An annotation that is being pictured outlives a recording that ends.
        let pictured = self.annotating.as_ref().is_some_and(|a| a.collecting);
        let wanted = recording.is_some() || mirror.is_some() || pictured;
        self.dress(wanted, recording.is_some(), cx, move |ok| {
            for ready in recording.iter().chain(&mirror) {
                ready.set(ok && wanted);
            }
        });
    }

    /// [`Self::redress`] for the document that came on screen. Back can bring one that was left
    /// dressed, its fields unreadable: it is undressed, if that is no touch of the page.
    pub(super) fn dress_shown(&self, cx: &Context<Self>) {
        use wry::WebViewExtMacOS as _;
        let quiet = || {
            (self.page.as_ref())
                .is_some_and(|page| native_js::can_be_quiet(&page.read(cx).raw().webview()))
        };
        if self.recording.is_some() || self.mirrored || quiet() {
            self.redress(cx);
        }
    }

    /// Ends the recording; its file then reaches whoever was told it began.
    pub(crate) fn stop_recording(&mut self, cx: &mut Context<Self>) {
        let Some(Recording {
            frames,
            capture,
            dressed,
        }) = self.recording.take()
        else {
            return;
        };
        dressed.set(false);
        // The capture task holds the other sender.
        drop(capture);
        drop(frames);
        self.redress(cx);
        cx.notify();
    }

    /// The chat whose pane this is on screen for. A recording ends when that changes: the pane
    /// left the screen, or another chat took it.
    pub(crate) fn follow_screen(&mut self, chat: Option<ThreadId>, cx: &mut Context<Self>) {
        if self.on_screen_for != chat {
            self.on_screen_for = chat;
            self.end_recording(LEFT, cx);
            self.end_annotation(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_needs_room_left_on_the_disk() {
        assert!(low_on_space(Some(MIN_FREE - 1)));
        assert!(!low_on_space(Some(MIN_FREE)));
        // A folder that can't be asked about is left to the writer to fail on.
        assert!(!low_on_space(None));
        let here = std::env::temp_dir();
        assert!(perihelion_engine::free_disk_space(&here).is_some());
    }
}
