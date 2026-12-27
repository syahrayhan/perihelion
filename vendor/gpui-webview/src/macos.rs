//! AppKit calls that do not depend on window composition.

use std::{
    cell::Cell,
    ptr::NonNull,
    rc::Rc,
    time::{Duration, Instant},
};

use block2::RcBlock;
use gpui::{
    App, FocusHandle, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, Window,
    point, px,
};
use objc2::{
    DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained, runtime::AnyObject, runtime::Sel,
};
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSView};
use objc2_foundation::{NSObjectProtocol as _, NSPoint, NSRect, NSSize};
use wry::{WebViewExtMacOS as _, WryWebView};

/// Perihelion: a view that clips a page to part of the window, as GPUI clips its
/// own content, and takes no clicks until it is told to.
pub(crate) struct Clip {
    view: Retained<ClipView>,
    /// Where the page was, and goes back to.
    parent: Retained<NSView>,
    wheeled: Rc<Cell<Wheeled>>,
    _watch_wheel: Option<EventMonitor>,
}

/// How long a wheel seen over a page can still be spent.
const SPENDABLE: Duration = Duration::from_millis(500);

/// The wheel the user turned over a page and nothing has spent, as a distance
/// toward the end, in GPUI's pixels.
#[derive(Clone, Copy, Default)]
struct Wheeled {
    since: Option<Instant>,
    distance: f32,
}

impl Wheeled {
    fn add(&mut self, distance: f32, now: Instant) {
        if self.since.is_none_or(|since| now - since > SPENDABLE) {
            *self = Self {
                since: Some(now),
                distance: 0.,
            };
        }
        self.distance += distance;
    }

    fn take(&mut self, now: Instant) -> f32 {
        let taken = std::mem::take(self);
        match taken.since {
            Some(since) if now - since <= SPENDABLE => taken.distance,
            _ => 0.,
        }
    }
}

define_class!(
    // SAFETY: an NSView that only changes what `hitTest:` answers.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PerihelionWebViewClip"]
    #[ivars = Cell<bool>]
    struct ClipView;

    impl ClipView {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> *mut NSView {
            if !self.ivars().get() {
                return std::ptr::null_mut();
            }
            // SAFETY: NSView's own method, with its own argument.
            let hit: *mut NSView = unsafe { msg_send![super(self), hitTest: point] };
            // Where the page does not reach, the click is for what lies below.
            if std::ptr::eq(hit.cast_const(), &**self as *const NSView) {
                return std::ptr::null_mut();
            }
            hit
        }
    }
);

impl Clip {
    /// Moves the page into a clipping view beside where it was.
    pub(crate) fn new(webview: &wry::WebView) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let page = webview.webview();
        // SAFETY: on the main thread, as the marker proves.
        let parent = unsafe { page.superview() }?;
        let view = ClipView::alloc(mtm).set_ivars(Cell::new(false));
        // SAFETY: NSView's designated initializer.
        let view: Retained<ClipView> =
            unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] };
        view.setClipsToBounds(true);
        view.setHidden(true);
        parent.addSubview(&view);
        view.addSubview(&page);
        let wheeled = Rc::new(Cell::new(Wheeled::default()));
        let _watch_wheel = watch_wheel(page, wheeled.clone());
        Some(Self {
            view,
            parent,
            wheeled,
            _watch_wheel,
        })
    }

    pub(crate) fn take_wheel(&self) -> f32 {
        let mut wheeled = self.wheeled.get();
        let distance = wheeled.take(Instant::now());
        self.wheeled.set(wheeled);
        distance
    }

    /// `document` is where the whole page lies and `visible` the part of it to
    /// show, both in points from the parent's top left.
    pub(crate) fn place(&self, webview: &wry::WebView, document: [f64; 4], visible: [f64; 4]) {
        let height = self.parent.bounds().size.height;
        let (outer, inner) = clip_frames(document, visible, height, self.parent.isFlipped());
        self.view.setFrame(outer);
        webview.webview().setFrame(inner);
    }

    pub(crate) fn set_hidden(&self, hidden: bool) {
        self.view.setHidden(hidden);
    }

    pub(crate) fn set_clickable(&self, clickable: bool) {
        self.view.ivars().set(clickable);
    }

    /// Puts the page back where it was.
    pub(crate) fn release(&self, webview: &wry::WebView) {
        self.parent.addSubview(&webview.webview());
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        self.view.removeFromSuperview();
    }
}

