//! The floating preview popped into a window of its own, as in T3 Code: a live picture
//! of the page, above other windows and on every space. No input reaches the page. It
//! goes with its tab, its chat and the main window.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{
    AnyWindowHandle, ImageSource, ObjectFit, RenderImage, StyledImage as _, Task, TaskExt as _,
    TitlebarOptions, WindowBounds, WindowKind, WindowOptions, img, size,
};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSView, NSWindow};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::agent_browser::Float;
use super::*;
use crate::browser_view::{Bitmap, BrowserView};
use crate::motion::Button;

/// 12 pictures a second, as T3 Code takes.
const STEP: Duration = Duration::from_millis(83);
/// A picture that does not come in this long no longer holds back the next.
const STUCK: Duration = Duration::from_secs(2);
const SIZE: (f32, f32) = (480., 320.);
const MIN_SIZE: (f32, f32) = (240., 160.);
/// The widest picture asked of the page, in points.
const WIDEST: f64 = 960.;
/// `NSFloatingWindowLevel`.
const FLOATING: isize = 3;

/// The windows open or opening, by chat and preview.
pub(super) type Popped = HashMap<(ThreadId, Float), Option<AnyWindowHandle>>;

struct PreviewWindow {
    // Weak: closing the main window or the tab ends this one.
    owner: WeakEntity<Workspace>,
    view: WeakEntity<BrowserView>,
    title: SharedString,
    frame: Option<Arc<RenderImage>>,
    /// Of the pixels in `frame`, so a page that did not change is not drawn again.
    seen: u64,
    _capture: Task<()>,
    _subscriptions: Vec<gpui_kit::Subscription>,
}

/// The window's name. While broadcasting, the page's title stays off it.
fn window_title(page: Option<&str>, broadcasting: bool) -> SharedString {
    match page {
        _ if broadcasting => "Perihelion".into(),
        Some(title) => format!("Preview · {title}").into(),
        None => "Browser preview".into(),
    }
}

/// The content size for a page of `aspect`, keeping the area of `current`.
fn fitted(current: (f32, f32), aspect: f32) -> (f32, f32) {
    let width = (current.0 * current.1 * aspect).sqrt().max(MIN_SIZE.0);
    (width, (width / aspect).max(MIN_SIZE.1))
}

impl Workspace {
    pub(super) fn preview_window_button(
        &self,
        chat: &ThreadId,
        float: Float,
        cx: &mut Context<Self>,
    ) -> Button {
        let out = self
            .agent_browsers
            .popped
            .contains_key(&(chat.clone(), float));
        let label = if out {
            "Close separate window"
        } else {
            "Pop into separate window"
        };
        let chat = chat.clone();
        Button::new("browser-float-window")
            .ghost()
            .xsmall()
            .icon(IconName::PictureInPicture2)
            .toggled(out)
            .accessibility_label(label)
            .tooltip(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_preview_window(chat.clone(), float, cx)
            }))
    }

    fn toggle_preview_window(&mut self, chat: ThreadId, float: Float, cx: &mut Context<Self>) {
        cx.notify();
        let key = (chat, float);
        // The window sees that it is gone from the list and closes.
        if self.agent_browsers.popped.remove(&key).is_some() {
            return;
        }
        let view = match float {
            Float::Pane(slot) => self.browsers.view(&(key.0.clone(), slot)),
            Float::Agent(slot) => self.agent_browsers.view(&(key.0.clone(), slot)),
        };
        let Some(view) = view.cloned() else { return };
        self.agent_browsers.popped.insert(key.clone(), None);
        let owner = cx.entity();
        // Opening a window draws it, which reads this view: not while it is being updated.
        cx.defer(move |cx| open(owner, key, view, cx));
    }
}

