//! A small window over System Settings while the user gives a permission: it
//! says what to do there and holds the app to drag into the list. It follows
//! the Settings window, and hides while another app is in front. It goes when
//! the permission is there, Settings is closed, the window that asked closes or
//! its close button is pressed. T3 Code's `MacPermissionHelper`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, button::ButtonVariants as _};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Context, Empty, ExternalDragPayload,
    FileDragPaths, FontWeight, Global, Image, ImageFormat, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _, Task, Window,
    WindowBounds, WindowKind, WindowOptions, div, img, point, px, size,
};
use perihelion_engine::snapshots::{HELPER_HEIGHT, HELPER_WIDTH, SettingsWindow, helper_bounds};

use super::{Permission, system};
use crate::motion::Button;

/// How often Settings is looked for, and every how many looks the permission.
const TICK: Duration = Duration::from_millis(250);
const TICKS_PER_CHECK: u64 = 4;
/// How long Settings may take to open.
const TICKS_TO_OPEN: u64 = 60 * TICKS_PER_CHECK;

/// Follows Settings for the one helper. Dropping it stops that.
struct Watch(#[allow(dead_code)] Task<()>);

impl Global for Watch {}

/// What the helper window shows.
pub(crate) struct Helper {
    bundle: PathBuf,
    icon: Option<Arc<Image>>,
    /// The window that asked.
    owner: AnyWindowHandle,
}

/// Shows the helper for `permission`, asked for in the window `owner`, in place
/// of any other. There is none when the permission is given, or when Perihelion
/// does not run from an app bundle.
pub(crate) fn show(permission: Permission, owner: &Window, cx: &mut App) {
    close(cx);
    let system = system(cx);
    if system.allowed(permission) {
        return;
    }
    let Some(bundle) = system.app_bundle() else {
        return;
    };
    let icon = i32::try_from(std::process::id())
        .ok()
        .and_then(|own| system.app_icon(own))
        .map(|png| Arc::new(Image::from_bytes(ImageFormat::Png, png)));
    let owner = owner.window_handle();
    let helper = Helper {
        bundle,
        icon,
        owner,
    };
    let title = match permission {
        Permission::ScreenRecording => "Set up Screen Recording",
        Permission::Accessibility => "Set up Accessibility",
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(HELPER_WIDTH as f32), px(HELPER_HEIGHT as f32)),
        ))),
        titlebar: None,
        focus: false,
        // Shown once Settings is found, without taking the keyboard.
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    let watch = cx.spawn(async move |cx: &mut AsyncApp| {
        let opened = cx.update(|cx| {
            cx.open_window(options, move |window, cx| {
                window.set_window_title(title);
                cx.new(|_| helper)
            })
        });
        let Ok(opened) = opened.await else {
            return;
        };
        let Ok(Some(panel)) = opened.update(cx, |_, window, _| system.panel(window)) else {
            return cx.update(close);
        };
        let (mut found, mut placed) = (false, None);
        for tick in 0_u64.. {
            let look = system.clone();
            let (granted, settings) = cx
                .background_spawn(async move {
                    let granted = tick.is_multiple_of(TICKS_PER_CHECK) && look.allowed(permission);
                    (granted, look.settings_window())
                })
                .await;
            // The window that asked, and ours, are still there.
            let there = owner.update(cx, |_, _, _| ()).is_ok();
            if !there || opened.update(cx, |_, _, _| ()).is_err() {
                return cx.update(close);
            }
            found |= matches!(settings, SettingsWindow::Open { .. });
            if !found && tick >= TICKS_TO_OPEN {
                return cx.update(close);
            }
            if granted || (found && settings == SettingsWindow::Closed) {
                return cx.update(|cx| finish(owner, cx));
            }
            let place = match settings {
                SettingsWindow::Open {
                    bounds,
                    front: true,
                } => Some(helper_bounds(bounds, f64::from(crate::zoom::factor()))),
                _ => None,
            };
            if place != placed {
                // Outside any update: AppKit calls back into GPUI.
                panel.place(place);
                placed = place;
            }
            cx.background_executor().timer(TICK).await;
        }
    });
    cx.set_global(Watch(watch));
}

/// Takes the helper away, if there is one.
pub(crate) fn close(cx: &mut App) {
    if cx.has_global::<Watch>() {
        cx.remove_global::<Watch>();
    }
    for window in cx.windows() {
        if let Some(helper) = window.downcast::<Helper>() {
            let _ = helper.update(cx, |_, window, _| window.remove_window());
        }
    }
}

