//! Force stop, against a fake agent that ignores the cancel.

use std::time::Instant;

use perihelion_acp::processes::started_at;
use perihelion_core::RunId;

use super::super::force_stop::STOP_CONFIRM;
use super::prompt_tests::{AGENT, Fake};
use super::*;

fn running(fake: &Fake, ws: &Workspace) -> Option<RunId> {
    let recorder = ws.live.get(&fake.key)?.recorder.as_ref()?;
    Some(recorder.run_id().clone())
}

fn said(fake: &Fake, ws: &Workspace, text: &str) -> bool {
    let view = ws.engine.thread_view(&fake.thread).unwrap();
    view.items.iter().any(|item| item.text.contains(text))
}

#[gpui_kit::test]
fn an_agent_that_ignores_stop_can_be_force_stopped_with_all_it_started(
    cx: &mut gpui_kit::TestAppContext,
) {
    // Its child holds the agent's output open, as a tool's process may.
    let script = format!("sleep 30 & echo $! > \"$0.child\"\n{AGENT}");
    let fake = Fake::with_agent(cx, &script);
    fake.how("half");
    fake.send(cx, TurnMessage::Typed("work".into()));
    fake.wait(cx, |ws| {
        fake.prompts().len() == 1
            && ws
                .open
                .as_ref()
                .is_some_and(|open| open.items.iter().any(|i| i.text.contains("Half done")))
    });
    let child_file = fake.file_path("child");
    let child: u32 = std::fs::read_to_string(child_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut agent = 0;
    fake.act(cx, |ws, _, cx| {
        agent = ws.live[&fake.key].connection.pid();
        ws.stop(cx);
        let stop = ws.run_stop(&fake.thread).expect("stopping");
        assert!(!stop.unresponsive());
        // T3's wait has passed with no answer.
        let live = ws.live.get_mut(&fake.key).unwrap();
        live.stop_asked.as_mut().unwrap().since = Instant::now() - STOP_CONFIRM;
        ws.stop(cx);
        let stop = ws.run_stop(&fake.thread).expect("still stopping");
        assert!(
            stop.unresponsive(),
            "a second Stop does not start the wait again"
        );
        ws.queue.push(fake.thread.clone(), "waits".into());
    });
    assert!(started_at(agent).is_some() && started_at(child).is_some());

    fake.act(cx, |ws, _, cx| {
        let run = ws.run_stop(&fake.thread).unwrap().run;
        ws.force_stop(&fake.thread, Some(&run), cx).unwrap();
        // Ended at once, with what was written and the queue held.
        assert!(!ws.live.contains_key(&fake.key));
        assert!(ws.run_stop(&fake.thread).is_none());
        assert!(ws.open.as_ref().unwrap().running.is_none());
        assert!(ws.queue.is_paused(&fake.thread));
        assert!(said(&fake, ws, "Half done"));
        let view = ws.engine.thread_view(&fake.thread).unwrap();
        assert_eq!(view.runs[0].status, perihelion_core::RunStatus::Interrupted);
        assert_eq!(view.sessions[0].native_session_id.as_deref(), Some("s1"));
        ws.queue.clear();
    });
    let started = Instant::now();
    while started_at(agent).is_some() || started_at(child).is_some() {
        assert!(started.elapsed().as_secs() < 10, "the tree lives on");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // The next message starts an agent again and resumes the conversation.
    fake.how("confirm");
    fake.send(cx, TurnMessage::Typed("again".into()));
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert_eq!(fake.requests("session/load").len(), 1);
}

#[gpui_kit::test]
fn an_agent_that_confirms_late_ends_the_stop_itself(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    fake.how("slow");
    fake.send(cx, TurnMessage::Typed("work".into()));
    fake.wait(cx, |_| fake.prompts().len() == 1);
    fake.act(cx, |ws, _, cx| {
        ws.stop(cx);
        assert!(ws.run_stop(&fake.thread).is_some());
    });
    fake.wait(cx, |ws| fake.idle(ws));
    fake.act(cx, |ws, _, _| assert!(ws.run_stop(&fake.thread).is_none()));
}

#[gpui_kit::test]
fn a_force_stop_left_open_never_hits_a_newer_turn(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    fake.how("slow");
    fake.send(cx, TurnMessage::Typed("first".into()));
    fake.wait(cx, |_| fake.prompts().len() == 1);
    let mut old = None;
    fake.act(cx, |ws, _, cx| {
        old = running(&fake, ws);
        ws.stop(cx);
    });
    fake.wait(cx, |ws| fake.idle(ws));
    let old = old.unwrap();

    fake.how("hang");
    fake.send(cx, TurnMessage::Typed("second".into()));
    fake.wait(cx, |_| fake.prompts().len() == 2);
    fake.act(cx, |ws, _, cx| {
        let new = running(&fake, ws).expect("a second turn");
        let error = ws.force_stop(&fake.thread, Some(&old), cx).unwrap_err();
        assert_eq!(error, "A new turn started, so nothing was force stopped.");
        assert_eq!(running(&fake, ws), Some(new));
        assert!(ws.run_stop(&fake.thread).is_none());
        // Without a run it ends whatever the chat runs, Stop pressed or not.
        ws.force_stop(&fake.thread, None, cx).unwrap();
        assert!(!ws.live.contains_key(&fake.key));
    });
}