fn open(owner: Entity<Workspace>, key: (ThreadId, Float), view: Entity<BrowserView>, cx: &mut App) {
    let title = window_title(
        view.read(cx).title(),
        owner.read(cx).settings.broadcast_mode,
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(
            None,
            size(px(SIZE.0), px(SIZE.1)),
            cx,
        )),
        window_min_size: Some(size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
        app_id: Some("io.github.syahrayhan.perihelion".into()),
        // A panel that takes neither the keyboard nor the app to the front, on every space.
        kind: WindowKind::PopUp,
        focus: false,
        is_minimizable: false,
        titlebar: Some(TitlebarOptions {
            title: Some(title.clone()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (holder, id) = (owner.clone(), key.clone());
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| PreviewWindow::new(owner, key, view, title, window, cx))
    });
    cx.spawn(async move |cx| {
        let (window, _) = opened.await?;
        cx.update(|cx| {
            let held = holder.update(cx, |this, _| {
                let held = this.agent_browsers.popped.get_mut(&id);
                held.map(|held| *held = Some(window)).is_some()
            });
            if !held {
                // Closed while it was opening.
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

/// The system's window behind `window`; none in tests.
fn native(window: &Window) -> Option<Retained<NSWindow>> {
    let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    // SAFETY: the handle of a live window holds its view, and this is the main thread.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    view.window()
}

/// Keeps the window's proportions at `aspect` while it is resized.
fn hold_aspect(window: &Window, (width, height): (f32, f32)) {
    if let Some(native) = native(window) {
        let mut ratio = objc2_foundation::NSRect::default().size;
        (ratio.width, ratio.height) = (width.into(), height.into());
        // SAFETY: a property of `NSWindow`, on the main thread.
        unsafe {
            let _: () = objc2::msg_send![&*native, setContentAspectRatio: ratio];
        }
    }
}

impl PreviewWindow {
    fn new(
        owner: Entity<Workspace>,
        key: (ThreadId, Float),
        view: Entity<BrowserView>,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(native) = native(window) {
            // Above other apps' windows, and not hidden with Perihelion in the background.
            // SAFETY: two properties of `NSWindow`, on the main thread.
            unsafe {
                let _: () = objc2::msg_send![&*native, setLevel: FLOATING];
                let _: () = objc2::msg_send![&*native, setHidesOnDeactivate: false];
            }
        }
        view.update(cx, |view, cx| view.set_mirrored(true, cx));
        let closed = key.clone();
        let subscriptions = vec![
            cx.observe_in(&owner, window, move |this, owner, window, cx| {
                if owner.read(cx).agent_browsers.popped.contains_key(&key) {
                    this.retitle(window, cx);
                } else {
                    window.remove_window();
                }
            }),
            cx.observe_in(&view, window, |this, _, window, cx| {
                this.retitle(window, cx)
            }),
            // Its tab or its chat went.
            cx.observe_release_in(&view, window, |_, _, window, _| window.remove_window()),
            cx.observe_release_in(&owner, window, |_, _, window, _| window.remove_window()),
            cx.on_release(move |this, cx| {
                let _ = this
                    .view
                    .update(cx, |view, cx| view.set_mirrored(false, cx));
                let _ = this.owner.update(cx, |owner, cx| {
                    owner.agent_browsers.popped.remove(&closed);
                    cx.notify();
                });
            }),
        ];
        Self {
            owner: owner.downgrade(),
            view: view.downgrade(),
            title,
            frame: None,
            seen: 0,
            _capture: Self::capture(window, cx),
            _subscriptions: subscriptions,
        }
    }

    fn retitle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(owner), Some(view)) = (self.owner.upgrade(), self.view.upgrade()) else {
            return;
        };
        let title = window_title(
            view.read(cx).title(),
            owner.read(cx).settings.broadcast_mode,
        );
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
    }

    /// Takes pictures of the page for as long as the window is there.
    fn capture(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(STEP).await;
                let asked = this.update_in(cx, |this, window, cx| {
                    let width = f64::from(f32::from(window.viewport_size().width)).min(WIDEST);
                    this.view
                        .update(cx, |view, cx| view.mirror_frame(width, cx))
                        .ok()
                        .flatten()
                });
                let Ok(asked) = asked else { return };
                let Some(asked) = asked else { continue };
                let late = cx.background_executor().timer(STUCK);
                let picture = futures_lite::future::or(async { asked.recv().await.ok()? }, async {
                    late.await;
                    None
                })
                .await;
                let bitmap = picture.and_then(|picture| {
                    let image: &AnyObject = picture.0.as_ref();
                    Bitmap::of(image)
                });
                let Some(bitmap) = bitmap else { continue };
                let drawn = cx
                    .background_spawn(async move {
                        let (width, height, pixels) = bitmap.bgra()?;
                        let mut hasher = DefaultHasher::new();
                        (width, height, &pixels).hash(&mut hasher);
                        Some((width, height, pixels, hasher.finish()))
                    })
                    .await;
                let Some((width, height, pixels, hash)) = drawn else {
                    continue;
                };
                let shown = this.update_in(cx, |this, window, cx| {
                    if this.seen != hash {
                        this.seen = hash;
                        this.show((width, height), pixels, window, cx);
                    }
                });
                if shown.is_err() {
                    return;
                }
            }
        })
    }

    fn show(
        &mut self,
        (width, height): (u32, u32),
        pixels: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // GPUI reads these bytes as BGRA.
        let Some(buffer) = image::RgbaImage::from_raw(width, height, pixels) else {
            return;
        };
        let frame = Arc::new(RenderImage::new([image::Frame::new(buffer)]));
        let aspect = width as f32 / height.max(1) as f32;
        let reshaped = self.frame.as_ref().is_none_or(|before| {
            let size = before.size(0);
            (size.width.0 as f32 / size.height.0.max(1) as f32 - aspect).abs() > 0.002
        });
        if reshaped {
            let current = window.viewport_size();
            let fit = fitted((current.width.into(), current.height.into()), aspect);
            window.resize(size(px(fit.0), px(fit.1)));
            hold_aspect(window, fit);
        }
        if let Some(before) = self.frame.replace(frame) {
            let _ = window.drop_image(before);
        }
        cx.notify();
    }
}

impl Render for PreviewWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("preview-window")
            .role(gpui_kit::Role::Image)
            .aria_label("Live browser preview")
            .size_full()
            .bg(cx.theme().background)
            .children(self.frame.clone().map(|frame| {
                img(ImageSource::Render(frame))
                    .size_full()
                    .object_fit(ObjectFit::Contain)
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::TestAppContext;

    #[test]
    fn the_window_is_named_by_the_page_and_keeps_its_shape() {
        assert_eq!(window_title(Some("Docs"), false), "Preview · Docs");
        assert_eq!(window_title(None, false), "Browser preview");
        assert_eq!(window_title(Some("Docs"), true), "Perihelion");
        let (width, height) = fitted((480., 320.), 1.5);
        assert!((width - 480.).abs() < 0.1 && (height - 320.).abs() < 0.1);
        assert_eq!(fitted((240., 160.), 4.).1, MIN_SIZE.1);
    }

    #[gpui_kit::test]
    fn the_window_toggles_and_goes_with_its_tab_its_chat_and_the_main_window(
        cx: &mut TestAppContext,
    ) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let before = cx.windows().len();
        let toggle = |cx: &mut TestAppContext, chat: &ThreadId| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |this, cx| {
                    this.open_thread(chat, window, cx);
                    if this.browser_view(0).is_none() {
                        this.open_new_browser_tab(None, None, window, cx).unwrap();
                    }
                    this.toggle_preview_window(chat.clone(), Float::Pane(0), cx);
                    this.browser_view(0).unwrap().downgrade()
                })
            })
            .inspect(|_| cx.run_until_parked())
            .unwrap()
        };
        let mirrored = |cx: &mut TestAppContext, view: &WeakEntity<BrowserView>| {
            let view = view.upgrade().unwrap();
            cx.read(|app| view.read(app).busy(app))
        };

        let view = toggle(cx, &ids[0]);
        assert_eq!(cx.windows().len(), before + 1);
        assert!(mirrored(cx, &view), "its web view is not given up");
        toggle(cx, &ids[0]);
        assert_eq!(cx.windows().len(), before);
        assert!(!mirrored(cx, &view));

        // Closed by its own button, it is forgotten.
        toggle(cx, &ids[0]);
        let popped = owner.read_with(cx, |this, _| {
            this.agent_browsers.popped[&(ids[0].clone(), Float::Pane(0))].unwrap()
        });
        cx.update_window(popped, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |this, _| assert!(this.agent_browsers.popped.is_empty()));
        assert!(!mirrored(cx, &view));

        // Closed again before it could open: none is left behind.
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| {
                this.toggle_preview_window(ids[0].clone(), Float::Pane(0), cx);
                this.toggle_preview_window(ids[0].clone(), Float::Pane(0), cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), before);
        assert!(!mirrored(cx, &view));

        // Its tab closes.
        toggle(cx, &ids[0]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.close_surface(Surface::Browser(0), window, cx)
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), before);

        // Its chat goes.
        toggle(cx, &ids[1]);
        assert_eq!(cx.windows().len(), before + 1);
        owner.update(cx, |this, cx| {
            this.drop_right_panels(|chat| *chat == ids[1], cx);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), before);

        // The main window closes.
        toggle(cx, &ids[0]);
        drop(owner);
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 0);
    }
}
