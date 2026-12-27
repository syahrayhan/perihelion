//! What WebKit waits on the user for: leaving a page with unsaved changes, and a
//! site's wish for the camera, the microphone or the location. Each of WebKit's
//! completion handlers is called exactly once: an unanswered question says no.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui_kit::{App, Context, Global};

use super::{BrowserEvent, BrowserView};

/// How long after the user asked to leave a page its question may still come.
const LEAVING: Duration = Duration::from_secs(5);
/// How long the user's own move counts as pending before its question is up: longer than
/// the page has to answer.
const PENDING: Duration = Duration::from_secs(1);
/// Characters shown of an origin in a question, as in T3 Code.
const MAX_ORIGIN: usize = 2_000;

/// Tells the app of a page refused the camera or microphone.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) const MEDIA_HOOK: &str = include_str!("media.js");

/// The devices of the hook's message, or none for another message.
pub(super) fn refused_media(body: &str) -> Option<Vec<Device>> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    if value.get("kind")?.as_str()? != "media-refused" {
        return None;
    }
    let devices = value.get("text")?.as_str()?.split(',');
    Some(
        devices
            .filter_map(|device| match device {
                "camera" => Some(Device::Camera),
                "microphone" => Some(Device::Microphone),
                _ => None,
            })
            .collect(),
    )
}

/// A completion handler. Dropped unanswered, it says no.
pub(super) struct Answer(Option<Box<dyn FnOnce(bool)>>);

impl Answer {
    pub(super) fn new(give: impl FnOnce(bool) + 'static) -> Self {
        Self(Some(Box::new(give)))
    }