/// The frames of the clipping view in its parent and of the page inside it, from
/// rects of `x, y, width, height` measured from the parent's top left. AppKit
/// measures from the bottom left unless a view is flipped; the clip view is not.
fn clip_frames(
    document: [f64; 4],
    visible: [f64; 4],
    parent_height: f64,
    parent_flipped: bool,
) -> (NSRect, NSRect) {
    let [x, y, width, height] = visible;
    let top = if parent_flipped {
        y
    } else {
        parent_height - y - height
    };
    let outer = NSRect::new(NSPoint::new(x, top), NSSize::new(width, height));
    let [page_x, page_y, page_width, page_height] = document;
    let inner = NSRect::new(
        NSPoint::new(page_x - x, height - (page_y - y) - page_height),
        NSSize::new(page_width, page_height),
    );
    (outer, inner)
}

/// Notes the wheel turned over a page that takes it, before WebKit has it, so
/// that what the page passes on is never more than the user turned.
fn watch_wheel(page: Retained<WryWebView>, wheeled: Rc<Cell<Wheeled>>) -> Option<EventMonitor> {
    let block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a valid event and runs local monitors on the main thread.
        let ns_event = unsafe { event.as_ref() };
        if !ns_event.modifierFlags().contains(NSEventModifierFlags::Control)
            && over_page(&page, ns_event).is_some()
        {
            let delta = ns_event.scrollingDeltaY() as f32;
            // As GPUI reads it: points under the window's zoom, or lines of 20.
            let distance = if ns_event.hasPreciseScrollingDeltas() {
                delta / gpui_macos::content_zoom()
            } else {
                delta * 20.
            };
            let mut seen = wheeled.get();
            seen.add(-distance, Instant::now());
            wheeled.set(seen);
        }
        event.as_ptr()
    });
    // SAFETY: the handler returns the event it was given, which AppKit keeps alive.
    let monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::ScrollWheel, &block)
    }?;
    Some(EventMonitor { monitor })
}

/// The window's content view and where in it `event` lies, if it lies on the page.
fn over_page(page: &NSView, event: &NSEvent) -> Option<(Retained<NSView>, NSPoint)> {
    let mtm = MainThreadMarker::new()?;
    let window = event.window(mtm)?;
    if page.window().as_deref().map(|w| w as *const _) != Some(&*window as *const _) {
        return None;
    }
    let content = window.contentView()?;
    let location = event.locationInWindow();
    // SAFETY: runs on the main thread; the content view's superview is the window's frame
    // view.
    let frame = unsafe { content.superview() };
    let in_frame = frame.map_or(location, |frame| {
        frame.convertPoint_fromView(location, None)
    });
    (content.hitTest(in_frame)?.isDescendantOf(page)).then_some((content, location))
}

/// Watches events on the page, which AppKit sends straight to WebKit and never to GPUI.
/// Dropping the value stops watching.
pub(crate) struct EventMonitor {
    monitor: Retained<AnyObject>,
}

impl Drop for EventMonitor {
    fn drop(&mut self) {
        // SAFETY: `monitor` was returned by `addLocalMonitorForEventsMatchingMask:handler:`.
        unsafe { NSEvent::removeMonitor(&self.monitor) };
    }
}

