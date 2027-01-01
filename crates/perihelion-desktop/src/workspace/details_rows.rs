//! Rows of the thread details card that came after the first ones: the
//! project's repositories, the servers the chat's processes run and the chats
//! it comes from and started. The card's list of rows is here too, for Settings.

use std::time::Duration;

use perihelion_acp::processes::stop_process;
use perihelion_engine::Server;

use super::render::details_card::row;
use super::*;
use crate::workspace::header::icon_button;

/// What the card can show, by the id kept in settings.
pub(crate) const ITEMS: [(&str, &str); 17] = [
    ("workspace", "Local checkout or worktree"),
    ("open-in", "Open in editor"),
    ("scripts", "Project scripts"),
    ("branch", "Branch and pull request"),
    ("linked", "Linked items"),
    ("git", "Git actions"),
    ("repositories", "Repositories"),
    ("changes", "Changes"),
    ("servers", "Servers"),
    ("automations", "Automations"),
    ("lineage", "Lineage"),
    ("side-chats", "Side chats"),
    ("tasks", "Agent tasks"),
    ("usage", "Usage limits"),
    ("context", "Context window"),
    ("cost", "Cost"),
    ("machine", "Machine load"),
];

/// Machine load and Agent tasks are hidden until turned on, as in T3 Code, so
/// `hidden` names one while it is shown.
pub(crate) fn listed_item_shown(hidden: &[String], id: &str) -> bool {
    hidden.iter().any(|item| item == id) == matches!(id, "machine" | "tasks")
}

/// Turns a card row on or off in the list kept in settings.
pub(crate) fn toggle_item(hidden: &mut Vec<String>, id: &str) {
    if hidden.iter().any(|item| item == id) {
        hidden.retain(|item| item != id);
    } else {
        hidden.push(id.to_owned());
    }
}

/// Server rows shown before "Show more", and how many each press adds.
const SERVER_PAGE: usize = 4;
/// Lineage rows shown before "Show more", and how many each press adds.
const LINEAGE_FIRST: usize = 6;
const LINEAGE_MORE: usize = 12;
/// How often the card looks for servers while it is on screen.
const SERVER_WATCH: Duration = Duration::from_secs(3);

/// The servers last found, and how far the card's lists are unfolded.
#[derive(Default)]
pub(super) struct DetailsRows {
    servers: (Option<ThreadId>, Vec<Server>),
    more_servers: usize,
    more_lineage: usize,
    /// The chat whose finished agents are shown.
    previous_of: Option<ThreadId>,
    /// The scheduled tasks last found to run in the open chat.
    pub(super) automations: Vec<perihelion_engine::ScheduledTask>,
}

impl Workspace {
    /// The card as it starts: every row but Git actions.
    pub(super) fn reset_details(&mut self, cx: &mut Context<Self>) {
        self.edit_settings(|settings| settings.hidden_details.clear(), cx);
        self.show_git_actions(false, cx);
    }

    /// Looks for the open chat's servers for as long as the window lives.
    pub(super) fn watch_servers(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SERVER_WATCH).await;
                let seen = this.update(cx, |this, cx| {
                    this.sample_automations(cx);
                    this.sample_servers(cx)
                });
                if seen.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// The processes of the open chat's agents and terminals, as
    /// [`perihelion_engine::listening_servers`] takes them.
    pub(super) fn chat_processes(&self, open: &OpenThread, cx: &App) -> (Vec<u32>, Vec<u32>) {
        self.processes_of(&open.thread.id, &open.workdir, cx)
    }

    /// [`Self::chat_processes`] of a chat that works in `workdir`.
    pub(super) fn processes_of(
        &self,
        thread: &ThreadId,
        workdir: &std::path::Path,
        cx: &App,
    ) -> (Vec<u32>, Vec<u32>) {
        let agents: Vec<u32> = self
            .live
            .values()
            .filter(|live| live.thread_id == *thread)
            .map(|live| live.connection.pid())
            .collect();
        let terminals: Vec<u32> = self
            .terminals
            .get(workdir)
            .into_iter()
            .flatten()
            .filter_map(|view| view.read(cx).process_id())
            .collect();
        (agents, terminals)
    }