    pub(super) fn give(mut self, yes: bool) {
        if let Some(give) = self.0.take() {
            give(yes);
        }
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if let Some(give) = self.0.take() {
            give(false);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Device {
    Camera,
    Microphone,
    Location,
}

/// A site's question that waits for the user.
struct Site {
    serial: u64,
    origin: String,
    devices: Vec<Device>,
    /// Those the user has not answered for yet.
    undecided: Vec<Device>,
    /// The profile's resets when it was asked.
    resets: u64,
    answer: Answer,
}

/// The questions of one view, shared with the delegate WebKit asks.
#[derive(Default)]
pub(super) struct Asks {
    /// When the user last asked to leave the page.
    leaving: Cell<Option<Instant>>,
    /// When the page was last found free to leave for another site.
    agreed: Cell<Option<Instant>>,
    leave: RefCell<Option<Answer>>,
    /// When the page was last asked about a move of the user's.
    checking: Cell<Option<Instant>>,
    /// A load for another site the page started, and whether it was the user's.
    page: RefCell<Option<(Answer, bool)>>,
    site: RefCell<Option<Site>>,
    serial: Cell<u64>,
    /// The profile's resets when this document was given the camera or microphone.
    granted: Cell<Option<u64>>,
}

impl Asks {
    /// The toolbar, a shortcut, a mouse button or the address bar leaves the page.
    pub(super) fn leaving(&self) {
        self.leaving.set(Some(Instant::now()));
    }

    /// Another document is there: what was asked to be left is left.
    pub(super) fn started(&self) {
        self.settled();
        self.granted.set(None);
        // Its question is about a page that is gone.
        self.site.take();
    }

    /// Nothing more comes of the last move.
    pub(super) fn settled(&self) {
        self.leaving.set(None);
        self.agreed.set(None);
        self.checking.set(None);
    }

    /// The page may be left as it is about to be: neither this app nor WebKit asks again.
    pub(super) fn agree(&self) {
        self.agreed.set(Some(Instant::now()));
    }

    pub(super) fn agreed(&self) -> bool {
        (self.agreed.get()).is_some_and(|at| at.elapsed() < LEAVING)
    }

    /// Holds the question to the user. False when one waits already.
    pub(super) fn hold_leave(&self, answer: Answer) -> bool {
        if self.leave.borrow().is_some() {
            return false;
        }
        *self.leave.borrow_mut() = Some(answer);
        true
    }

    /// The user's move waits for the page's answer.
    pub(super) fn checking(&self) {
        self.checking.set(Some(Instant::now()));
    }

    /// The page stayed: no move waits for its check.
    pub(super) fn checked(&self) {
        self.checking.set(None);
    }

    pub(super) fn is_checking(&self) -> bool {
        (self.checking.get()).is_some_and(|at| at.elapsed() < PENDING)
    }

    /// Whether a move of the user's is pending: no other one of the page's may replace it.
    pub(super) fn user_moving(&self) -> bool {
        self.asking_to_leave() || self.is_checking()
    }

    pub(super) fn asking_to_leave(&self) -> bool {
        self.leave.borrow().is_some()
    }

    /// Whether another move must wait: any while the user is asked, and the page's own
    /// while one of the user's is pending.
    pub(super) fn refuses(&self, by_user: bool) -> bool {
        self.asking_to_leave() || (!by_user && self.user_moving())
    }

    /// Holds a load the page started. An older one still held is answered no.
    pub(super) fn hold_page(&self, answer: Answer, by_user: bool) {
        let older = self.page.borrow_mut().replace((answer, by_user));
        drop(older);
    }

    pub(super) fn take_page(&self) -> Option<(Answer, bool)> {
        self.page.take()
    }

    /// The page has unsaved changes. True when the user is to be asked; a page's own
    /// navigation stays without a question, as in T3 Code.
    pub(super) fn ask_to_leave(&self, answer: Answer) -> bool {
        let by_user = (self.leaving.take()).is_some_and(|at| at.elapsed() < LEAVING);
        by_user && self.hold_leave(answer)
    }

    /// Holds a site's question. False, and no, when one waits already.
    pub(super) fn want(&self, origin: String, devices: Vec<Device>, answer: Answer) -> bool {
        if self.site.borrow().is_some() || origin.is_empty() || devices.is_empty() {
            return false;
        }
        self.serial.set(self.serial.get() + 1);
        *self.site.borrow_mut() = Some(Site {
            serial: self.serial.get(),
            origin,
            undecided: devices.clone(),
            devices,
            resets: 0,
            answer,
        });
        true
    }

    /// Whether WebKit waits for an answer.
    pub(super) fn asking(&self) -> bool {
        self.leave.borrow().is_some() || self.site.borrow().is_some()
    }

    /// No to everything, before the page goes.
    pub(super) fn drop_all(&self) {
        self.settled();
        self.granted.set(None);
        drop(self.page.take());
        drop(self.leave.take());
        drop(self.site.take());
    }
}

/// The camera, microphone and location answers, in memory only, by profile and origin.
pub(crate) struct Consent {
    decisions: HashMap<(String, Device, String), bool>,
    /// Bumped by each reset, so an answer to an older question restores nothing.
    resets: HashMap<String, u64>,
    /// Whether the system refuses Perihelion the device.
    pub(super) blocked: fn(Device) -> bool,
}

impl Default for Consent {
    fn default() -> Self {
        Self {
            decisions: HashMap::new(),
            resets: HashMap::new(),
            blocked: system_blocks,
        }
    }
}

impl Global for Consent {}

impl Consent {
    /// Clearing a profile's cookies forgets its camera and microphone answers, not the
    /// location ones, as in T3 Code.
    pub(super) fn forget(&mut self, profile: &str) {
        self.decisions
            .retain(|(of, device, _), _| of != profile || *device == Device::Location);
        *self.resets.entry(profile.to_owned()).or_default() += 1;
    }

    fn resets(&self, profile: &str) -> u64 {
        self.resets.get(profile).copied().unwrap_or_default()
    }

    fn get(&self, profile: &str, device: Device, origin: &str) -> Option<bool> {
        let key = (profile.to_owned(), device, origin.to_owned());
        self.decisions.get(&key).copied()
    }
}

/// Reading the status asks the user nothing.
#[cfg(all(target_os = "macos", not(test)))]
fn system_blocks(device: Device) -> bool {
    use objc2::{class, msg_send};
    use objc2_foundation::ns_string;
    let kind = match device {
        Device::Camera => ns_string!("vide"),
        Device::Microphone => ns_string!("soun"),
        Device::Location => return false,
    };
    // SAFETY: a class method of AVFoundation, which `video` links, taking a media type.
    let status: isize =
        unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: kind] };
    // Restricted and denied. With no status yet, macOS asks first, before Perihelion's own
    // question.
    matches!(status, 1 | 2)
}

#[cfg(any(not(target_os = "macos"), test))]
fn system_blocks(_: Device) -> bool {
    false
}

/// The question, in T3 Code's words.
fn question(origin: &str, devices: &[Device]) -> String {
    let mut origin: String = origin.chars().take(MAX_ORIGIN + 1).collect();
    if origin.chars().count() > MAX_ORIGIN {
        origin.pop();
        origin.push('…');
    }
    let what = match devices {
        [Device::Location] => return format!("{origin} wants to know your location"),
        [Device::Microphone] => "microphone",
        [Device::Camera] => "camera",
        _ => "camera and microphone",
    };
    format!("{origin} wants to use your {what}")
}

fn blocked_message(devices: &[Device]) -> String {
    let what = match devices {
        [Device::Microphone] => "microphone",
        [Device::Camera] => "camera",
        _ => "camera and microphone",
    };
    format!("macOS blocked Perihelion from using your {what}")
}

impl BrowserView {
    /// A site's question arrived: answered from memory, else put to the user.
    pub(super) fn site_wanted(&mut self, cx: &mut Context<Self>) {
        let profile = self.profile().to_owned();
        let consent = cx.default_global::<Consent>();
        let resets = consent.resets(&profile);
        let (serial, asks) = {
            let mut site = self.asks.site.borrow_mut();
            let Some(site) = site.as_mut() else { return };
            let known = |device: &Device| consent.get(&profile, *device, &site.origin);
            let refused = site.devices.iter().any(|d| known(d) == Some(false));
            let undecided: Vec<_> = (site.devices.iter().copied())
                .filter(|device| known(device).is_none())
                .collect();
            site.resets = resets;
            site.undecided = undecided;
            let asks = (!refused && !site.undecided.is_empty())
                .then(|| question(&site.origin, &site.undecided));
            (site.serial, asks)
        };
        match asks {
            Some(question) => cx.emit(BrowserEvent::SiteAsked { serial, question }),
            // Remembered: all allowed, or one of them refused.
            None => self.answer_site(serial, None, cx),
        }
    }

