//! A cleanup started by hand shows what it would delete, and how big that is,
//! before anything goes.

use super::*;
use crate::settings_view::format_bytes;
use perihelion_core::now_ms;
use perihelion_engine::{CleanupPlan, CleanupScope, CleanupShown};

/// Worktrees named one by one in the question; the rest are counted.
const NAMED: usize = 12;

struct Preview {
    worktrees: Vec<String>,
    /// What may go once the user agrees.
    shown: CleanupShown,
    /// How many of them go whole; the rest only lose what can be rebuilt.
    removes: usize,
    bytes: u64,
    /// Old captures and logs, and what they take.
    files: (Vec<PathBuf>, u64),
}

fn line(name: &str, title: Option<&str>, rule: &str, bytes: u64) -> String {
    let title = title.map(|title| format!("{title} · ")).unwrap_or_default();
    format!("{name} ({}) — {title}{rule}", format_bytes(bytes))
}

impl Preview {
    fn text(&self) -> String {
        let mut lines: Vec<String> = self.worktrees.iter().take(NAMED).cloned().collect();
        if let Some(more) = self.worktrees.len().checked_sub(NAMED).filter(|n| *n > 0) {
            lines.push(format!("…and {more} more."));
        }
        let (count, bytes) = (self.files.0.len(), self.files.1);
        if count > 0 {
            lines.push(format!(
                "{count} old capture and log file(s) ({}).",
                format_bytes(bytes)
            ));
        }
        if self.removes > 0 {
            lines.push("Branches and chats are kept.".to_owned());
        }
        lines.join("\n")
    }
}