/// Takes it away and brings the window that asked back.
fn finish(owner: AnyWindowHandle, cx: &mut App) {
    close(cx);
    cx.activate(true);
    let _ = owner.update(cx, |_, window, _| window.activate_window());
}

/// What is dragged out: the bundle as a file, which the list takes.
fn as_file(bundle: &Path) -> ExternalDragPayload {
    ExternalDragPayload::Files(FileDragPaths::new([(bundle.to_owned(), true)]))
}

impl Render for Helper {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bundle, revealed, owner) = (self.bundle.clone(), self.bundle.clone(), self.owner);
        div()
            .group("permission-helper")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(20.))
            .px(px(20.))
            .bg(theme.background)
            .border_1()
            .border_color(theme.border)
            .font_family(theme.font_family.clone())
            .text_color(theme.foreground)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .whitespace_nowrap()
                    .child("↑ Drag Perihelion into the list above"),
            )
            .child(
                div()
                    .id("permission-helper-app")
                    .role(Role::Button)
                    .aria_label(
                        "Drag Perihelion to System Settings, or click to reveal it in Finder",
                    )
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .h(px(52.))
                    .px(px(12.))
                    .rounded(px(10.))
                    .bg(theme.secondary)
                    .cursor_grab()
                    .font_weight(FontWeight::SEMIBOLD)
                    .children(self.icon.clone().map(|icon| img(icon).size(px(32.))))
                    .child("Perihelion")
                    .on_drag(bundle, |_, _, _, cx| cx.new(|_| Empty))
                    .external_drag_payload(|bundle: &PathBuf, _, _| Some(as_file(bundle)))
                    .on_click(move |_, _, cx| system(cx).reveal(&revealed))
                    .test_support(),
            )
            .child(
                div()
                    .absolute()
                    .right(px(8.))
                    .top(px(6.))
                    // As T3: seen when the pointer is over the helper.
                    .opacity(0.)
                    .group_hover("permission-helper", |close| close.opacity(1.))
                    .child(
                        Button::new("permission-helper-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label("Close permission helper")
                            .on_click(move |_, _, cx| cx.defer(move |cx| finish(owner, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::fake::Fake;
    use crate::snapshot::{self, no_windows};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{TestAppContext, WindowHandle};
    use perihelion_engine::snapshots::Bounds as Place;

    const SETTINGS: Place = Place {
        x: 100.,
        y: 50.,
        width: 900.,
        height: 700.,
    };
    const FOOT: Place = Place {
        x: 378.,
        y: 594.,
        width: 560.,
        height: 140.,
    };
    const BUNDLE: &str = "/Applications/Perihelion.app";

    struct Asked {
        fake: Arc<Fake>,
        owner: AnyWindowHandle,
    }

    /// A window that can ask, over a computer that is not this one.
    fn setup(cx: &mut TestAppContext) -> Asked {
        let fake = Fake::new(Vec::new(), (1, 1));
        {
            let mut state = fake.lock();
            state.screen_recording = false;
            state.bundle = Some(BUNDLE.into());
        }
        cx.update(|app| {
            gpui_kit::init(app);
            snapshot::install(fake.clone(), app);
        });
        let owner = cx.add_window(|_, _| Empty).into();
        Asked { fake, owner }
    }

    fn ask(asked: &Asked, permission: Permission, cx: &mut TestAppContext) {
        cx.update_window(asked.owner, |_, window, app| show(permission, window, app))
            .unwrap();
        cx.run_until_parked();
    }

    fn helpers(cx: &mut TestAppContext) -> Vec<WindowHandle<Helper>> {
        cx.windows()
            .into_iter()
            .filter_map(|window| window.downcast::<Helper>())
            .collect()
    }

    fn tick(cx: &mut TestAppContext, ticks: u64) {
        for _ in 0..ticks {
            cx.executor().advance_clock(TICK);
            cx.run_until_parked();
        }
    }

    fn settings(asked: &Asked, at: SettingsWindow, cx: &mut TestAppContext) {
        asked.fake.lock().settings = at;
        tick(cx, 1);
    }

    fn open(front: bool) -> SettingsWindow {
        SettingsWindow::Open {
            bounds: SETTINGS,
            front,
        }
    }

    #[gpui_kit::test]
    fn there_is_none_without_a_bundle_or_when_allowed(cx: &mut TestAppContext) {
        let asked = setup(cx);
        asked.fake.lock().bundle = None;
        ask(&asked, Permission::ScreenRecording, cx);
        assert!(helpers(cx).is_empty());

        asked.fake.lock().bundle = Some(BUNDLE.into());
        ask(&asked, Permission::Accessibility, cx);
        assert!(helpers(cx).is_empty(), "it is allowed already");
        assert!(asked.fake.lock().asked.is_empty(), "it only looks");
    }

    #[gpui_kit::test]
    fn it_follows_settings_and_goes_when_settings_is_closed(cx: &mut TestAppContext) {
        let asked = setup(cx);
        ask(&asked, Permission::ScreenRecording, cx);
        tick(cx, 4);
        assert_eq!(helpers(cx).len(), 1, "waiting for Settings to open");
        assert!(asked.fake.lock().placed.is_empty(), "hidden till then");

        settings(&asked, open(true), cx);
        settings(&asked, open(true), cx);
        assert_eq!(asked.fake.lock().placed, [Some(FOOT)], "placed once");
        // Another app in front, and then the system not saying: hidden.
        settings(&asked, open(false), cx);
        assert_eq!(asked.fake.lock().placed.last(), Some(&None));
        settings(&asked, open(true), cx);
        settings(&asked, SettingsWindow::Unknown, cx);
        assert_eq!(asked.fake.lock().placed.last(), Some(&None));
        assert_eq!(helpers(cx).len(), 1);

        assert_eq!(cx.update(|app| app.active_window()), None);
        settings(&asked, SettingsWindow::Closed, cx);
        assert!(helpers(cx).is_empty());
        assert_eq!(cx.update(|app| app.active_window()), Some(asked.owner));
    }

    #[gpui_kit::test]
    fn it_does_not_wait_for_settings_for_ever(cx: &mut TestAppContext) {
        let asked = setup(cx);
        ask(&asked, Permission::ScreenRecording, cx);
        tick(cx, TICKS_TO_OPEN - 1);
        assert_eq!(helpers(cx).len(), 1);
        tick(cx, 2);
        assert!(helpers(cx).is_empty());
    }

    #[gpui_kit::test]
    fn it_goes_when_the_permission_is_there(cx: &mut TestAppContext) {
        let asked = setup(cx);
        ask(&asked, Permission::ScreenRecording, cx);
        settings(&asked, open(true), cx);
        asked.fake.lock().screen_recording = true;
        tick(cx, TICKS_PER_CHECK);
        assert!(helpers(cx).is_empty());
        let looked = asked.fake.lock().placed.len();
        settings(&asked, open(false), cx);
        assert_eq!(asked.fake.lock().placed.len(), looked, "no longer looking");
    }

    #[gpui_kit::test]
    fn there_is_one_and_it_goes_with_the_window_that_asked(cx: &mut TestAppContext) {
        let asked = setup(cx);
        asked.fake.lock().accessibility = false;
        ask(&asked, Permission::ScreenRecording, cx);
        ask(&asked, Permission::Accessibility, cx);
        assert_eq!(helpers(cx).len(), 1);
        // The window that asked is not there: the helper is no window of the app.
        assert!(!cx.update(|app| no_windows(app)));
        cx.update_window(asked.owner, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(helpers(cx).len(), 1);
        assert!(cx.update(|app| no_windows(app)));
        tick(cx, 1);
        assert!(helpers(cx).is_empty());
    }

    #[gpui_kit::test]
    fn the_app_is_revealed_and_the_close_button_takes_it_away(cx: &mut TestAppContext) {
        let asked = setup(cx);
        ask(&asked, Permission::ScreenRecording, cx);
        let helper: AnyWindowHandle = helpers(cx)[0].into();
        let click = |id: &'static str, cx: &mut TestAppContext| {
            cx.update_window(helper, |_, window, app| {
                window.render_frame(app);
                window.click(id, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        click("permission-helper-app", cx);
        assert_eq!(asked.fake.lock().revealed, [PathBuf::from(BUNDLE)]);
        let ExternalDragPayload::Files(files) = as_file(Path::new(BUNDLE));
        assert_eq!(files.entries(), [(PathBuf::from(BUNDLE), true)]);

        click("permission-helper-close", cx);
        assert!(helpers(cx).is_empty());
        assert_eq!(cx.update(|app| app.active_window()), Some(asked.owner));
    }
}
