//! What an agent says after its prompt has ended, as Claude's adapter does,
//! with a fake agent.

use super::prompt_tests::Fake;
use super::*;
use gpui_kit::TestAppContext;
use perihelion_core::{Item, RunStatus};
use perihelion_engine::SubagentStatus;

/// Ends the prompt at once, then, once the test says so, goes on by itself:
/// what it does is named by the message.
const AGENT: &str = r#"log=$0; open=
while IFS= read -r line; do
printf '%s\n' "$line" >> "$log"
id=${line#*\"id\":}; id=${id%%[!0-9]*}
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$1" "$2"; }
upd() { printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":%s}}\n' "$1" "$2"; }
say() { upd "$1" "{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$2\"}}"; }
sub() { upd s1 "{\"sessionUpdate\":\"subagent_update\",\"sessionId\":\"a\",\"title\":\"Agent a\",\"state\":{\"state\":\"$1\"}}"; }
again() { upd s1 '{"sessionUpdate":"subagent_update","sessionId":"a","state":{"state":"running"}}'; }
two() { sub running; upd s1 '{"sessionUpdate":"subagent_update","sessionId":"b","title":"Agent b","state":{"state":"running"}}'; }
ended() { printf '{"jsonrpc":"2.0","method":"_claude/sdkMessage","params":{"sessionId":"s1","message":{"type":"result","subtype":"success","is_error":false,"num_turns":%s}}}\n' "$1"; }
ask() { printf '{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{"sessionId":"%s","toolCall":{"toolCallId":"p1","title":"%s","kind":"execute"},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"reject","name":"Reject","kind":"reject_once"}]}}\n' "$1" "$2"; }
tasks() { printf '{"jsonrpc":"2.0","method":"_claude/sdkMessage","params":{"sessionId":"s1","message":{"type":"system","subtype":"background_tasks_changed","tasks":%s}}}\n' "$1"; }
go() { while [ ! -e "$log.$1" ]; do [ -e "$log" ] || exit; sleep 0.02; done; }
case "$line" in
*'"method":"initialize"'*) reply "$id" '"result":{"protocolVersion":1,"agentCapabilities":{}}' ;;
*'"method":"session/new"'*) if [ -e "$log.nosession" ]; then rm "$log.nosession"; reply "$id" '"error":{"code":-32603,"message":"No session"}'
  else reply "$id" '"result":{"sessionId":"s1"}'; fi ;;
*'"error":'*) ;;
*'"id":99,'*cancelled*) if [ -e "$log.silent" ]; then again; else say s1 "Not answered."; fi ;;
*'"id":99,'*) say s1 "Answered."; ended 1 ;;
*'"method":"session/cancel"'*) if [ -n "$open" ]; then
    [ -e "$log.mute" ] || ended 1
    reply "$open" '"result":{"stopReason":"cancelled"}'; open=; again
  elif [ ! -e "$log.silent" ]; then say s1 "Too late."; fi ;;
*'"method":"session/prompt"'*)
  if [ -e "$log.deny" ]; then rm "$log.deny"
    reply "$id" '"error":{"code":-32003,"message":"Quota exceeded"}'; continue; fi
  case "$line" in
  # First: a handed over history names the messages below.
  *hangs*) ( go done; say s1 "Other done."; reply "$id" '"result":{"stopReason":"end_turn"}' ) & ;;
  *helpers*) sub running; say a "Looking."; ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; say a "Still looking."; go end; sub idle ) & ;;
  *wakes*) reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; ended 0; say s1 "The build passed."
      upd s1 '{"sessionUpdate":"tool_call","toolCallId":"t2","title":"cargo test","kind":"execute","status":"completed"}'
      go end; ended 1 ) & ;;
  *steps*) reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; say s1 "Building."
      upd s1 '{"sessionUpdate":"tool_call","toolCallId":"t3","title":"cargo build","kind":"execute","status":"in_progress"}'
      upd s1 '{"sessionUpdate":"tool_call_update","toolCallId":"t3","title":"cargo build --release","status":"completed"}'
      ask s1 "rm target"
      printf '{"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":99}}\n'
      say s1 "Built."; ended 1 ) & ;;
  *twice*) reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; say s1 "One."; ended 1; say s1 "Two."
      printf '{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"p1","title":"Clean","kind":"execute","rawInput":{"command":"rm -rf target"}},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"reject","name":"Reject","kind":"reject_once"}]}}\n' ) & ;;
  *quits*) sub running; ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; ask a "rm target"; go end; sub idle ) & ;;
  # Its end was that of a turn of its own: a command it had left running ends.
  *returns*) case "$line" in *both*) two ;; *) sub running ;; esac
    ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; say a "First."; sub idle; sub running; say a "Back."; sub idle ) & ;;
  # A turn of its own it never says the end of, then one that `a` opens, then another.
  *lulls*) ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; say s1 "Thinking."; go again; sub running
      go end; sub idle; say s1 "Woke up."; ask s1 "rm target" ) & ;;
  # `a` goes on, which alone opens a turn, and the agent sums up after its end.
  *rejoins*) sub running; ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; sub idle; sub running; go end; sub idle; say s1 "Summary."; ended 1 ) & ;;
  *launches*) open=$id
    ( go go; upd s1 '{"sessionUpdate":"subagent_update","sessionId":"b","title":"Agent b","state":{"state":"running"}}'
      say b "Looking." ) & ;;
  *rouses*) open=$id
    ( go go; say s1 "Woke up."; ask s1 "rm target" ) & ;;
  *consults*) open=$id; sub running; ask a "rm target" ;;
  *inquires*) ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; ask s1 "rm target"; go again; ask s1 "rm target" ) & ;;
  # Two subagents; `a` ends and is then taken up again, with no word of it.
  *resumes*) two; ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; sub idle; go again; ask a "rm target"; say b "B." ) & ;;
  *pair*) two; ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; sub idle ) & ;;
  *again*) ask a "rm target"; say b "B." ;;
  *permission*) sub running; ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; ask a "rm target" ) & ;;
  *serves*) tasks '[{"task_id":"b1","task_type":"local_bash","description":"npm run dev"}]'
    ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; tasks '[]' ) & ;;
  *awaits*) tasks '[{"task_id":"m1","task_type":"mcp_task","description":"deploy"}]'
    ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; tasks '[]' ) & ;;
  *limited*) reply "$id" '"error":{"code":-32003,"message":"Quota exceeded","data":{"resetsAt":"2099-01-01T00:00:00Z","other":"kept out"}}' ;;
  *dies*) sub running; ended 1; reply "$id" '"result":{"stopReason":"end_turn"}'
    ( go go; say s1 "Half"; go end; kill $$ ) & ;;
  *) say s1 "Plain answer."; reply "$id" '"result":{"stopReason":"end_turn"}' ;;
  esac ;;