    /// Reads the servers off the UI thread, if the card would show them.
    pub(super) fn sample_servers(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        if !self.details_shown() || !self.details_item("servers") {
            return;
        }
        let thread = open.thread.id.clone();
        let (agents, terminals) = self.chat_processes(open, cx);
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    perihelion_engine::listening_servers(&agents, &terminals)
                })
                .await;
            // A system that cannot say shows no servers.
            let found = found.unwrap_or_default();
            let _ = this.update(cx, |this, cx| this.show_servers(thread, found, cx));
        })
        .detach();
    }

    fn show_servers(&mut self, thread: ThreadId, found: Vec<Server>, cx: &mut Context<Self>) {
        let next = (Some(thread), found);
        if self.details_rows.servers != next {
            self.details_rows.servers = next;
            cx.notify();
        }
    }

    fn stop_server(
        &mut self,
        pid: u32,
        started: String,
        of: Option<ThreadId>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let stopped = cx
                .background_spawn(async move { stop_process(pid, &started) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = stopped {
                    this.fail("Couldn't stop the server", error);
                }
                this.sample_servers(cx);
                if let Some(chat) = &of {
                    this.load_popped_details(chat, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn server_rows(&self, open: &OpenThread, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (of, servers) = &self.details_rows.servers;
        if of.as_ref() != Some(&open.thread.id) {
            return Vec::new();
        }
        self.server_list(servers, self.details_rows.more_servers, None, cx)
    }

    /// The rows of `servers`, in the card of the main window or, with `popped`,
    /// of a chat's own window.
    pub(super) fn server_list(
        &self,
        servers: &[Server],
        more: usize,
        popped: Option<&ThreadId>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let shown = SERVER_PAGE + more;
        let mut rows: Vec<AnyElement> = servers
            .iter()
            .take(shown)
            .map(|server| {
                let (port, pid, started) = (server.port, server.pid, server.started.clone());
                let url = format!("http://localhost:{port}");
                let label = format!("{} :{port}", server.name);
                let (stop_name, stop_hint) = stop_words(server);
                h_flex()
                    .w_full()
                    .child(
                        row(
                            SharedString::from(format!("server-{port}-{pid}")),
                            IconName::Globe,
                            &label,
                            cx,
                        )
                        .flex_1()
                        .tooltip(format!("Open {url}"))
                        .on_click(cx.listener({
                            let chat = popped.cloned();
                            move |this, _, window, cx| match &chat {
                                Some(chat) => this.popped_link(chat, &url, cx),
                                None => this.open_link(&url, false, window, cx),
                            }
                        })),
                    )
                    .child(
                        icon_button(
                            SharedString::from(format!("stop-server-{port}-{pid}")),
                            IconName::CircleStop,
                        )
                        .size(px(32.))
                        .text_color(cx.theme().muted_foreground)
                        .accessibility_label(stop_name)
                        .tooltip(stop_hint)
                        .on_click(cx.listener({
                            let chat = popped.cloned();
                            move |this, _, _, cx| {
                                this.stop_server(pid, started.clone(), chat.clone(), cx)
                            }
                        })),
                    )
                    .into_any_element()
            })
            .collect();
        let hidden = servers.len().saturating_sub(shown);
        if hidden > 0 {
            let label = format!("Show {} more", hidden.min(SERVER_PAGE));
            rows.push(
                row("servers-more", IconName::ChevronDown, &label, cx)
                    .w_full()
                    .on_click(cx.listener({
                        let chat = popped.cloned();
                        move |this, _, _, cx| {
                            let held = (chat.as_ref())
                                .and_then(|chat| this.popouts.get_mut(chat)?.details.as_mut());
                            match held {
                                Some(held) => held.more_servers += SERVER_PAGE,
                                None => this.details_rows.more_servers += SERVER_PAGE,
                            }
                            cx.notify();
                        }
                    }))
                    .into_any_element(),
            );
        }
        rows
    }

    /// The project's repositories the chat works in, if there is more than one.
    pub(super) fn repository_rows(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let linked = open.linked_repos.included();
        if linked.is_empty() {
            return Vec::new();
        }
        let main = (open.project.name.clone(), open.project.root_path.clone());
        std::iter::once(main)
            .chain(linked)
            .enumerate()
            .map(|(ix, (name, root))| {
                let folder = PathBuf::from(&root);
                let changed = open.repo_changes.iter().flatten();
                let stat = changed
                    // Only the project's own name can be a linked repository's too.
                    .filter(|repo| !repo.submodule && repo.name == name)
                    .filter(|repo| (repo.root == open.workdir) == (ix == 0))
                    .flat_map(|repo| &repo.changes)
                    .fold(None, |sum, change| {
                        let (a, d) = sum.unwrap_or((0, 0));
                        Some((
                            a + u64::from(change.additions),
                            d + u64::from(change.deletions),
                        ))
                    });
                row(
                    SharedString::from(format!("repository-{ix}")),
                    IconName::FolderGit2,
                    &name,
                    cx,
                )
                .children(stat.map(|(a, d)| crate::change_tree::diff_stat(a, d, cx)))
                .w_full()
                .tooltip(format!("{root}\n{REVEAL_LABEL}"))
                .on_click(move |_, _, cx| cx.reveal_path(&folder))
                .into_any_element()
            })
            .collect()
    }

    /// The chats above this one, then the subagents and helpers it started:
    /// those at work, and the finished ones behind "Previous agents", as in T3 Code.
    pub(super) fn lineage_rows(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.lineage_rows_of(&open.thread.id, false, cx)
    }

    /// [`Self::lineage_rows`] of `of`; with `popped`, for the card of its window.
    pub(super) fn lineage_rows_of(
        &self,
        of: &ThreadId,
        popped: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let (above, below) = self.subagent_list.family(of);
        if above.is_empty() && below.is_empty() {
            return Vec::new();
        }
        let running = below.iter().filter(|(_, _, state)| *state == "Running");
        let heading = match running.count() {
            0 => "Lineage".to_owned(),
            n => format!("Lineage · {n} running"),
        };
        let failed = below.iter().filter(|(_, _, state)| *state == "Failed");
        let failed = failed.count();
        let (active, previous): (Vec<_>, Vec<_>) = below
            .into_iter()
            .partition(|(_, _, state)| matches!(*state, "Running" | "Waiting"));
        let expanded = self.details_rows.previous_of.as_ref() == Some(of);
        let helper = |(id, title, state): (ThreadId, SharedString, &str)| {
            let label = SharedString::from(format!("{title} · {state}"));
            (id, label, IconName::Bot, true)
        };
        let family: Vec<_> = above
            .into_iter()
            .map(|(id, title)| (id, title, IconName::ArrowUp, false))
            .chain(active.into_iter().map(helper))
            .collect();
        let at_work = family.len();
        let folded = previous.len();
        let listed = previous.into_iter().map(helper).filter(|_| expanded);
        let family: Vec<_> = family.into_iter().chain(listed).collect();
        let shown = LINEAGE_FIRST + self.details_rows.more_lineage;
        let hidden = family.len().saturating_sub(shown);
        let mut rows: Vec<AnyElement> = family
            .into_iter()
            .take(shown)
            .map(|(id, label, icon, below)| {
                row(
                    SharedString::from(format!("lineage-row-{id}")),
                    icon,
                    &label,
                    cx,
                )
                .w_full()
                .on_click(
                    cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                        // Other chats open in the main window.
                        if popped {
                            let id = id.clone();
                            this.in_main(cx, move |this, window, cx| {
                                window.activate_window();
                                this.open_thread(&id, window, cx);
                            });
                        } else if below {
                            let other = event.modifiers().secondary(cx);
                            this.open_helper(&id, other, window, cx)
                        } else {
                            this.open_thread(&id, window, cx)
                        }
                    }),
                )
                .into_any_element()
            })
            .collect();
        if folded > 0 {
            let mut label = "Previous agents".to_owned();
            if failed > 0 {
                label.push_str(&format!(" · {failed} failed"));
            }
            if !expanded {
                label.push_str(&format!(" · {folded}"));
            }
            let chat = of.clone();
            let icon = if expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            };
            let previous = row("lineage-previous", icon, &label, cx)
                .w_full()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let of = &mut this.details_rows.previous_of;
                    *of = (of.as_ref() != Some(&chat)).then(|| chat.clone());
                    cx.notify();
                }))
                .into_any_element();
            rows.insert(at_work.min(rows.len()), previous);
        }
        if hidden > 0 {
            let label = format!("Show {} more", hidden.min(LINEAGE_MORE));
            rows.push(
                row("lineage-more", IconName::ChevronDown, &label, cx)
                    .w_full()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.details_rows.more_lineage += LINEAGE_MORE;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        rows.insert(
            0,
            div()
                .px_4()
                .py_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(heading)
                .into_any_element(),
        );
        rows
    }
}