/// Move GPUI focus to the page when it is clicked, as `linux::forward_mouse_down` does on
/// Linux.
///
/// With `forward_input`, the clicks are also dispatched to GPUI: each press on the page, and
/// its release when it comes, wherever the pointer is then. Leave it off when GPUI Fast's
/// window composition hosts the page, because composition already dispatches the presses and
/// releases over native views to GPUI.
pub(crate) fn forward_mouse_down(
    webview: &wry::WebView,
    focus_handle: FocusHandle,
    forward_input: bool,
    window: &Window,
    cx: &App,
) -> Option<EventMonitor> {
    let page = webview.webview();
    let handle = window.window_handle();
    let cx = cx.to_async();
    // The buttons pressed on the page whose release GPUI has not received yet.
    let pressed = Cell::new(0u64);
    let block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a valid event and runs local monitors on the main thread.
        let ns_event = unsafe { event.as_ref() };
        if let Some((input, focus)) = page_input(&page, ns_event, forward_input, &pressed) {
            let focus_handle = focus.then(|| focus_handle.clone());
            // The monitor runs inside AppKit's event dispatch; update GPUI once it is done.
            cx.spawn(async move |cx| {
                handle.update(cx, |_, window, cx| {
                    if let Some(input) = input {
                        window.dispatch_event(input, cx);
                    }
                    // The page has the keyboard now. GPUI focus follows it, so the window's
                    // edit commands reach the page, and moving GPUI focus elsewhere later
                    // gives the keyboard back to the GPUI view.
                    if let Some(focus_handle) = focus_handle {
                        window.focus(&focus_handle, cx);
                    }
                })
            })
            .detach();
        }
        event.as_ptr()
    });
    let mask = NSEventMask::LeftMouseDown
        | NSEventMask::RightMouseDown
        | NSEventMask::OtherMouseDown
        | NSEventMask::LeftMouseUp
        | NSEventMask::RightMouseUp
        | NSEventMask::OtherMouseUp;
    // SAFETY: the handler returns the event it was given, which AppKit keeps alive.
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) }?;
    Some(EventMonitor { monitor })
}

/// What a mouse event means for GPUI: the input to dispatch, if any, and whether GPUI focus
/// moves to the page. `pressed` holds the buttons pressed on the page and not yet released.
fn page_input(
    page: &NSView,
    event: &NSEvent,
    forward_input: bool,
    pressed: &Cell<u64>,
) -> Option<(Option<PlatformInput>, bool)> {
    let (button, down) = match event.r#type() {
        NSEventType::LeftMouseDown => (MouseButton::Left, true),
        NSEventType::RightMouseDown => (MouseButton::Right, true),
        NSEventType::OtherMouseDown => (MouseButton::Middle, true),
        NSEventType::LeftMouseUp => (MouseButton::Left, false),
        NSEventType::RightMouseUp => (MouseButton::Right, false),
        NSEventType::OtherMouseUp => (MouseButton::Middle, false),
        _ => return None,
    };
    let bit = 1u64.checked_shl(event.buttonNumber() as u32).unwrap_or(0);
    let mtm = MainThreadMarker::new()?;
    let window = event.window(mtm)?;
    if page.window().as_deref().map(|w| w as *const _) != Some(&*window as *const _) {
        return None;
    }
    let content = window.contentView()?;
    let location = event.locationInWindow();
    if down {
        over_page(page, event)?;
        if !forward_input {
            return Some((None, true));
        }
        pressed.set(pressed.get() | bit);
    } else {
        if !forward_input || pressed.get() & bit == 0 {
            return None;
        }
        pressed.set(pressed.get() & !bit);
    }
    let local = content.convertPoint_fromView(location, None);
    let y = if content.isFlipped() {
        local.y
    } else {
        content.frame().size.height - local.y
    };
    let zoom = gpui_macos::content_zoom();
    let position = point(px(local.x as f32 / zoom), px(y as f32 / zoom));
    let modifiers = modifiers(event.modifierFlags());
    let click_count = event.clickCount().max(1) as usize;
    let input = if down {
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count,
            first_mouse: false,
        })
    } else {
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            modifiers,
            click_count,
        })
    };
    Some((Some(input), down))
}