esac
done"#;

struct Run(Fake);

impl Run {
    fn new(cx: &mut TestAppContext, message: &str) -> Self {
        let fake = Fake::with_agent(cx, AGENT);
        fake.workspace.read_with(cx, |ws, _| {
            assert!(ws.agents.iter().any(|a| a.provider == fake.choice.provider));
        });
        fake.send(cx, TurnMessage::Typed(message.into()));
        fake.wait(cx, |ws| fake.idle(ws));
        Self(fake)
    }

    fn engine(&self, cx: &mut TestAppContext) -> Engine {
        self.0.workspace.read_with(cx, |ws, _| ws.engine.clone())
    }

    fn items(&self, cx: &mut TestAppContext) -> Vec<Item> {
        let engine = self.engine(cx);
        engine.thread_view(&self.0.thread).unwrap().items
    }

    /// Ends the agent's process, as a crash does.
    fn exit(&self, cx: &mut TestAppContext) {
        self.0.act(cx, |ws, _, cx| {
            let live = &ws.live[&self.0.key];
            let generation = live.generation;
            live.connection.shutdown();
            let exited = AgentEvent::Exited { code: None };
            ws.on_agent_event(&self.0.key, generation, exited, cx);
        });
        self.0.wait(cx, |ws| !ws.live.contains_key(&self.0.key));
    }

    /// The app closes: the agent goes, and nothing says so.
    fn quit(&self, cx: &mut TestAppContext) {
        self.0
            .act(cx, |ws, _, _| ws.end_thread_agents(&self.0.thread));
    }

    fn noted(&self, cx: &mut TestAppContext) -> Option<String> {
        let key = format!("lost_work:{}", self.0.thread);
        self.engine(cx).store().get_setting(&key).unwrap()
    }

    fn texts(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.items(cx).into_iter().map(|item| item.text).collect()
    }

    fn running(&self, ws: &Workspace) -> bool {
        ws.open.as_ref().unwrap().running.is_some()
    }

    fn shows(&self, ws: &Workspace, text: &str) -> bool {
        let open = ws.open.as_ref().unwrap();
        open.items.iter().any(|item| item.text == text)
    }

    /// The one subagent: what its chat says, and how it stands.
    fn child(&self, cx: &mut TestAppContext) -> (Vec<String>, SubagentStatus) {
        let engine = self.engine(cx);
        let child = engine.subagents_of(&self.0.thread).unwrap().pop().unwrap();
        let items = engine.thread_view(&child.thread_id).unwrap().items;
        (items.into_iter().map(|i| i.text).collect(), child.status)
    }

    /// What the chat of the subagent `session` says, and how it stands.
    fn child_of(&self, cx: &mut TestAppContext, session: &str) -> (Vec<String>, SubagentStatus) {
        let engine = self.engine(cx);
        let children = engine.subagents_of(&self.0.thread).unwrap();
        let child = (children.into_iter().find(|c| c.agent_session == session)).unwrap();
        let view = engine.thread_view(&child.thread_id).unwrap();
        (
            view.items.into_iter().map(|i| i.text).collect(),
            child.status,
        )
    }

    /// Gives the chat a worktree, and the pull request of it that was merged.
    fn merged_pull(&self, cx: &mut TestAppContext) -> perihelion_engine::PullNow {
        let engine = self.engine(cx);
        let store = engine.store();
        let mut own = store.get_thread(&self.0.thread).unwrap().unwrap();
        own.worktree_path = Some(self.0.folder.path().display().to_string());
        store.update_thread(&own).unwrap();
        self.0.act(cx, |ws, _, _| ws.reload_projects());
        perihelion_engine::PullNow {
            url: "https://github.com/o/r/pull/1".into(),
            number: 1,
            state: "MERGED".into(),
            ended_at: perihelion_core::now_ms() + 1000,
        }
    }

    /// A second agent of the chat, whose turn lasts until the file `done`.
    fn second_agent(&self, cx: &mut TestAppContext) {
        let engine = self.engine(cx);
        let id = engine
            .add_custom_provider(perihelion_engine::CustomProviderConfig {
                id: String::new(),
                label: "Other fake".into(),
                program: "/bin/sh".into(),
                args: vec![
                    "-c".into(),
                    AGENT.into(),
                    self.0.file_path("").display().to_string(),
                ],
                env: Vec::new(),
                default_model: "default".into(),
                enabled: true,
                registry: None,
            })
            .unwrap();
        let other = engine
            .workspace_agents()
            .into_iter()
            .find(|agent| agent.provider == id)
            .unwrap();
        let target = TurnTarget {
            thread_id: self.0.thread.clone(),
            workdir: self.0.folder.path().into(),
            model: None,
            options: Vec::new(),
        };
        self.0.act(cx, |ws, window, cx| {
            let message = TurnMessage::Typed("hangs".into());
            assert!(ws.launch_turn(target, other, message, Vec::new(), window, cx));
        });
        self.0.wait(cx, |ws| ws.preparing.is_empty());
    }

    fn statuses(&self, cx: &mut TestAppContext) -> Vec<RunStatus> {
        let engine = self.engine(cx);
        let runs = engine.thread_view(&self.0.thread).unwrap().runs;
        runs.into_iter().map(|run| run.status).collect()
    }
}