/// What the stop button of `server` is called, and its tooltip. A terminal
/// belongs to its folder, not to one chat, so the button says so.
fn stop_words(server: &Server) -> (String, &'static str) {
    let name = format!("Stop the server on port {}", server.port);
    if server.from_terminal {
        (
            format!("{name}, started in this folder's terminal"),
            "Stop (started in this folder's terminal)",
        )
    } else {
        (name, "Stop")
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn the_card_lists_servers_in_pages_and_reset_brings_every_row_back(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let server = |port: u16| Server {
            pid: u32::from(port),
            started: "then".into(),
            name: "node".into(),
            port,
            from_terminal: false,
        };
        let mut shared = server(3000);
        assert_eq!(stop_words(&shared).1, "Stop");
        shared.from_terminal = true;
        assert_eq!(
            stop_words(&shared),
            (
                "Stop the server on port 3000, started in this folder's terminal".into(),
                "Stop (started in this folder's terminal)"
            )
        );
        let listed = |port: u16| SharedString::from(format!("server-{port}-{port}"));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |ws, cx| {
                ws.open_thread(&ids[0], window, cx);
                ws.details_over_chat = true;
                ws.settings.show_details = true;
                ws.show_servers(ids[0].clone(), (3000..3006).map(server).collect(), cx);
            });
            window.render_frame(app);
            assert!(window.try_find(listed(3003)).is_some());
            assert!(window.try_find(listed(3004)).is_none());
            window.click("servers-more", app);
            window.render_frame(app);
            assert!(window.try_find(listed(3005)).is_some());

            // Hidden, the row is not drawn; reset shows it again.
            owner.update(app, |ws, cx| {
                ws.edit_settings(|s| s.hidden_details = vec!["servers".into()], cx);
                ws.show_git_actions(true, cx);
            });
            window.render_frame(app);
            assert!(window.try_find(listed(3000)).is_none());
            owner.update(app, |ws, cx| ws.reset_details(cx));
            window.render_frame(app);
            assert!(window.try_find(listed(3000)).is_some());
            let ws = owner.read(app);
            assert!(!ws.settings.show_git_actions && ws.settings.hidden_details.is_empty());
        })
        .unwrap();
    }
}
