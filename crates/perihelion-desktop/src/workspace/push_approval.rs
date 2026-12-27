//! The card of a push the pull request tool waits to make, naming the branch and the hooks
//! the push would run (see the engine's `push_approval`). Only the user answers it, and there
//! is no "always allow".

use std::time::{Duration, Instant};

use super::*;
use gpui_kit::base::TestSupportExt as _;
use perihelion_engine::{BridgeCall, PushAsk};

/// How often a waiting card checks that someone still waits for it.
const WATCH: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct PushApprovals {
    cards: Vec<Card>,
    next: u64,
}

struct Card {
    id: u64,
    chat: ThreadId,
    ask: PushAsk,
    /// Who waits.
    call: BridgeCall,
}

impl Workspace {
    pub(super) fn on_push_approval(&mut self, call: BridgeCall, cx: &mut Context<Self>) {
        let ask = match PushAsk::parse(&call.args) {
            Ok(ask) => ask,
            Err(error) => return call.answer(Err(error)),
        };
        self.push_approvals.next += 1;
        let id = self.push_approvals.next;
        let chat = call.chat.clone();
        let (deadline, stopped) = (call.deadline, call.stop_flag());
        self.push_approvals.cards.push(Card {
            id,
            chat: chat.clone(),
            ask,
            call,
        });
        // Ends the card when the agent's turn is stopped or nobody answers.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH).await;
                let gone = this.update(cx, |this, cx| {
                    let cards = &this.push_approvals.cards;
                    if !cards.iter().any(|card| card.id == id) {
                        return true;
                    }
                    let over = stopped.load(std::sync::atomic::Ordering::SeqCst)
                        || Instant::now() >= deadline;
                    if over {
                        this.answer_push(id, Err("The request was closed.".into()), cx);
                    }
                    over
                });
                if gone.unwrap_or(true) {
                    break;
                }
            }
        })
        .detach();
        self.notify_thread(&chat, NoticeKind::Approval, "needs your approval", cx);
        cx.notify();
    }

    /// `Ok(true)` lets the push run the hooks, `Ok(false)` declines it.
    fn answer_push(&mut self, id: u64, approved: Result<bool, String>, cx: &mut Context<Self>) {
        let cards = &mut self.push_approvals.cards;
        let Some(ix) = cards.iter().position(|card| card.id == id) else {
            return;
        };
        let reply = approved.map(|approved| {
            vec![serde_json::json!({
                "type": "text",
                "text": if approved { "approved" } else { "declined" },
            })]
        });
        cards.remove(ix).call.answer(reply);
        cx.notify();
    }

    /// The cards of `chat`.
    pub(super) fn render_push_approvals(
        &self,
        chat: &ThreadId,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.push_approvals
            .cards
            .iter()
            .filter(|card| card.chat == *chat)
            .map(|card| self.render_push_approval(card, cx))
            .collect()
    }

    fn render_push_approval(&self, card: &Card, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let id = card.id;
        let title = "Run this repository's push hooks?";
        let rows: Vec<(String, String)> = [("Branch".to_owned(), card.ask.branch.clone())]
            .into_iter()
            .chain(card.ask.hooks.clone())
            .collect();
        let said = rows
            .iter()
            .map(|(label, value)| format!("{label}: {value}"))
            .collect::<Vec<_>>()
            .join(". ");
        v_flex()
            .id(("push-approval", id))
            .test_support()
            .role(gpui_kit::Role::Group)
            .aria_label(format!("{title} {said}"))
            .px_3()
            .py_2()
            .gap_2()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(palette.warning.opacity(0.35))
            .bg(palette.warning_surface)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .small()
                            .text_color(palette.warning),
                    )
                    .child(div().flex_1().min_w_0().text_sm().child(title)),
            )
            .children(rows.into_iter().map(|(label, value)| {
                v_flex()
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(label),
                    )
                    .child(div().text_sm().child(value))
            }))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new(("push-approve", id))
                            .primary()
                            .small()
                            .label("Approve")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.answer_push(id, Ok(true), cx)
                            })),
                    )
                    .child(
                        Button::new(("push-decline", id))
                            .ghost()
                            .small()
                            .label("Decline")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.answer_push(id, Ok(false), cx)
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use gpui_kit::component::Root;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, TestAppContext};
    use serde_json::{Value, json};
    use std::io::{BufRead as _, BufReader, Write as _};

    #[gpui_kit::test]
    fn a_push_card_names_the_branch_and_hooks_and_only_a_click_answers(cx: &mut TestAppContext) {
        // Socket paths are short.
        let data = tempfile::Builder::new()
            .prefix("tp")
            .tempdir_in("/tmp")
            .unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine.set_builtin_mcp(Some(perihelion_acp::McpServerSpec {
            name: perihelion_engine::MCP_SERVER_NAME.to_owned(),
            command: "perihelion".to_owned(),
            ..Default::default()
        }));
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(
                &project.id,
                "One",
                perihelion_engine::Isolation::ProjectRoot,
            )
            .unwrap()
            .id;
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        cx.executor().allow_parking();
        let (engine2, path) = (engine.clone(), data.path().to_path_buf());
        let mut owner = None;
        let window = cx.open_window(
            gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(780.)),
            |window, app| {
                let entity = app.new(|cx| Workspace::new(engine2, path, window, cx));
                owner = Some(entity.clone());
                Root::new(entity, window, app)
            },
        );
        let (owner, window) = (owner.unwrap(), AnyWindowHandle::from(window));
        cx.run_until_parked();

        let mut launch = perihelion_engine::McpLaunch::default();
        engine.offer_html_render(&mut launch.servers);
        engine.offer_secret_requests(&mut launch, &chat);
        let env: std::collections::HashMap<_, _> = launch.servers[0].env.iter().cloned().collect();
        let ask = || {
            let socket = env["PERIHELION_BRIDGE_SOCKET"].clone();
            let line = json!({
                "token": env["PERIHELION_BRIDGE_TOKEN"],
                "chat": chat.to_string(),
                "tool": perihelion_engine::PUSH_APPROVAL_TOOL,
                "args": {"branch": "feat", "files": [".git/hooks/pre-push"],
                         "commands": [["send", "curl x\n\u{202e}y"]]},
                "timeout_ms": 30_000,
            });
            std::thread::spawn(move || {
                let mut stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
                writeln!(stream, "{line}").unwrap();
                let mut answer = String::new();
                BufReader::new(stream).read_line(&mut answer).unwrap();
                serde_json::from_str::<Value>(&answer).unwrap()
            })
        };
        for (button, expected) in [("push-approve", "approved"), ("push-decline", "declined")] {
            let asked = ask();
            for _ in 0..600 {
                cx.run_until_parked();
                if cx.update(|cx| !owner.read(cx).push_approvals.cards.is_empty()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            cx.update_window(window, |_, window, cx| {
                owner.update(cx, |this, cx| this.open_thread(&chat, window, cx));
                window.render_frame(cx);
                let id = owner.read(cx).push_approvals.cards[0].id;
                let card = window.find(("push-approval", id));
                let said = card.label().unwrap();
                assert_eq!(
                    said,
                    "Run this repository's push hooks? Branch: feat. \
                     Hook file: .git/hooks/pre-push. Configured hook send: curl x y"
                );
                window.click((button, id), cx);
            })
            .unwrap();
            for _ in 0..600 {
                cx.run_until_parked();
                if asked.is_finished() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(asked.join().unwrap()["content"][0]["text"], expected);
        }

        // Stopping the turn closes the card without an approval.
        let asked = ask();
        for _ in 0..600 {
            cx.run_until_parked();
            if cx.update(|cx| !owner.read(cx).push_approvals.cards.is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        engine.stop_browser_requests(&chat);
        cx.executor().advance_clock(WATCH);
        cx.run_until_parked();
        assert!(asked.join().unwrap()["error"].is_string());
        cx.update(|cx| assert!(owner.read(cx).push_approvals.cards.is_empty()));
    }
}