fn modifiers(flags: NSEventModifierFlags) -> Modifiers {
    Modifiers {
        control: flags.contains(NSEventModifierFlags::Control),
        alt: flags.contains(NSEventModifierFlags::Option),
        shift: flags.contains(NSEventModifierFlags::Shift),
        platform: flags.contains(NSEventModifierFlags::Command),
        function: flags.contains(NSEventModifierFlags::Function),
    }
}

/// Give the keyboard back to the GPUI view, if the page has it.
///
/// Wry's `focus_parent` makes the GPUI view the first responder unconditionally, so it would
/// also take the keyboard from another page in the same window.
pub(crate) fn release_keyboard(webview: &wry::WebView) {
    let page = webview.webview();
    let has_keyboard = page
        .window()
        .and_then(|window| window.firstResponder())
        .is_some_and(|responder| {
            responder
                .downcast_ref::<NSView>()
                .is_some_and(|view| view.isDescendantOf(&page))
        });
    if has_keyboard {
        let _ = webview.focus_parent();
    }
}

/// Run a standard AppKit edit command, such as `copy:`, on the page.
pub(crate) fn perform_edit_command(webview: &wry::WebView, command: Sel) {
    let page = webview.webview();
    if page.respondsToSelector(command) {
        // SAFETY: the page responds to `command`, an `NSResponder` edit action taking a sender.
        let _: *mut AnyObject = unsafe {
            objc2::msg_send![&*page, performSelector: command, withObject: None::<&AnyObject>]
        };
    }
}

/// Give the page an appearance of its own; `None` inherits the window's again.
pub(crate) fn set_theme(webview: &wry::WebView, theme: wry::Theme) {
    use objc2_app_kit::{
        NSAppearance, NSAppearanceCustomization as _, NSAppearanceNameAqua,
        NSAppearanceNameDarkAqua,
    };
    let name = match theme {
        wry::Theme::Dark => Some(unsafe { NSAppearanceNameDarkAqua }),
        wry::Theme::Light => Some(unsafe { NSAppearanceNameAqua }),
        _ => None,
    };
    let appearance = name.and_then(NSAppearance::appearanceNamed);
    webview.webview().setAppearance(appearance.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page 100 by 80, 30 of it above a clip that starts 50 from the top.
    #[test]
    fn a_clipped_page_keeps_its_place_and_size() {
        let (document, visible) = ([10., 20., 100., 80.], [10., 50., 100., 50.]);
        let (outer, inner) = clip_frames(document, visible, 600., false);
        assert_eq!((outer.origin.x, outer.origin.y), (10., 500.));
        assert_eq!((outer.size.width, outer.size.height), (100., 50.));
        // Its top is 30 above the clip's, which counts from the bottom.
        assert_eq!((inner.origin.x, inner.origin.y), (0., 0.));
        assert_eq!(inner.origin.y + inner.size.height, outer.size.height + 30.);
        let (outer, _) = clip_frames(document, visible, 600., true);
        assert_eq!(outer.origin.y, 50.);
    }

    #[test]
    fn only_a_wheel_just_seen_is_spent_and_only_once() {
        let now = Instant::now();
        let mut wheeled = Wheeled::default();
        assert_eq!(wheeled.take(now), 0.);
        wheeled.add(30., now);
        wheeled.add(12., now + SPENDABLE / 2);
        assert_eq!(wheeled.take(now + SPENDABLE), 42.);
        assert_eq!(wheeled.take(now + SPENDABLE), 0.);
        wheeled.add(30., now);
        assert_eq!(wheeled.take(now + SPENDABLE * 2), 0.);
        // Left unspent, it does not add to a later turn.
        wheeled.add(30., now);
        wheeled.add(5., now + SPENDABLE * 2);
        assert_eq!(wheeled.take(now + SPENDABLE * 2), 5.);
    }
}