#[gpui_kit::test]
fn a_subagent_that_outlives_its_turn_keeps_writing_its_chat(cx: &mut TestAppContext) {
    let run = Run::new(cx, "helpers");
    let (said, status) = run.child(cx);
    assert_eq!(
        (said, status),
        (vec!["Looking.".into()], SubagentStatus::Running)
    );
    run.0.file("go");
    run.0.file("end");
    run.0.wait(cx, |ws| ws.native_subagents.is_empty());
    let (said, status) = run.child(cx);
    assert_eq!(said, ["Looking.Still looking."]);
    assert_eq!(status, SubagentStatus::Completed);
    // It was no turn of the chat's own agent.
    assert_eq!(run.statuses(cx), [RunStatus::Completed]);
    assert!(
        !run.texts(cx)
            .iter()
            .any(|t| t == "Background activity updated")
    );
}

#[gpui_kit::test]
fn what_the_agent_does_by_itself_is_a_turn_of_its_own(cx: &mut TestAppContext) {
    let run = Run::new(cx, "wakes");
    run.0.file("go");
    run.0.wait(cx, |ws| run.shows(ws, "The build passed."));
    run.0.workspace.read_with(cx, |ws, _| {
        assert!(run.running(ws));
        assert!(ws.thread_busy(&run.0.thread));
        assert!(ws.agents_at_work());
    });
    // A message sent meanwhile waits for it, as for any running turn.
    run.0.act(cx, |ws, window, cx| {
        let fake = &run.0.choice.provider;
        ws.agent_ix = ws.agents.iter().position(|a| &a.provider == fake).unwrap();
        assert_eq!(&ws.agents[ws.agent_ix].provider, fake);
        ws.composer
            .update(cx, |state, cx| state.set_value("and then", window, cx));
        ws.send(window, cx);
    });
    assert_eq!(run.0.prompts().len(), 1);
    run.0.file("end");
    run.0
        .wait(cx, |ws| run.0.idle(ws) && run.shows(ws, "Plain answer."));
    assert_eq!(run.statuses(cx), [RunStatus::Completed; 3]);
    // The fake sends in plan mode, which says so before the message.
    let said: Vec<_> = run.texts(cx);
    let said: Vec<&str> = said
        .iter()
        .filter_map(|t| t.rsplit("\n\n").next())
        .collect();
    assert_eq!(
        said,
        [
            "wakes",
            "Background activity updated",
            "The build passed.",
            "cargo test",
            "and then",
            "Plain answer.",
        ]
    );
    let items = run.items(cx);
    assert!(perihelion_engine::is_background_turn(&items[1]));
    cx.update_window(run.0.frame, |_, window, app| {
        use gpui_kit::test::TestWindowExt as _;
        window.render_frame(app);
        let marker = format!("background-turn-{}", items[1].id);
        assert!(window.find(SharedString::from(marker)).visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_background_subagents_request_is_asked_and_answered(cx: &mut TestAppContext) {
    let run = Run::new(cx, "permission");
    run.0.file("go");
    let card = |ws: &Workspace| {
        let open = ws.open.as_ref()?;
        Some(open.permission.as_ref()?.title.to_string())
    };
    run.0.wait(cx, |ws| {
        card(ws).as_deref() == Some("Agent a (subagent): rm target")
    });
    run.0.act(cx, |ws, _, cx| {
        ws.answer_permission(Some("allow".into()), cx)
    });
    run.0.wait(cx, |ws| {
        run.0.idle(ws) && run.shows(ws, "Answered.") && !run.running(ws)
    });
    assert!(run.0.answers()[0].contains("\"allow\""));
    // The subagent goes on after the turn it asked in.
    assert!(run.child(cx).1.is_live());
    assert_eq!(run.statuses(cx), [RunStatus::Completed; 2]);
}

/// What was asked while a new session was prepared has no turn to answer it.
#[gpui_kit::test]
fn a_request_held_for_a_session_that_is_replaced_is_refused(cx: &mut TestAppContext) {
    let run = Run::new(cx, "permission");
    let thread = run.0.thread.clone();
    run.0.act(cx, |ws, _, _| {
        ws.preparing.insert(thread.clone());
    });
    run.0.file("go");
    run.0
        .wait(cx, |ws| !ws.live[&run.0.key].beside.held.is_empty());
    assert!(run.0.answers().is_empty());
    run.0.act(cx, |ws, _, cx| {
        ws.preparing.remove(&thread);
        ws.live.get_mut(&run.0.key).unwrap().native = None;
        ws.replay_held(&thread, cx);
    });
    run.0.wait(cx, |_| !run.0.answers().is_empty());
    assert!(run.0.answers()[0].contains("cancelled"));
    assert_eq!(run.statuses(cx), [RunStatus::Completed]);
}

#[gpui_kit::test]
fn stop_ends_a_turn_of_the_agents_own(cx: &mut TestAppContext) {
    let run = Run::new(cx, "wakes");
    run.0.file("go");
    run.0.wait(cx, |ws| run.shows(ws, "The build passed."));
    run.0.act(cx, |ws, _, cx| ws.stop(cx));
    run.0.wait(cx, |ws| run.0.idle(ws) && !run.running(ws));
    assert_eq!(
        run.statuses(cx),
        [RunStatus::Completed, RunStatus::Interrupted]
    );
    // What trails in after it starts nothing.
    run.0
        .wait(cx, |_| !run.0.requests("session/cancel").is_empty());
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(run.statuses(cx).len(), 2);
    assert!(!run.texts(cx).iter().any(|t| t.contains("Too late.")));
}

/// With no model turn open nothing trails in, so what comes next is new.
#[gpui_kit::test]
fn what_the_agent_says_after_a_stopped_subagent_is_kept(cx: &mut TestAppContext) {
    let run = Run::new(cx, "rejoins");
    run.0.file("silent");
    run.0.file("go");
    run.0.wait(cx, |ws| run.running(ws));
    run.0.act(cx, |ws, _, cx| ws.stop(cx));
    run.0.wait(cx, |ws| run.0.idle(ws) && !run.running(ws));
    run.0.file("end");
    run.0.wait(cx, |ws| run.shows(ws, "Summary."));
    assert_eq!(run.statuses(cx)[1], RunStatus::Interrupted);
}

/// Claude's adapter says so again once a subagent's request is answered.
#[gpui_kit::test]
fn a_subagent_stopped_while_it_asks_starts_no_turn(cx: &mut TestAppContext) {
    let run = Run::new(cx, "permission");
    run.0.file("silent");
    run.0.file("go");
    run.0.wait(cx, |ws| {
        run.running(ws) && ws.live[&run.0.key].permission().is_some()
    });
    run.0.act(cx, |ws, _, cx| ws.stop(cx));
    run.0
        .wait(cx, |_| !run.0.requests("session/cancel").is_empty());
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    run.0.act(cx, |ws, _, _| assert!(!run.running(ws)));
    let stopped = [RunStatus::Completed, RunStatus::Interrupted];
    assert_eq!(run.statuses(cx), stopped);

    // The same in a turn of the user's.
    let run = Run::new(cx, "plain");
    run.0.file("silent");
    run.0.send(cx, TurnMessage::Typed("consults".into()));
    run.0.wait(cx, |ws| {
        (ws.live.get(&run.0.key)).is_some_and(|live| live.permission().is_some())
    });
    run.0.act(cx, |ws, _, cx| ws.stop(cx));
    run.0.wait(cx, |ws| !run.running(ws));
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    run.0.act(cx, |ws, _, _| assert!(!run.running(ws)));
    assert_eq!(run.statuses(cx), stopped);
}

/// Claude woke by itself, say by a command that ended, and its first act shows
/// as nothing but the new subagent.
#[gpui_kit::test]
fn a_new_subagent_after_a_stopped_turn_is_followed(cx: &mut TestAppContext) {
    let run = Run::new(cx, "plain");
    run.0.send(cx, TurnMessage::Typed("launches".into()));
    run.0.wait(cx, |_| run.0.prompts().len() == 2);
    run.0.act(cx, |ws, _, cx| ws.stop(cx));
    run.0.wait(cx, |ws| !run.running(ws));
    run.0.file("go");
    run.0.wait(cx, |ws| {
        run.running(ws) && !ws.engine.subagents_of(&run.0.thread).unwrap().is_empty()
    });
    // What it says is kept, though not written out while it comes in.
    run.0.wait(cx, |ws| {
        let child = ws
            .engine
            .subagents_of(&run.0.thread)
            .unwrap()
            .pop()
            .unwrap();
        ws.engine.thread_view(&child.thread_id).unwrap().items.len() == 1
    });
    assert_eq!(run.child(cx).1, SubagentStatus::Running);
    assert_eq!(run.statuses(cx)[1], RunStatus::Interrupted);
}

/// What the agent asks in a turn it takes up by itself after a Stop is a new question.
#[gpui_kit::test]
fn a_request_of_a_turn_after_a_stopped_one_is_asked(cx: &mut TestAppContext) {
    let run = Run::new(cx, "plain");
    run.0.send(cx, TurnMessage::Typed("rouses".into()));
    run.0.wait(cx, |_| run.0.prompts().len() == 2);
    run.0.act(cx, |ws, _, cx| ws.stop(cx));
    run.0.wait(cx, |ws| !run.running(ws));
    run.0.file("go");
    run.0.wait(cx, |ws| {
        run.running(ws) && ws.live[&run.0.key].permission().is_some()
    });
    run.0.act(cx, |ws, _, cx| {
        ws.answer_permission(Some("allow".into()), cx)
    });
    run.0.wait(cx, |ws| {
        run.shows(ws, "Woke up.Answered.") && !run.running(ws)
    });
    assert!(run.0.answers()[0].contains("\"allow\""));
}

/// A turn that ended by its long silence does not stand for the next one.
#[gpui_kit::test]
fn a_turn_after_a_silent_and_a_stopped_one_may_ask(cx: &mut TestAppContext) {
    let run = Run::new(cx, "lulls");
    run.0.file("silent");
    run.0.file("go");
    run.0.wait(cx, |ws| run.shows(ws, "Thinking."));
    for _ in 0..130 {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
    run.0.wait(cx, |ws| !run.running(ws));
    run.0.file("again");
    run.0.wait(cx, |ws| run.running(ws));
    run.0.act(cx, |ws, _, cx| ws.stop(cx));
    run.0.wait(cx, |ws| run.0.idle(ws) && !run.running(ws));
    run.0.file("end");
    run.0.wait(cx, |ws| {
        assert!(run.0.answers().is_empty(), "refused without a word");
        ws.live[&run.0.key].permission().is_some()
    });
}

/// A turn that opened with its request has not ended with a word that trails in.
#[gpui_kit::test]
fn a_stopped_turn_that_opened_with_a_request_asks_no_more(cx: &mut TestAppContext) {
    let run = Run::new(cx, "inquires");
    run.0.file("go");
    run.0.wait(cx, |ws| {
        run.running(ws) && ws.live[&run.0.key].permission().is_some()
    });
    run.0.act(cx, |ws, _, cx| ws.stop(cx));
    run.0
        .wait(cx, |_| !run.0.requests("session/cancel").is_empty());
    // "Too late." and "Not answered." are on their way.
    std::thread::sleep(Duration::from_millis(100));
    run.0.file("again");
    run.0.wait(cx, |ws| {
        assert!(ws.live[&run.0.key].permission().is_none());
        run.0.answers().len() == 2
    });
    assert!(run.0.answers()[1].contains("cancelled"));
    assert_eq!(run.statuses(cx).len(), 2);
}

/// Without a word of its turns' ends, the stopped one may still be going on.
#[gpui_kit::test]
fn a_request_after_a_stop_of_an_agent_that_tells_no_ends_is_refused(cx: &mut TestAppContext) {
    let run = Run::new(cx, "plain");
    run.0.file("mute");
    run.0.send(cx, TurnMessage::Typed("rouses".into()));
    run.0.wait(cx, |_| run.0.prompts().len() == 2);
    run.0.act(cx, |ws, _, cx| ws.stop(cx));
    run.0.wait(cx, |ws| !run.running(ws));
    run.0.file("go");
    run.0.wait(cx, |ws| {
        assert!(ws.live[&run.0.key].permission().is_none());
        !run.0.answers().is_empty()
    });
    assert!(run.0.answers()[0].contains("cancelled"));
}

#[gpui_kit::test]
fn what_trails_in_after_a_stopped_request_starts_no_turn(cx: &mut TestAppContext) {
    let run = Run::new(cx, "inquires");
    run.0.file("go");
    run.0.wait(cx, |ws| {
        run.running(ws) && ws.live[&run.0.key].permission().is_some()
    });
    run.0.act(cx, |ws, _, cx| ws.stop(cx));
    run.0
        .wait(cx, |_| !run.0.requests("session/cancel").is_empty());
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(run.statuses(cx).len(), 2);
    assert!(
        !run.texts(cx)
            .iter()
            .any(|t| t.contains("answered.") || t.contains("Too late."))
    );
}

#[gpui_kit::test]
fn a_turn_of_the_agents_own_ends_after_a_long_silence(cx: &mut TestAppContext) {
    let run = Run::new(cx, "wakes");
    run.0.file("go");
    run.0.wait(cx, |ws| run.shows(ws, "cargo test"));
    let tick = |cx: &mut TestAppContext, seconds: u32| {
        for _ in 0..seconds {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
    };
    tick(cx, 60);
    run.0
        .workspace
        .read_with(cx, |ws, _| assert!(run.running(ws)));
    tick(cx, 70);
    run.0.wait(cx, |ws| !run.running(ws));
    assert_eq!(run.statuses(cx), [RunStatus::Completed; 2]);
}

#[gpui_kit::test]
fn the_agent_dying_fails_its_own_turn_and_its_subagents(cx: &mut TestAppContext) {
    let run = Run::new(cx, "dies");
    run.0.file("go");
    run.0.wait(cx, |ws| run.shows(ws, "Half"));
    run.0.file("end");
    run.0.wait(cx, |ws| !ws.live.contains_key(&run.0.key));
    assert_eq!(run.statuses(cx), [RunStatus::Completed, RunStatus::Failed]);
    assert_eq!(run.child(cx).1, SubagentStatus::Failed);
}

#[gpui_kit::test]
fn work_in_the_background_holds_what_would_close_the_agent(cx: &mut TestAppContext) {
    let run = Run::new(cx, "helpers");
    let thread = run.0.thread.clone();
    run.0.act(cx, |ws, window, cx| {
        assert!(!ws.thread_busy(&thread));
        assert!(ws.agents_at_work());
        let refused = ws.start_removal(thread.clone(), false, window, cx);
        assert_eq!(
            refused.err().flatten().as_deref(),
            Some(keep_awake::WORKS_ON)
        );
    });
    run.0.file("go");
    run.0.file("end");
    run.0.wait(cx, |ws| !ws.works_in_background(&run.0.thread));
}

#[gpui_kit::test]
fn the_next_agent_hears_once_of_work_lost_with_the_last(cx: &mut TestAppContext) {
    let run = Run::new(cx, "serves");
    run.exit(cx);
    run.0.send(cx, TurnMessage::Typed("next".into()));
    run.0.wait(cx, |ws| run.0.idle(ws));
    let told = |ix: usize| run.0.prompts()[ix].contains("That work is lost");
    assert!(!told(0) && told(1), "{:?}", run.0.prompts());
    run.0.send(cx, TurnMessage::Typed("after".into()));
    run.0.wait(cx, |ws| run.0.idle(ws));
    assert!(!told(2));
}

#[gpui_kit::test]
fn a_start_that_fails_keeps_the_news_of_lost_work(cx: &mut TestAppContext) {
    let run = Run::new(cx, "serves");
    run.exit(cx);
    run.0.file("nosession");
    let draft = ComposerDraft {
        text: "next".into(),
        ..ComposerDraft::default()
    };
    run.0.send(cx, TurnMessage::Composer(draft));
    // The words come back as they were typed.
    run.0.wait(cx, |ws| {
        run.0.idle(ws) && ws.live[&run.0.key].recorder.is_none()
    });
    run.0.workspace.read_with(cx, |ws, app| {
        assert_eq!(ws.composer.read(app).value().as_ref(), "next");
    });
    assert_eq!(run.0.prompts().len(), 1);
    run.0.send(cx, TurnMessage::Typed("retry".into()));
    run.0
        .wait(cx, |ws| run.0.idle(ws) && run.0.prompts().len() == 2);
    let prompt = run.0.prompts().pop().unwrap();
    assert_eq!(prompt.matches("That work is lost").count(), 1, "{prompt}");
    assert!(
        !run.texts(cx)
            .iter()
            .any(|t| t.contains("That work is lost"))
    );
}

#[gpui_kit::test]
fn a_prompt_turned_down_keeps_the_news_of_lost_work(cx: &mut TestAppContext) {
    let run = Run::new(cx, "serves");
    run.exit(cx);
    run.0.file("deny");
    for (words, sent) in [("first", 2), ("retry", 3), ("after", 4)] {
        run.0.send(cx, TurnMessage::Typed(words.into()));
        run.0
            .wait(cx, |ws| run.0.idle(ws) && run.0.prompts().len() == sent);
    }
    let told: Vec<bool> = (run.0.prompts().iter())
        .map(|prompt| prompt.contains("That work is lost"))
        .collect();
    assert_eq!(told, [false, true, true, false]);
}

#[gpui_kit::test]
fn an_agent_that_dies_with_the_news_leaves_it_for_the_next(cx: &mut TestAppContext) {
    let run = Run::new(cx, "serves");
    run.exit(cx);
    run.0.send(cx, TurnMessage::Typed("hangs".into()));
    run.0.wait(cx, |_| run.0.prompts().len() == 2);
    run.exit(cx);
    // The history handed to the next agent names `hangs` too, so let that turn end.
    run.0.file("done");
    run.0.send(cx, TurnMessage::Typed("next".into()));
    run.0
        .wait(cx, |ws| run.0.idle(ws) && run.0.prompts().len() == 3);
    let prompt = run.0.prompts().pop().unwrap();
    assert!(prompt.contains("That work is lost"), "{prompt}");
}

#[gpui_kit::test]
fn an_agent_dropped_with_work_running_leaves_the_news(cx: &mut TestAppContext) {
    let run = Run::new(cx, "serves");
    run.0.act(cx, |ws, _, cx| {
        assert!(ws.live[&run.0.key].beside.noted);
        ws.abandon_unpicked(&run.0.key, None, cx);
    });
    // Not only as running, which the end of another agent's work would take back.
    assert_eq!(run.noted(cx).as_deref(), Some("lost"));
}

/// Only Claude lists its background tasks, and a quit sends no `Exited`.
#[gpui_kit::test]
fn a_quit_keeps_the_news_of_a_subagent_left_at_work(cx: &mut TestAppContext) {
    let run = Run::new(cx, "helpers");
    run.quit(cx);
    run.0.send(cx, TurnMessage::Typed("next".into()));
    run.0
        .wait(cx, |ws| run.0.idle(ws) && run.0.prompts().len() == 2);
    assert!(run.0.prompts()[1].contains("That work is lost"));
}

#[gpui_kit::test]
fn nobody_is_told_of_work_that_ended_by_itself(cx: &mut TestAppContext) {
    let run = Run::new(cx, "helpers");
    assert!(run.noted(cx).is_some());
    run.0.file("go");
    run.0.file("end");
    run.0.wait(cx, |ws| !ws.works_in_background(&run.0.thread));
    assert_eq!(run.noted(cx), None);
    run.quit(cx);
    run.0.send(cx, TurnMessage::Typed("next".into()));
    run.0
        .wait(cx, |ws| run.0.idle(ws) && run.0.prompts().len() == 2);
    assert!(!run.0.prompts()[1].contains("That work is lost"));
}

#[gpui_kit::test]
fn work_that_ends_later_does_not_take_older_news_with_it(cx: &mut TestAppContext) {
    let run = Run::new(cx, "helpers");
    let thread = run.0.thread.clone();
    // Another agent of the chat ended with work of its own.
    run.0.act(cx, |ws, _, _| ws.note_lost_work(&thread));
    run.0.file("go");
    run.0.file("end");
    run.0.wait(cx, |ws| !ws.works_in_background(&run.0.thread));
    assert_eq!(run.noted(cx).as_deref(), Some("lost"));
    run.0.send(cx, TurnMessage::Typed("after".into()));
    run.0
        .wait(cx, |ws| run.0.idle(ws) && run.0.prompts().len() == 2);
    assert!(run.0.prompts()[1].contains("That work is lost"));
}

#[gpui_kit::test]
fn work_the_agent_waits_for_shows_as_working_until_it_ends(cx: &mut TestAppContext) {
    let run = Run::new(cx, "awaits");
    let thread = run.0.thread.clone();
    run.0.workspace.read_with(cx, |ws, _| {
        assert!(!ws.thread_busy(&thread));
        assert!(ws.works_in_background(&thread));
        assert!(ws.agents_at_work());
        let row = ws.listed(&thread).unwrap().clone();
        assert_eq!(
            ws.listed_status(&row),
            perihelion_core::ThreadStatus::Running
        );
        assert!(!ws.thread_flags(&row).settled);
    });
    // Neither its merged pull request nor idle compaction puts the chat away.
    let pull = run.merged_pull(cx);
    run.0.act(cx, |ws, _, cx| {
        ws.settle_for_pr(&thread, &pull);
        let row = ws.listed(&thread).unwrap().clone();
        assert!(!ws.settings.settle_marks.contains_key(thread.as_str()));
        assert!(!ws.may_compact_unasked(&row, cx));
    });
    run.0.file("go");
    run.0.wait(cx, |ws| !ws.works_in_background(&run.0.thread));
    run.0.act(cx, |ws, _, cx| {
        let row = ws.listed(&thread).unwrap().clone();
        assert!(ws.may_compact_unasked(&row, cx));
        ws.settle_for_pr(&thread, &pull);
        assert!(ws.settings.settle_marks.contains_key(thread.as_str()));
    });
    // It was no turn.
    assert_eq!(run.statuses(cx), [RunStatus::Completed]);
}

/// It is as often a server left on, whose end never comes.
#[gpui_kit::test]
fn a_command_left_running_holds_only_what_would_end_it(cx: &mut TestAppContext) {
    let run = Run::new(cx, "serves");
    let thread = run.0.thread.clone();
    let pull = run.merged_pull(cx);
    run.0.act(cx, |ws, window, cx| {
        assert!(ws.works_in_background(&thread));
        assert!(!ws.agents_at_work());
        let row = ws.listed(&thread).unwrap().clone();
        assert_eq!(ws.listed_status(&row), perihelion_core::ThreadStatus::Idle);
        assert!(!ws.may_compact_unasked(&row, cx));
        let refused = ws.start_removal(thread.clone(), false, window, cx);
        assert_eq!(
            refused.err().flatten().as_deref(),
            Some(keep_awake::WORKS_ON)
        );
        ws.settle_for_pr(&thread, &pull);
        assert!(ws.settings.settle_marks.contains_key(thread.as_str()));
        // Settled, it keeps its agent.
        assert!(ws.works_in_background(&thread));
    });
}

/// A fresh session and a move to another folder would both end the work.
#[gpui_kit::test]
fn neither_a_fresh_session_nor_a_move_ends_work_in_the_background(cx: &mut TestAppContext) {
    let run = Run::new(cx, "serves");
    let thread = run.0.thread.clone();
    run.engine(cx).arm_fresh_session(&thread).unwrap();
    let target = TurnTarget {
        thread_id: thread.clone(),
        workdir: run.0.folder.path().into(),
        model: None,
        options: Vec::new(),
    };
    let choice = run.0.choice.clone();
    run.0.act(cx, |ws, window, cx| {
        assert!(ws.fresh_session_due(&thread));
        let draft = ComposerDraft {
            text: "again".into(),
            ..ComposerDraft::default()
        };
        let message = TurnMessage::Composer(draft);
        assert!(!ws.launch_turn(target, choice, message, Vec::new(), window, cx));
        assert_eq!(ws.notice.take().as_deref(), Some(keep_awake::WORKS_ON));
        ws.while_busy(
            vec![thread.clone()],
            |_| Ok(()),
            |_, _, _: perihelion_engine::Result<()>, _, _| panic!("moved"),
            window,
            cx,
        );
        assert_eq!(ws.notice.as_deref(), Some(keep_awake::WORKS_ON));
        assert!(ws.works_in_background(&thread));
    });
    assert_eq!(run.0.prompts().len(), 1);
}

/// What the first agent does by itself waits until the second one's turn ends.
#[gpui_kit::test]
fn a_second_agents_turn_is_not_interrupted_by_the_firsts_own(cx: &mut TestAppContext) {
    let run = Run::new(cx, "wakes");
    run.second_agent(cx);
    run.0.file("go");
    run.0.file("end");
    run.0.wait(cx, |ws| {
        ws.live
            .get(&run.0.key)
            .is_some_and(|live| !live.beside.held.is_empty())
    });
    assert_eq!(run.statuses(cx).len(), 2);
    // Lets the second agent answer.
    run.0.file("done");
    run.0.wait(cx, |ws| {
        run.shows(ws, "The build passed.") && !ws.thread_busy(&run.0.thread)
    });
    assert_eq!(run.statuses(cx), [RunStatus::Completed; 3]);
    let texts = run.texts(cx);
    let place = |said: &str| texts.iter().position(|t| t == said).unwrap();
    assert!(place("Other done.") < place("Background activity updated"));
    assert!(place("Background activity updated") < place("The build passed."));
}

/// Held with its beginning are its end and what was taken back.
#[gpui_kit::test]
fn what_goes_on_behind_a_second_agents_turn_is_kept_whole(cx: &mut TestAppContext) {
    let run = Run::new(cx, "steps");
    run.second_agent(cx);
    run.0.file("go");
    run.0.wait(cx, |ws| {
        ws.live.get(&run.0.key).is_some_and(|live| {
            let held = &live.beside.held;
            matches!(held.last(), Some(AgentEvent::TurnEnded { .. }))
                && !held
                    .iter()
                    .any(|event| matches!(event, AgentEvent::PermissionRequest { .. }))
        })
    });
    run.0.file("done");
    run.0.wait(cx, |ws| {
        run.shows(ws, "Built.") && !ws.thread_busy(&run.0.thread)
    });
    let texts = run.texts(cx);
    assert!(
        texts.iter().any(|t| t == "cargo build --release"),
        "{texts:?}"
    );
    assert_eq!(run.statuses(cx), [RunStatus::Completed; 3]);
}

/// What a request is judged by is held with it: the end of a held turn before it
/// would else take away the command a rule forbids.
#[gpui_kit::test]
fn a_rule_holds_for_what_was_asked_in_a_second_held_turn(cx: &mut TestAppContext) {
    let run = Run::new(cx, "twice");
    run.second_agent(cx);
    let engine = run.engine(cx);
    engine
        .set_chat_runtime_mode(&run.0.thread, RuntimeMode::FullAccess)
        .unwrap();
    run.0.act(cx, |ws, _, _| {
        ws.settings.permission_rules = "deny execute rm -rf*".into();
    });
    run.0.file("go");
    run.0.wait(cx, |ws| {
        ws.live.get(&run.0.key).is_some_and(|live| {
            let last = live.beside.held.last();
            matches!(last, Some(AgentEvent::PermissionRequest { .. }))
        })
    });
    assert!(run.0.answers().is_empty());
    run.0.file("done");
    run.0.wait(cx, |_| !run.0.answers().is_empty());
    assert!(
        run.0.answers()[0].contains("reject"),
        "{:?}",
        run.0.answers()
    );
}

#[gpui_kit::test]
fn a_held_request_goes_with_the_subagent_that_asked(cx: &mut TestAppContext) {
    let run = Run::new(cx, "quits");
    run.second_agent(cx);
    run.0.file("go");
    run.0
        .wait(cx, |ws| !ws.live[&run.0.key].beside.held.is_empty());
    assert!(run.0.answers().is_empty());
    run.0.file("end");
    run.0.wait(cx, |_| !run.0.answers().is_empty());
    assert!(run.0.answers()[0].contains("cancelled"));
    assert_eq!(run.statuses(cx).len(), 2);
}

#[gpui_kit::test]
fn a_subagent_is_followed_past_a_later_turn(cx: &mut TestAppContext) {
    let run = Run::new(cx, "helpers");
    run.0.send(cx, TurnMessage::Typed("and then".into()));
    run.0
        .wait(cx, |ws| run.0.idle(ws) && run.shows(ws, "Plain answer."));
    run.0.file("go");
    run.0.file("end");
    run.0.wait(cx, |ws| ws.native_subagents.is_empty());
    let (said, status) = run.child(cx);
    assert_eq!(said, ["Looking.Still looking."]);
    assert_eq!(status, SubagentStatus::Completed);
    run.0
        .workspace
        .read_with(cx, |ws, _| assert!(!ws.awaits_background(&run.0.thread)));
}

#[gpui_kit::test]
fn a_held_request_goes_with_its_subagent_past_a_later_turn(cx: &mut TestAppContext) {
    let run = Run::new(cx, "quits");
    run.0.send(cx, TurnMessage::Typed("and then".into()));
    run.0
        .wait(cx, |ws| run.0.idle(ws) && run.shows(ws, "Plain answer."));
    run.second_agent(cx);
    run.0.file("go");
    run.0
        .wait(cx, |ws| !ws.live[&run.0.key].beside.held.is_empty());
    assert!(run.0.answers().is_empty());
    run.0.file("end");
    run.0.wait(cx, |_| !run.0.answers().is_empty());
    assert!(run.0.answers()[0].contains("cancelled"));
}

#[gpui_kit::test]
fn a_subagent_that_goes_on_after_its_end_is_followed(cx: &mut TestAppContext) {
    for message in ["returns", "both returns"] {
        let run = Run::new(cx, message);
        run.0.file("go");
        let whole = (
            vec!["First.".to_owned(), "Back.".to_owned()],
            SubagentStatus::Completed,
        );
        run.0.wait(cx, |ws| {
            let engine = &ws.engine;
            let children = engine.subagents_of(&run.0.thread).unwrap();
            let a = children.iter().find(|c| c.agent_session == "a").unwrap();
            let items = engine.thread_view(&a.thread_id).unwrap().items;
            a.status == SubagentStatus::Completed && items.len() == 2
        });
        assert_eq!(run.child_of(cx, "a"), whole);
        // The turn it went on in ends by itself.
        for _ in 0..4 {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
        run.0.wait(cx, |ws| run.0.idle(ws));
        assert_eq!(run.statuses(cx), [RunStatus::Completed; 2]);
    }
}

/// The end of such a turn would end the subagent with it.
#[gpui_kit::test]
fn a_subagent_starts_no_turn_of_an_agent_that_tells_no_ends(cx: &mut TestAppContext) {
    let run = Run::new(cx, "plain");
    run.0.act(cx, |ws, _, cx| {
        let generation = ws.live[&run.0.key].generation;
        let running = AgentEvent::Subagent {
            session_id: "s1".into(),
            subagent_id: "a".into(),
            title: None,
            description: None,
            state: Some(perihelion_acp::SubagentState::Running),
        };
        ws.on_agent_event(&run.0.key, generation, running, cx);
        assert!(!run.running(ws));
    });
}

#[gpui_kit::test]
fn a_subagent_taken_up_again_keeps_its_held_request(cx: &mut TestAppContext) {
    let run = Run::new(cx, "resumes");
    run.0.file("go");
    run.0.wait(cx, |ws| ws.native_subagents.len() == 1);
    run.second_agent(cx);
    run.0.file("again");
    run.0.wait(cx, |ws| {
        let engine = &ws.engine;
        let children = engine.subagents_of(&run.0.thread).unwrap();
        let b = children.iter().find(|c| c.agent_session == "b").unwrap();
        !engine.thread_view(&b.thread_id).unwrap().items.is_empty()
    });
    assert_eq!(run.child_of(cx, "a").1, SubagentStatus::Completed);
    assert!(run.0.answers().is_empty(), "{:?}", run.0.answers());
    run.0.workspace.read_with(cx, |ws, _| {
        let held = &ws.live[&run.0.key].beside.held;
        assert!(matches!(held[..], [AgentEvent::PermissionRequest { .. }]));
    });
}

#[gpui_kit::test]
fn a_subagent_taken_up_again_keeps_its_card(cx: &mut TestAppContext) {
    let run = Run::new(cx, "pair");
    run.0.file("go");
    run.0.wait(cx, |ws| ws.native_subagents.len() == 1);
    run.0.send(cx, TurnMessage::Typed("again".into()));
    run.0.wait(cx, |ws| {
        let engine = &ws.engine;
        let children = engine.subagents_of(&run.0.thread).unwrap();
        let b = children.iter().find(|c| c.agent_session == "b").unwrap();
        !engine.thread_view(&b.thread_id).unwrap().items.is_empty()
            && ws.live[&run.0.key].permission().is_some()
    });
    run.0.act(cx, |ws, _, cx| {
        ws.answer_permission(Some("allow".into()), cx)
    });
    run.0.wait(cx, |_| !run.0.answers().is_empty());
    assert!(run.0.answers()[0].contains("allow"));
}

/// What was said while the chat was held for a change that failed.
#[gpui_kit::test]
fn a_change_that_fails_lets_go_of_what_was_held(cx: &mut TestAppContext) {
    let run = Run::new(cx, "plain");
    let thread = run.0.thread.clone();
    run.0.act(cx, |ws, window, cx| {
        ws.while_busy(
            vec![thread.clone()],
            |_| Err(perihelion_engine::Error::Invalid("no".into())),
            Workspace::after_folder_change,
            window,
            cx,
        );
        let generation = ws.live[&run.0.key].generation;
        let said = AgentEvent::MessageChunk {
            session_id: "s1".into(),
            text: "By the way.".into(),
        };
        ws.on_agent_event(&run.0.key, generation, said, cx);
        assert!(!ws.live[&run.0.key].beside.held.is_empty());
    });
    run.0.wait(cx, |ws| run.shows(ws, "By the way."));
    run.0
        .workspace
        .read_with(cx, |ws, _| assert!(run.running(ws)));
}

/// The end of one agent's turn starts none for what the other said.
#[gpui_kit::test]
fn a_force_stop_forgets_what_was_held(cx: &mut TestAppContext) {
    let run = Run::new(cx, "wakes");
    run.second_agent(cx);
    run.0.file("go");
    run.0.wait(cx, |ws| {
        ws.live
            .get(&run.0.key)
            .is_some_and(|live| !live.beside.held.is_empty())
    });
    run.0.act(cx, |ws, _, cx| {
        ws.force_stop(&run.0.thread, None, cx).unwrap();
        assert!(ws.live.is_empty());
        assert!(!ws.thread_busy(&run.0.thread));
    });
    assert_eq!(
        run.statuses(cx),
        [RunStatus::Completed, RunStatus::Interrupted]
    );
}

/// The reset the adapter states is kept with the error, so a restart keeps it.
#[gpui_kit::test]
fn a_used_up_quota_says_when_it_lifts(cx: &mut TestAppContext) {
    let run = Run::new(cx, "limited");
    let engine = run.engine(cx);
    let hit = engine.usage_limit_hit(&run.0.thread).unwrap().unwrap();
    assert_eq!(hit.resets_at, Some(4_070_908_800_000));
    assert!(!hit.message.contains("kept out"), "{}", hit.message);
}

/// Closing the chat's agent leaves no subagent working.
#[gpui_kit::test]
fn a_shut_agent_takes_its_subagents_with_it(cx: &mut TestAppContext) {
    let run = Run::new(cx, "helpers");
    run.0
        .act(cx, |ws, _, _| ws.end_thread_agents(&run.0.thread));
    assert_eq!(run.child(cx).1, SubagentStatus::Stopped);
}