impl Workspace {
    /// Plans the cleanup off the UI thread and asks before it runs. With
    /// nothing to delete it runs at once, to report what it kept and why.
    pub(super) fn preview_cleanup(
        &mut self,
        scope: CleanupScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        let in_use = self.folders_in_use(cx);
        cx.spawn_in(window, async move |this, cx| {
            let preview = cx
                .background_spawn(async move {
                    let now = now_ms();
                    let CleanupPlan { candidates, .. } =
                        engine.plan_cleanup(scope, &in_use, now, &perihelion_git::current_pr)?;
                    let mut preview = Preview {
                        worktrees: Vec::new(),
                        shown: CleanupShown::default(),
                        removes: 0,
                        bytes: 0,
                        files: match scope {
                            CleanupScope::Rules => engine.old_file_preview(&in_use, now)?,
                            CleanupScope::Unused => (Vec::new(), 0),
                        },
                    };
                    for candidate in candidates {
                        let bytes = candidate.bytes();
                        let name = candidate.dirs[0]
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let rule = if candidate.frees().is_empty() {
                            preview.removes += 1;
                            candidate.rule.to_owned()
                        } else {
                            // Named one by one: these are deleted.
                            let folders: Vec<String> = (candidate.frees().iter())
                                .map(|folder| {
                                    let shown = candidate.dirs[0]
                                        .canonicalize()
                                        .ok()
                                        .and_then(|dir| folder.strip_prefix(dir).ok())
                                        .unwrap_or(folder);
                                    shown.display().to_string()
                                })
                                .collect();
                            format!("Keeps the worktree, deletes {}", folders.join(", "))
                        };
                        preview.worktrees.push(line(
                            &name,
                            candidate.thread_title.as_deref(),
                            &rule,
                            bytes,
                        ));
                        preview.bytes += bytes;
                        candidate.show_in(&mut preview.shown);
                    }
                    preview.shown.files.extend(preview.files.0.iter().cloned());
                    Ok::<_, perihelion_engine::Error>(preview)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match preview {
                Ok(preview) if preview.worktrees.is_empty() && preview.files.0.is_empty() => {
                    this.run_cleanup(scope, Some(preview.shown), cx);
                }
                Ok(preview) => this.confirm_cleanup(scope, preview, window, cx),
                Err(error) => this.show_cleanup(Err(error.to_string()), cx),
            });
        })
        .detach();
    }

    fn confirm_cleanup(
        &mut self,
        scope: CleanupScope,
        preview: Preview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bytes = format_bytes(preview.bytes + preview.files.1);
        let title = if preview.removes == 0 && !preview.worktrees.is_empty() {
            format!("Delete installed packages and caches, {bytes}?")
        } else {
            format!("Delete {} worktree(s), {bytes}?", preview.removes)
        };
        let text = preview.text();
        // Worktrees and files alike: nothing but what was shown goes.
        let shown = preview.shown;
        let owner = cx.weak_entity();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (ok, cancel, shown) = (owner.clone(), owner.clone(), shown.clone());
            alert
                .title(title.clone())
                .description(text.clone())
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .confirm()
                .on_ok(move |_, _, cx| {
                    let _ = ok.update(cx, |this, cx| {
                        this.run_cleanup(scope, Some(shown.clone()), cx)
                    });
                    true
                })
                .on_cancel(move |_, _, cx| {
                    let _ = cancel.update(cx, |this, cx| {
                        if let Some((view, _)) = &this.settings_view {
                            view.update(cx, |view, cx| view.cleanup_cancelled(cx));
                        }
                    });
                    true
                })
        });
    }

    pub(super) fn show_cleanup(
        &mut self,
        result: Result<perihelion_engine::CleanupReport, String>,
        cx: &mut Context<Self>,
    ) {
        if let Some((view, _)) = &self.settings_view {
            view.update(cx, |view, cx| view.show_cleanup(result, cx));
        } else if let Err(error) = result {
            log::warn!("storage cleanup failed: {error}");
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::{Root, WindowExt as _};
    use gpui_kit::{TestAppContext, px, size};

    #[test]
    fn a_long_list_is_counted() {
        let preview = Preview {
            worktrees: (0..NAMED + 2).map(|n| format!("w{n}")).collect(),
            shown: CleanupShown::default(),
            removes: 1,
            bytes: 1,
            files: (vec![PathBuf::new(); 3], 2048),
        };
        let text = preview.text();
        assert!(text.contains("…and 2 more."), "{text}");
        assert!(text.contains("3 old capture and log file(s)"), "{text}");
    }

    #[gpui_kit::test]
    fn a_cleanup_by_hand_asks_before_anything_goes(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let mut settings = engine.settings().unwrap();
        settings.cleanup.artifacts_after_days = Some(1);
        engine.save_settings(&settings).unwrap();
        let capture = data.path().join("screenshots/old.png");
        std::fs::create_dir_all(capture.parent().unwrap()).unwrap();
        std::fs::write(&capture, "png").unwrap();
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86_400);
        std::fs::File::options()
            .write(true)
            .open(&capture)
            .unwrap()
            .set_modified(past)
            .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let window = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.preview_cleanup(CleanupScope::Rules, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            assert!(window.has_active_dialog(app), "it asks first");
            assert!(capture.exists());
        })
        .unwrap();
    }

    /// A worktree that turned clean while the question was open would now go
    /// whole, with its ignored files: the user agreed to its packages only.
    #[gpui_kit::test]
    fn a_worktree_shown_losing_its_packages_is_not_removed_whole(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let engine = Engine::open(&data).unwrap();
        let project = engine
            .create_demo_project(&tmp.path().join("demo"))
            .unwrap();
        let thread = engine
            .create_thread(&project.id, "Fix it", Isolation::Worktree)
            .unwrap();
        let dir = PathBuf::from(thread.worktree_path.clone().unwrap());
        engine.delete_thread(&thread.id, false).unwrap();
        let mut settings = engine.settings().unwrap();
        settings.cleanup.worktree_on_delete = true;
        engine.save_settings(&settings).unwrap();
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86_400);
        std::fs::File::open(&dir)
            .unwrap()
            .set_modified(past)
            .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.clone(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        let run = |cx: &mut TestAppContext, shown: CleanupShown| {
            cx.update(|app| {
                owner.update(app, |owner, cx| {
                    owner.run_cleanup(CleanupScope::Rules, Some(shown), cx);
                });
            });
            cx.run_until_parked();
        };

        let mut packages = CleanupShown::default();
        packages
            .folders
            .insert(dir.canonicalize().unwrap().join("node_modules"));
        run(cx, packages);
        assert!(dir.exists(), "shown losing packages, so it stays");

        let planned = engine
            .plan_cleanup(CleanupScope::Rules, &[], perihelion_core::now_ms(), &|_| {
                Ok(None)
            })
            .unwrap();
        let mut whole = CleanupShown::default();
        planned.candidates[0].show_in(&mut whole);
        run(cx, whole);
        assert!(!dir.exists(), "shown going whole, so it goes");
    }
}