    /// The user's answer to the question `serial`; none when it could not be asked or
    /// memory answers it. A reset or another page in between makes it count for nothing.
    pub(crate) fn answer_site(&mut self, serial: u64, allow: Option<bool>, cx: &mut Context<Self>) {
        let held = self.asks.site.borrow().as_ref().map(|site| site.serial);
        if held != Some(serial) {
            return;
        }
        let Some(site) = self.asks.site.take() else {
            return;
        };
        let profile = self.profile().to_owned();
        let consent = cx.default_global::<Consent>();
        if consent.resets(&profile) != site.resets {
            return site.answer.give(false);
        }
        if let Some(allow) = allow {
            for device in &site.undecided {
                let key = (profile.clone(), *device, site.origin.clone());
                consent.decisions.insert(key, allow);
            }
        }
        let granted = (site.devices.iter())
            .all(|device| consent.get(&profile, *device, &site.origin) == Some(true));
        if !granted {
            return site.answer.give(false);
        }
        if site
            .devices
            .iter()
            .any(|device| *device != Device::Location)
        {
            self.asks.granted.set(Some(site.resets));
        }
        site.answer.give(true);
    }

    /// Whether the page on show keeps a camera or microphone that was since forgotten.
    pub(super) fn outlived_grant(&self, cx: &App) -> bool {
        let resets =
            (cx.try_global::<Consent>()).map_or(0, |consent| consent.resets(self.profile()));
        (self.asks.granted.get()).is_some_and(|at| at != resets)
    }

    /// A page was refused `devices`. Says so when it is macOS that refuses, once until the
    /// user moves: a page that loads itself again is not heard again.
    pub(super) fn media_refused(&mut self, devices: Vec<Device>, cx: &mut Context<Self>) {
        if self.agent.is_some() || self.told_blocked {
            return;
        }
        let consent = cx.default_global::<Consent>();
        let blocked: Vec<_> = (devices.into_iter())
            .filter(|device| (consent.blocked)(*device))
            .collect();
        if !blocked.is_empty() {
            self.told_blocked = true;
            cx.emit(BrowserEvent::SystemBlocked(blocked_message(&blocked)));
        }
    }

