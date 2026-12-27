//! The sidebar's update button: there while an agent CLI or Perihelion is behind,
//! as T3 Code's. Hovering says what; a click updates the agents.

use std::path::PathBuf;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
    button::{ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    hover_card::HoverCard,
    spinner::Spinner,
    text::{MarkdownExtensions, TextView},
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, Context, ImageSource, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_acp::app_release::AppRelease;
use perihelion_engine::{AppSettings, ProviderAccount};

use crate::motion::Button;
use crate::theme;
use crate::updates::{self, Run, Updates, provider_name};

use super::Workspace;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Click {
    /// Updates run or wait, or only Settings can help.
    Show,
    UpdateAll,
    Download,
}

struct Pill {
    label: SharedString,
    /// One line for each thing that is behind.
    lines: Vec<String>,
    click: Click,
    failed: bool,
    busy: bool,
    /// The newer Perihelion, when it is behind.
    release: Option<AppRelease>,
}

/// What the button says for the current state; `None` hides it.
fn pill(updates: &Updates, settings: &AppSettings, accounts: &[ProviderAccount]) -> Option<Pill> {
    let agents = if settings.check_provider_releases {
        updates.pending(settings, accounts)
    } else {
        Vec::new()
    };
    let app = updates
        .app
        .release
        .as_ref()
        .filter(|_| settings.check_app_updates);
    if agents.is_empty() && app.is_none() {
        return succeeded_pill(updates);
    }
    let mut lines: Vec<String> = agents
        .iter()
        .map(|(vendor, agent)| {
            let name = provider_name(*vendor);
            match &agent.run {
                Run::Running(line) if !line.is_empty() => format!("Updating {name}: {line}"),
                Run::Running(_) => format!("Updating {name}"),
                Run::Queued => format!("{name}: waiting"),
                Run::Failed(failure) => format!("{name}: {}", failure.message),
                Run::Idle | Run::Updated => {
                    let check = agent.check.as_ref().map(|(_, c)| c);
                    let versions = check
                        .and_then(|c| Some((c.installed.as_ref()?, c.release.as_ref()?)))
                        .map(|(from, to)| format!("{name} {from} → {to}"))
                        .unwrap_or_else(|| name.to_owned());
                    if agent.updatable() {
                        versions
                    } else {
                        format!("{versions}: update it yourself")
                    }
                }
            }
        })
        .collect();
    if let Some(release) = app {
        lines.push(format!("Perihelion {}: download", release.version));
    }
    let busy = agents.iter().any(|(_, a)| a.busy());
    let click = if busy {
        Click::Show
    } else if agents.iter().any(|(_, a)| a.updatable()) {
        Click::UpdateAll
    } else if app.is_some() {
        Click::Download
    } else {
        Click::Show
    };
    let failed = |a: &updates::Agent| matches!(a.run, Run::Failed(_));
    let unchanged: Vec<_> = agents
        .iter()
        .filter(|(_, a)| matches!(&a.run, Run::Failed(f) if f.message == updates::STILL_OUTDATED))
        .map(|(vendor, _)| *vendor)
        .collect();
    // An update that ran and changed nothing is told apart from one that failed.
    let only_unchanged = !busy
        && !unchanged.is_empty()
        && agents.iter().filter(|(_, a)| failed(a)).count() == unchanged.len();
    let (label, click) = match &unchanged[..] {
        _ if busy => ("Updating…".into(), click),
        [one] if only_unchanged => (
            format!("{} still needs an update", provider_name(*one)).into(),
            Click::Show,
        ),
        [_, _, ..] if only_unchanged => (
            format!("{} providers still need updates", unchanged.len()).into(),
            Click::Show,
        ),
        _ => ("Update".into(), click),
    };
    Some(Pill {
        label,
        lines,
        click,
        failed: agents.iter().any(|(_, a)| failed(a)),
        busy,
        release: app.cloned(),
    })
}

/// "Codex updated: v2.0.0", for the short while after it was.
fn succeeded_pill(updates: &Updates) -> Option<Pill> {
    let label: SharedString = match &updates.succeeded[..] {
        [] => return None,
        [(vendor, Some(version))] => {
            format!("{} updated: v{version}", provider_name(*vendor)).into()
        }
        [(vendor, None)] => format!("{} updated", provider_name(*vendor)).into(),
        many => format!("{} providers updated", many.len()).into(),
    };
    Some(Pill {
        label,
        lines: vec!["New chats use the new version.".into()],
        click: Click::Show,
        failed: false,
        busy: false,
        release: None,
    })
}

/// What "Update" is about to do, and what it leaves alone and why.
fn update_question(
    updates: &Updates,
    settings: &AppSettings,
    accounts: &[ProviderAccount],
) -> (String, Vec<String>, Vec<String>) {
    let (mut updating, mut skipped) = (Vec::new(), Vec::new());
    for vendor in updates::VENDORS {
        let Some(agent) = updates.agent(vendor).filter(|agent| agent.behind()) else {
            continue;
        };
        let name = provider_name(vendor);
        if updates::overridden(settings, vendor) {
            skipped.push(format!("{name}: uses a program you chose"));
        } else if updates::unused(settings, vendor, accounts) {
            skipped.push(format!("{name}: turned off"));
        } else if agent.updatable() {
            updating.push(name.to_owned());
        } else {
            skipped.push(format!("{name}: update it yourself"));
        }
    }
    if let Some(release) = &updates.app.release
        && settings.check_app_updates
    {
        skipped.push(format!(
            "Perihelion {}: download it from GitHub",
            release.version
        ));
    }
    let count = match updating.len() {
        1 => "1 provider update".to_owned(),
        count => format!("{count} provider updates"),
    };
    (count, updating, skipped)
}

/// What is behind, and what the newer Perihelion says it changes.
fn release_card(lines: &[String], release: &AppRelease, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let page = release.url.clone();
    v_flex()
        .id("sidebar-update-card")
        .test_support()
        .w(px(320.))
        .gap_2()
        .child(
            v_flex().text_xs().text_color(muted).children(
                lines
                    .iter()
                    .map(|line| div().child(line.clone()).into_any_element()),
            ),
        )
        .child(div().text_sm().font_semibold().child("What's changed"))
        .child(
            div()
                .id("sidebar-update-text")
                .max_h(px(360.))
                .overflow_y_scroll()
                .text_xs()
                .child(
                    TextView::markdown("sidebar-update-markdown", release.notes.clone())
                        // What a release says is not ours: its HTML is text, and loads nothing.
                        .markdown_extensions(MarkdownExtensions::default().raw_html(false))
                        // Nor its pictures: no address of theirs is asked for, however the
                        // Markdown around one is read. An empty path holds no picture.
                        .image_source(|_| ImageSource::from(PathBuf::new()))
                        .on_link_click(|url, _, _, cx| {
                            if let Err(reason) = crate::links::open_url(url, cx) {
                                log::warn!("release notes link: {reason}");
                            }
                        }),
                ),
        )
        .child(
            Button::new("sidebar-update-release")
                .ghost()
                .xsmall()
                .icon(IconName::ExternalLink)
                .label("View release on GitHub")
                .on_click(move |_, _, cx| cx.open_url(&page)),
        )
        .into_any_element()
}

impl Workspace {
    /// Redraws the sidebar as checks and updates move on.
    pub(super) fn watch_updates(&self, cx: &mut Context<Self>) {
        let updates = updates::shared(&self.engine, cx);
        cx.observe(&updates, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&updates, |this, _, _: &updates::RegistryUpdated, cx| {
            this.reload_agents();
            cx.notify();
        })
        .detach();
        let window = cx.weak_entity();
        updates.update(cx, |updates, _| {
            updates.add_work(move |cx| {
                window
                    .upgrade()
                    .is_some_and(|window| window.read(cx).agents_at_work())
            });
        });
    }

    /// Asks before every agent that is behind is updated, as T3 Code does.
    fn ask_update_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let updates = updates::shared(&self.engine, cx);
        let accounts: Vec<_> = self
            .agents
            .iter()
            .filter_map(|agent| agent.account.clone())
            .collect();
        let (count, updating, skipped) =
            update_question(updates.read(cx), &self.settings, &accounts);
        let mut said = format!("{count}: {}.", updating.join(", "));
        if !skipped.is_empty() {
            said = format!(
                "{said}\n\n{} skipped\n{}",
                skipped.len(),
                skipped.join("\n")
            );
        }
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let updates = updates.clone();
            alert
                .title("Update all agents?")
                .description(said.clone())
                .ok_text("Update")
                .confirm()
                .on_ok(move |_, _, cx| {
                    updates.update(cx, |updates, cx| updates.update_all(cx));
                    true
                })
        });
    }

    pub(super) fn update_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let updates = updates::shared(&self.engine, cx);
        let accounts: Vec<_> = self
            .agents
            .iter()
            .filter_map(|agent| agent.account.clone())
            .collect();
        let pill = pill(updates.read(cx), &self.settings, &accounts)?;
        let summary = pill.lines.join("\n");
        let (click, release) = (pill.click, pill.release);
        let page = release.as_ref().map(|release| release.url.clone());
        // With release notes the card on hover takes the tooltip's place.
        let notes = release.filter(|release| !release.notes.is_empty());
        let button = Button::new("sidebar-update")
            .small()
            .label(pill.label.clone())
            .accessibility_label(format!("{} {}", pill.label, pill.lines.join(", ")))
            .when(notes.is_none(), |button| button.tooltip(summary));
        let button = if pill.failed {
            super::project_filter::filled(button.icon(IconName::TriangleAlert), cx)
        } else {
            let palette = theme::palette(cx);
            match (palette.update_surface, palette.update_foreground) {
                (None, None) => button.primary(),
                (surface, text) => {
                    let theme = cx.theme();
                    let surface = surface.unwrap_or(theme.primary);
                    let face = ButtonCustomVariant::new(cx)
                        .color(surface)
                        .foreground(text.unwrap_or(theme.primary_foreground))
                        .hover(surface.opacity(0.9))
                        .active(surface.opacity(0.9));
                    button.custom(face)
                }
            }
        };
        let button = button.on_click(cx.listener(move |this, _, window, cx| match click {
            Click::UpdateAll => this.ask_update_all(window, cx),
            Click::Download => {
                if let Some(page) = &page {
                    cx.open_url(page);
                }
            }
            Click::Show => this.open_provider_setup(window, cx),
        }));
        let button = match notes {
            Some(release) => {
                let lines = pill.lines;
                HoverCard::new("sidebar-update-notes")
                    .anchor(Anchor::BottomLeft)
                    .trigger(button)
                    .content(move |_, _, cx| release_card(&lines, &release, cx))
                    .into_any_element()
            }
            None => button.into_any_element(),
        };
        Some(
            h_flex()
                .ml_auto()
                .gap_1()
                .items_center()
                .children(pill.busy.then(|| Spinner::new().xsmall()))
                .child(button)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updates::tests::fake;
    use gpui_kit::TestAppContext;
    use perihelion_acp::provider_release::Vendor;
    use perihelion_engine::PowerProfile;
    use std::sync::{Arc, Mutex, atomic::AtomicBool};

    #[gpui_kit::test]
    fn the_button_follows_what_is_behind(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = perihelion_engine::Engine::open(data.path()).expect("engine");
        let updates = cx.update(|cx| updates::shared(&engine, cx));
        let works = Arc::new(AtomicBool::new(false));
        let tools = fake(works.clone(), Arc::new(Mutex::new(Vec::new())));
        updates.update(cx, |this, cx| {
            assert!(pill(this, &AppSettings::default(), &[]).is_none());
            this.tools = tools;
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        updates.update(cx, |this, cx| {
            let shown = pill(this, &AppSettings::default(), &[]).expect("behind");
            assert_eq!(shown.click, Click::UpdateAll);
            assert_eq!(shown.lines, ["Codex 1.0.0 → 2.0.0"]);
            let (count, updating, skipped) = update_question(this, &AppSettings::default(), &[]);
            assert_eq!(
                (count.as_str(), updating),
                ("1 provider update", vec!["Codex".into()])
            );
            assert!(skipped.is_empty());
            this.update_all(cx);
            assert_eq!(
                pill(this, &AppSettings::default(), &[])
                    .expect("running")
                    .click,
                Click::Show
            );
        });
        cx.run_until_parked();
        updates.update(cx, |this, cx| {
            assert!(
                pill(this, &AppSettings::default(), &[])
                    .expect("failed")
                    .failed
            );
            works.store(true, std::sync::atomic::Ordering::SeqCst);
            this.update_all(cx);
        });
        cx.run_until_parked();
        updates.update(cx, |this, _| {
            let shown = pill(this, &AppSettings::default(), &[]).expect("done");
            assert_eq!(shown.label, "Codex updated: v2.0.0");
        });
        // It goes away by itself.
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(4));
        cx.run_until_parked();
        updates.read_with(cx, |this, _| {
            assert!(pill(this, &AppSettings::default(), &[]).is_none())
        });
        // No agent line once the provider checks are off.
        works.store(false, std::sync::atomic::Ordering::SeqCst);
        updates.update(cx, |this, cx| {
            this.tools = fake(works.clone(), Arc::new(Mutex::new(Vec::new())));
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        updates.read_with(cx, |this, _| {
            let mut settings = AppSettings::default();
            assert!(pill(this, &settings, &[]).is_some());
            settings.check_provider_releases = false;
            assert!(pill(this, &settings, &[]).is_none());
        });
    }

    #[gpui_kit::test]
    fn a_newer_perihelion_shows_what_it_changes(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, base::Root, size};

        struct Card(AppRelease);
        impl gpui_kit::Render for Card {
            fn render(
                &mut self,
                _: &mut gpui_kit::Window,
                cx: &mut Context<Self>,
            ) -> impl gpui_kit::IntoElement {
                release_card(&["Perihelion 9.0.0: download".into()], &self.0, cx)
            }
        }

        cx.update(gpui_kit::init);
        let release = AppRelease {
            version: "9.0.0".parse().expect("version"),
            url: "https://github.com/o/r/releases/tag/v9.0.0".into(),
            notes: "- Faster".into(),
        };
        let frame = cx.open_window(size(px(500.), px(500.)), |window, cx| {
            let card = cx.new(|_| Card(release.clone()));
            Root::new(card, window, cx)
        });
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            window.click("sidebar-update-release", app);
        })
        .expect("window");
        assert_eq!(cx.opened_url().as_deref(), Some(release.url.as_str()));
    }

    #[gpui_kit::test]
    fn release_notes_fetch_no_picture(cx: &mut TestAppContext) {
        use gpui_kit::http_client::{FakeHttpClient, Response};
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, base::Root, size};

        struct Card(AppRelease);
        impl gpui_kit::Render for Card {
            fn render(
                &mut self,
                _: &mut gpui_kit::Window,
                cx: &mut Context<Self>,
            ) -> impl gpui_kit::IntoElement {
                release_card(&[], &self.0, cx)
            }
        }

        cx.update(gpui_kit::init);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        cx.update(|app| {
            app.set_http_client(FakeHttpClient::create(move |request| {
                seen.lock().unwrap().push(request.uri().to_string());
                async { Ok(Response::builder().status(404).body(Default::default())?) }
            }));
        });
        // Written out, and hidden from whoever looks for pictures: inline math in which
        // the view reads the picture that code held.
        let release = AppRelease {
            version: "9.0.0".parse().expect("version"),
            url: "https://github.com/o/r/releases/tag/v9.0.0".into(),
            notes: "![a](https://t.example/a.png)\n\n$ `![b](https://t.example/b.png)$ `".into(),
        };
        let frame = cx.open_window(size(px(500.), px(500.)), |window, cx| {
            let card = cx.new(|_| Card(release.clone()));
            Root::new(card, window, cx)
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update_window(frame.into(), |_, window, app| window.render_frame(app))
                .expect("window");
        }
        cx.run_until_parked();
        assert_eq!(*asked.lock().unwrap(), Vec::<String>::new());
    }

    #[gpui_kit::test]
    fn work_the_window_runs_holds_automatic_updates_back(cx: &mut TestAppContext) {
        use crate::workspace::{checks::CheckView, shortcuts::tests::window_with_chats};
        let (owner, _window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let engine = owner.read_with(cx, |this, _| this.engine.clone());
        engine
            .update_settings(|s| {
                s.auto_update_providers = true;
                s.set_power_profile(PowerProfile::Performance);
            })
            .expect("save");
        let ran = Arc::new(Mutex::new(Vec::new()));
        let updates = cx.update(|cx| crate::updates::shared(&engine, cx));
        let tools = fake(Arc::new(AtomicBool::new(true)), ran.clone());
        updates.update(cx, |this, cx| {
            this.tools = tools;
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        updates.update(cx, |this, cx| this.update_by_itself(0, cx));
        let day = 86_400_000;
        owner.update(cx, |this, _| {
            this.checks.insert(ids[0].clone(), CheckView::Running);
        });
        updates.update(cx, |this, cx| this.update_by_itself(day, cx));
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty(), "a check runs");
        owner.update(cx, |this, _| {
            this.checks.clear();
            this.side_chats.insert(
                ids[0].clone(),
                crate::workspace::side_chat::SideChat::asking(),
            );
        });
        updates.update(cx, |this, cx| this.update_by_itself(day, cx));
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty(), "a side chat answers");
        owner.update(cx, |this, _| this.side_chats.clear());
        updates.update(cx, |this, cx| this.update_by_itself(day, cx));
        cx.run_until_parked();
        assert_eq!(ran.lock().expect("ran").len(), 1);
    }

    #[gpui_kit::test]
    fn an_update_that_changed_nothing_says_so(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = perihelion_engine::Engine::open(data.path()).expect("engine");
        let updates = cx.update(|cx| updates::shared(&engine, cx));
        let mut tools = fake(Arc::new(AtomicBool::new(true)), Arc::default());
        // It reports success and leaves the version where it was.
        tools.install = Arc::new(|_, _, _, _| Ok(()));
        updates.update(cx, |this, cx| {
            this.tools = tools;
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        updates.update(cx, |this, cx| this.update_all(cx));
        cx.run_until_parked();
        updates.read_with(cx, |this, _| {
            let shown = pill(this, &AppSettings::default(), &[]).expect("behind");
            assert_eq!(shown.label, "Codex still needs an update");
            assert_eq!(shown.click, Click::Show);
        });
    }
}
