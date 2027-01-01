//! Shows a theme saved in the `themes` folder by itself, and follows its file.

use std::time::Duration;

use gpui_kit::component::{ActiveTheme as _, ThemeMode};
use gpui_kit::{AppContext as _, Context, ImgResourceLoader, Resource, Task, Window};

use super::Workspace;
use crate::theme;

const LOOK_EVERY: Duration = Duration::from_secs(2);

impl Workspace {
    /// Looks until the window is gone.
    pub(super) fn watch_theme_folder(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let engine = self.engine.clone();
        let mut seen = engine.themes_revision();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK_EVERY).await;
                if this.update_in(cx, |_, _, _| ()).is_err() {
                    break;
                }
                let engine = engine.clone();
                let now = cx
                    .background_spawn(async move { engine.themes_revision() })
                    .await;
                if now == seen {
                    continue;
                }
                seen = now;
                let told = this.update_in(cx, |this, window, cx| this.themes_changed(window, cx));
                if told.is_err() {
                    break;
                }
            }
        })
    }

    /// Shows the themes as they are now.
    pub(super) fn themes_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let custom = self.engine.custom_themes().unwrap_or_default();
        // An image written over keeps its path, so the decoded one is dropped.
        for image in custom.iter().filter_map(|theme| theme.image.as_ref()) {
            cx.remove_asset::<ImgResourceLoader>(&Resource::Path(image.clone().into()));
        }
        let editing = (self.settings_view.as_ref()).is_some_and(|(view, _)| {
            view.update(cx, |view, cx| {
                view.reload_themes(cx);
                view.theme_editor_open()
            })
        });
        // The editor shows its draft until it is closed.
        if !editing {
            let mode = if cx.theme().is_dark() {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            theme::apply_settings(&self.settings, &custom, mode, Some(window), cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, TestAppContext};

    use super::super::shortcuts::tests::memory_window;
    use crate::theme;

    #[gpui_kit::test]
    fn the_folder_is_not_looked_at_once_the_window_is_gone(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = memory_window(cx, &["One"]);
        let look = cx
            .update_window(window, |_, window, app| {
                owner.update(app, |owner, cx| owner.watch_theme_folder(window, cx))
            })
            .unwrap();
        let tick = |cx: &mut TestAppContext| {
            cx.executor().advance_clock(super::LOOK_EVERY);
            cx.run_until_parked();
        };
        tick(cx);
        assert!(!look.is_ready());
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        tick(cx);
        assert!(look.is_ready());
    }

    #[gpui_kit::test]
    fn a_published_theme_brings_its_background_when_it_is_on_screen(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = memory_window(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                let dir = owner.engine.themes_dir();
                std::fs::create_dir_all(&dir).unwrap();
                let file = r##"{"name":"Dusk","appearance":"dark","colors":{"canvas":"#101010"}}"##;
                std::fs::write(dir.join("dusk.json"), file).unwrap();
                std::fs::write(dir.join("dusk.png"), b"\x89PNG\r\n\x1a\n").unwrap();
                assert_eq!(theme::theme_image(true), None);
                owner.settings.theme_dark = Some("custom:dusk".into());
                owner.settings.dark_mode = true;
                owner.themes_changed(window, cx);
                let custom = owner.engine.custom_themes().unwrap();
                theme::apply_settings(
                    &owner.settings,
                    &custom,
                    gpui_kit::component::ThemeMode::Dark,
                    Some(window),
                    cx,
                );
                assert_eq!(theme::theme_image(true), Some(dir.join("dusk.png")));
                assert_eq!(theme::theme_image(false), None);
            });
        })
        .unwrap();
    }
}