    /// The user's answer to "Leave this page?".
    pub(crate) fn answer_leave(&mut self, leave: bool, cx: &mut Context<Self>) {
        let Some(answer) = self.asks.leave.take() else {
            return;
        };
        answer.give(leave);
        if !leave {
            self.stayed_here(cx);
        }
    }
}

/// What the user does in the page that the page's question would take for the page's own
/// navigation: a mouse's Back or Forward button, which wry turns into `history.back()`,
/// and Reload or Back in WebKit's right-click menu.
#[cfg(target_os = "macos")]
pub(super) mod mouse {
    use std::cell::Cell;
    use std::ptr::NonNull;
    use std::time::{Duration, Instant};

    use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType};

    thread_local! {
        static LAST: Cell<Option<Instant>> = const { Cell::new(None) };
        static WATCHING: Cell<bool> = const { Cell::new(false) };
        /// A right-click menu was the last thing the user opened.
        static MENU: Cell<bool> = const { Cell::new(false) };
    }

    /// Watches the app's own events, once; it changes none.
    pub(crate) fn watch() {
        if WATCHING.replace(true) {
            return;
        }
        let seen = block2::RcBlock::new(|event: NonNull<NSEvent>| {
            // SAFETY: AppKit hands over a live event.
            let seen = unsafe { event.as_ref() };
            let kind = seen.r#type();
            // Only a mouse event has a button: AppKit raises for any other.
            let button = (kind == NSEventType::OtherMouseUp).then(|| seen.buttonNumber());
            let control = seen.modifierFlags().contains(NSEventModifierFlags::Control);
            noted(kind, button, control);
            event.as_ptr()
        });
        // SAFETY: the block hands the event on unchanged. The monitor lasts as long as
        // the app, so its handle is let go of.
        unsafe {
            let monitor = NSEvent::addLocalMonitorForEventsMatchingMask_handler(
                NSEventMask::OtherMouseUp
                    | NSEventMask::RightMouseDown
                    | NSEventMask::LeftMouseDown
                    | NSEventMask::KeyDown,
                &seen,
            );
            std::mem::forget(monitor);
        }
    }

    /// One event of the app's. A menu's own clicks and keys do not come here, so after a
    /// right-click the flag stands until the user clicks or types outside a menu.
    pub(super) fn noted(kind: NSEventType, button: Option<isize>, control: bool) {
        if matches!(button, Some(3 | 4)) {
            LAST.set(Some(Instant::now()));
        } else if kind == NSEventType::RightMouseDown
            || (kind == NSEventType::LeftMouseDown && control)
        {
            MENU.set(true);
        } else if kind == NSEventType::LeftMouseDown || kind == NSEventType::KeyDown {
            MENU.set(false);
        }
    }

    /// Whether an item of a right-click menu may have asked for what follows; once.
    pub(crate) fn menu_chosen() -> bool {
        MENU.replace(false)
    }

    pub(crate) fn just_pressed() -> bool {
        LAST.get()
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
    }
}

#[cfg(test)]
mod tests {
    use super::super::PageMessage;
    use super::*;
    use gpui_kit::{AppContext as _, Entity, TestAppContext, base::Root, px, size};
    use std::rc::Rc;

    /// The answers a completion handler was given.
    type Given = Rc<RefCell<Vec<bool>>>;

    fn answer(given: &Given) -> Answer {
        let given = given.clone();
        Answer::new(move |yes| given.borrow_mut().push(yes))
    }

    #[test]
    fn every_handler_is_called_once_and_only_the_users_leaving_is_asked_about() {
        let given = Given::default();
        let asks = Asks::default();
        // The page's own navigation: no question, and it stays.
        assert!(!asks.ask_to_leave(answer(&given)));
        assert_eq!(*given.borrow(), [false]);
        asks.leaving();
        assert!(asks.ask_to_leave(answer(&given)));
        // A second one while the first is open stays.
        asks.leaving();
        assert!(!asks.ask_to_leave(answer(&given)));
        assert_eq!(*given.borrow(), [false, false]);
        asks.drop_all();
        asks.drop_all();
        assert_eq!(*given.borrow(), [false, false, false]);
        // Once it has left, the next navigation is the page's own again.
        asks.leaving();
        asks.started();
        assert!(!asks.ask_to_leave(answer(&given)));
        // One that goes with its view still answers.
        let origin = "https://a.invalid".to_owned();
        assert!(asks.want(origin, vec![Device::Camera], answer(&given)));
        drop(asks);
        assert_eq!(given.borrow().len(), 5);
    }

    #[test]
    fn a_move_agreed_to_lasts_until_it_ends_and_a_held_load_is_cancelled_once() {
        let given = Given::default();
        let asks = Asks::default();
        for end in [Asks::started, Asks::settled, Asks::drop_all] {
            asks.agree();
            assert!(asks.agreed());
            end(&asks);
            assert!(!asks.agreed());
        }
        // The newer load takes the older one's place, which is answered no.
        asks.hold_page(answer(&given), false);
        asks.hold_page(answer(&given), true);
        assert_eq!(*given.borrow(), [false]);
        asks.drop_all();
        assert_eq!(*given.borrow(), [false, false]);
        assert!(asks.take_page().is_none());
        // The user's move is pending from its check to the end of its question.
        assert!(!asks.user_moving());
        asks.checking();
        assert!(asks.user_moving());
        asks.settled();
        assert!(asks.hold_leave(answer(&given)));
        assert!(asks.user_moving());
        asks.drop_all();
        assert!(!asks.user_moving());
        // A load the page had held before the user moved does not replace that move.
        asks.checking();
        assert!(asks.refuses(false) && !asks.refuses(true));
    }

    fn view(cx: &mut TestAppContext) -> (Entity<BrowserView>, Rc<RefCell<Vec<String>>>) {
        cx.update(gpui_kit::init);
        let mut owner = None;
        let _frame = cx.open_window(size(px(600.), px(400.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        let asked: Rc<RefCell<Vec<String>>> = Rc::default();
        let seen = asked.clone();
        cx.update(|app| {
            app.subscribe(&view, move |_, event: &BrowserEvent, _| match event {
                BrowserEvent::SiteAsked { serial, question } => {
                    seen.borrow_mut().push(format!("{serial} {question}"));
                }
                BrowserEvent::SystemBlocked(message) => seen.borrow_mut().push(message.clone()),
                _ => {}
            })
            .detach();
        });
        (view, asked)
    }

    #[gpui_kit::test]
    fn a_site_is_asked_about_once_per_device_until_the_profile_is_cleared(cx: &mut TestAppContext) {
        let (view, asked) = view(cx);
        let given = Given::default();
        let a = "https://a.invalid";
        let want = |cx: &mut TestAppContext, devices: &[Device]| {
            cx.update(|app| {
                view.update(app, |view, cx| {
                    assert!(view.asks.want(a.into(), devices.to_vec(), answer(&given)));
                    view.site_wanted(cx);
                })
            });
            cx.run_until_parked();
            std::mem::take(&mut *asked.borrow_mut())
        };
        let say = |cx: &mut TestAppContext, serial, allow| {
            cx.update(|app| view.update(app, |view, cx| view.answer_site(serial, allow, cx)));
            cx.run_until_parked();
            std::mem::take(&mut *given.borrow_mut())
        };
        use Device::{Camera, Location, Microphone};

        assert_eq!(
            want(cx, &[Camera]),
            [format!("1 {a} wants to use your camera")]
        );
        // Not asked at all, as when its tab is not on screen: no, and nothing remembered.
        assert_eq!(say(cx, 1, None), [false]);
        assert_eq!(want(cx, &[Camera]).len(), 1);
        assert_eq!(say(cx, 2, Some(true)), [true]);
        // Remembered: answered at once; the other device is asked for alone.
        assert_eq!(want(cx, &[Camera]), [""; 0]);
        assert_eq!(std::mem::take(&mut *given.borrow_mut()), [true]);
        assert_eq!(
            want(cx, &[Camera, Microphone]),
            [format!("4 {a} wants to use your microphone")]
        );
        assert_eq!(say(cx, 4, Some(false)), [false]);
        assert_eq!(want(cx, &[Camera, Microphone]), [""; 0]);
        assert_eq!(std::mem::take(&mut *given.borrow_mut()), [false]);
        assert_eq!(want(cx, &[Location]).len(), 1);
        assert_eq!(say(cx, 6, Some(true)), [true]);

        // A reset forgets camera and microphone, and makes an open question count for nothing.
        cx.update(|app| crate::browser_view::profile_cleared("default", app));
        assert_eq!(want(cx, &[Camera]).len(), 1);
        cx.update(|app| crate::browser_view::profile_cleared("default", app));
        assert_eq!(say(cx, 7, Some(true)), [false]);
        assert_eq!(want(cx, &[Camera]).len(), 1);
        // So does another page, and an old answer does not answer a newer question.
        cx.update(|app| view.update(app, |view, _| view.asks.started()));
        assert_eq!(std::mem::take(&mut *given.borrow_mut()), [false]);
        assert_eq!(want(cx, &[Camera]).len(), 1);
        assert_eq!(say(cx, 8, Some(true)), [false; 0]);
        assert_eq!(say(cx, 9, Some(false)), [false]);
        assert_eq!(want(cx, &[Location]), [""; 0]);
        assert_eq!(std::mem::take(&mut *given.borrow_mut()), [true]);

        // What macOS refuses is said, once a page load; a refusal of the user's is not.
        cx.update(|app| {
            app.default_global::<Consent>().blocked = |device| device == Device::Camera;
        });
        asked.borrow_mut().clear();
        view.update(cx, |view, cx| {
            view.media_refused(vec![Microphone], cx);
            view.media_refused(vec![Camera, Microphone], cx);
            view.media_refused(vec![Camera], cx);
        });
        cx.run_until_parked();
        let said = "macOS blocked Perihelion from using your camera";
        assert_eq!(*asked.borrow(), [said]);
        // Nothing the page does by itself is heard again: not another document of its own.
        view.update(cx, |view, cx| {
            view.asks.started();
            view.on_message(PageMessage::OpenHere("https://c.invalid/".into()), cx);
            view.media_refused(vec![Camera], cx);
        });
        cx.run_until_parked();
        assert_eq!(*asked.borrow(), [said]);
        // The user moving on is.
        view.update(cx, |view, cx| {
            view.navigate("https://b.invalid/".into(), cx);
            view.media_refused(vec![Camera], cx);
        });
        cx.run_until_parked();
        assert_eq!(*asked.borrow(), [said, said]);
    }

    #[gpui_kit::test]
    fn clearing_the_default_profile_drops_a_page_that_holds_a_camera(cx: &mut TestAppContext) {
        let (view, _) = view(cx);
        let given = Given::default();
        // Dropping a page forgets the address it was last asked for, which tells.
        let grant = |cx: &mut TestAppContext, device| {
            cx.update(|app| {
                view.update(app, |view, cx| {
                    view.requested = Some("https://a.invalid/".into());
                    let origin = "https://a.invalid".to_owned();
                    assert!(view.asks.want(origin, vec![device], answer(&given)));
                    view.site_wanted(cx);
                    let serial = view.asks.serial.get();
                    view.answer_site(serial, Some(true), cx);
                })
            });
        };
        let dropped = |cx: &mut TestAppContext, profile: &str| {
            cx.update(|app| crate::browser_view::profile_cleared(profile, app));
            cx.run_until_parked();
            cx.read(|app| view.read(app).requested.is_none())
        };
        // Location is not forgotten, so its page stays.
        grant(cx, Device::Location);
        assert!(!dropped(cx, "default"));
        grant(cx, Device::Camera);
        assert!(!dropped(cx, "another"), "another profile's page stays");
        assert!(dropped(cx, "default"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_right_click_menus_reload_or_back_is_the_users_own() {
        use objc2_app_kit::NSEventType as Kind;
        for (kind, control, menu) in [
            (Kind::RightMouseDown, false, true),
            (Kind::LeftMouseDown, true, true),
            (Kind::LeftMouseDown, false, false),
            (Kind::KeyDown, false, false),
        ] {
            mouse::noted(Kind::RightMouseDown, None, false);
            mouse::noted(kind, None, control);
            assert_eq!(mouse::menu_chosen(), menu, "{kind:?}, control {control}");
            assert!(!mouse::menu_chosen(), "once");
        }
        assert!(!mouse::just_pressed());
        mouse::noted(Kind::OtherMouseUp, Some(3), false);
        assert!(mouse::just_pressed());
    }

    #[test]
    fn only_the_hooks_own_message_names_devices() {
        let message = r#"{"kind":"media-refused","text":"camera,microphone"}"#;
        assert_eq!(
            refused_media(message),
            Some(vec![Device::Camera, Device::Microphone])
        );
        assert_eq!(refused_media(r#"{"kind":"console","text":"camera"}"#), None);
        assert_eq!(refused_media("not json"), None);
    }
}
