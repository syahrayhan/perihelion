//! Kiro's Autopilot follows the chat's permissions before anything is sent.

use super::prompt_tests::Fake;
use super::*;

/// Sessions start with Autopilot on, as Kiro's do, except for `offnew`. By
/// `$0.how`: `deny` refuses to turn it off and `stuck` answers without turning
/// it off, `silent` does not answer and `back-silent` only the first time; `old` has no switch and `late` lists it once `$0.late` is there; `slow` has it off and takes until `$0.free` is there to
/// turn it on, and `mute` has it off and says nothing; `told` reports the change
/// but does not answer; `crowd` takes until `$0.free` is there and `crowd-deny`
/// then refuses the third request. What it was under each message is in
/// `$0.under`. The
/// `back` ones turn it on again under a reply, which `back` accepts off again,
/// `back-deny` refuses and `back-always` keeps undoing.
const AGENT: &str = r#"auto=on; asked=; switches=0
case $(cat "$0.how") in offnew|slow|mute) auto=off ;; esac
config() {
  sw="{\"id\":\"autopilot\",\"name\":\"Autopilot\",\"type\":\"select\",\"currentValue\":\"$auto\",\"options\":[{\"value\":\"on\",\"name\":\"Autopilot\"},{\"value\":\"off\",\"name\":\"Supervised\"}]},"
  [ "$how" = old ] && sw=
  [ "$how" = late ] && [ ! -f "$0.late" ] && sw=
  printf '[%s{"id":"mode","name":"Mode","category":"mode","type":"select","currentValue":"vibe","options":[{"value":"vibe","name":"Default"},{"value":"spec","name":"Spec"}]}]' "$sw"
}
notify() { printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"config_option_update","configOptions":%s}}}\n' "$(config)"; }
while IFS= read -r line; do
printf '%s\n' "$line" >> "$0"
how=$(cat "$0.how")
id=${line#*\"id\":}; id=${id%%[!0-9]*}
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
case "$line" in
*'"method":"initialize"'*) reply '"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}' ;;
*'"method":"session/new"'*) reply "\"result\":{\"sessionId\":\"s1\",\"configOptions\":$(config)}"
  [ "$how" = late ] && { while [ ! -f "$0.late" ]; do sleep 0.05; done; notify; } & ;;
*'"method":"session/load"'*) reply '"result":{}' ;;
*'"method":"session/set_config_option"'*'"configId":"autopilot"'*)
  value=${line#*\"value\":\"}; value=${value%%\"*}
  answer=$how; switches=$((switches+1))
  [ "$how" = back-deny ] && [ -n "$asked" ] && answer=deny
  [ "$how" = back-silent ] && [ -n "$asked" ] && answer=silent
  [ "$how$switches" = crowd-deny3 ] && answer=deny
  case $how$value in slowon|crowd*) true ;; *) false ;; esac && while [ ! -f "$0.free" ]; do [ -e "$0" ] || exit; sleep 0.02; done
  case $answer in
    silent|mute) ;;
    told) auto=$value; notify ;;
    deny) reply '"error":{"code":-32603,"message":"not now"}' ;;
    stuck) reply "\"result\":{\"configOptions\":$(config)}" ;;
    *) auto=$value; reply "\"result\":{\"configOptions\":$(config)}" ;;
  esac
  if [ -n "$asked" ]; then
    case $how in
      back) id=$asked; asked=; reply '"result":{"stopReason":"end_turn"}' ;;
      back-always) auto=on; notify ;;
    esac
  fi ;;
*'"method":"session/set_config_option"'*) reply "\"result\":{\"configOptions\":$(config)}" ;;
*'"method":"session/prompt"'*) echo "$auto" >> "$0.under"
  case $how in
    back*) asked=$id; auto=on; notify ;;
    *) reply '"result":{"stopReason":"end_turn"}' ;;
  esac ;;
esac
done"#;

fn chat(cx: &mut gpui_kit::TestAppContext, how: &str, mode: RuntimeMode) -> Fake {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how(how);
    set_mode(&fake, cx, mode);
    fake
}

fn set_mode(fake: &Fake, cx: &mut gpui_kit::TestAppContext, mode: RuntimeMode) {
    fake.act(cx, |ws, _, cx| ws.set_runtime_mode(mode, cx));
}

fn send(fake: &Fake, cx: &mut gpui_kit::TestAppContext) {
    let target = TurnTarget {
        thread_id: fake.thread.clone(),
        workdir: fake.folder.path().into(),
        model: None,
        options: Vec::new(),
    };
    let choice = fake.choice.clone();
    let message = TurnMessage::Composer(ComposerDraft {
        text: "go".to_owned(),
        ..ComposerDraft::default()
    });
    fake.act(cx, |ws, w, cx| {
        ws.agent_ix = (ws.agents.iter())
            .position(|a| a.provider == choice.provider)
            .unwrap();
        // The fake, never a real Kiro.
        assert_eq!(ws.agents[ws.agent_ix].label, "Fake");
        assert!(ws.launch_turn(target, choice, message, Vec::new(), w, cx));
    });
}

/// The Autopilot values asked for, and the methods in the order they arrived.
fn asked(fake: &Fake) -> Vec<String> {
    (fake.requests("session/set_config_option").iter())
        .filter(|line| line.contains(r#""configId":"autopilot""#))
        .map(|line| {
            let line: serde_json::Value = serde_json::from_str(line).unwrap();
            line["params"]["value"].as_str().unwrap().to_owned()
        })
        .collect()
}

fn sent(fake: &Fake, cx: &mut gpui_kit::TestAppContext, prompts: usize) {
    fake.wait(cx, |ws| fake.prompts().len() == prompts && fake.idle(ws));
}

#[gpui_kit::test]
fn a_supervised_chat_turns_autopilot_off_before_its_message(cx: &mut gpui_kit::TestAppContext) {
    let fake = chat(cx, "", RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    sent(&fake, cx, 1);
    assert_eq!(asked(&fake), ["off"]);
    let log = std::fs::read_to_string(fake.file_path("how").with_extension("")).unwrap();
    assert!(log.find(r#""configId":"autopilot""#) < log.find("session/prompt"));
    // Kiro's agents are not permission modes: none was picked for the chat.
    assert!(fake.requests("session/set_mode").is_empty());
}

#[gpui_kit::test]
fn autopilot_follows_the_mode_of_a_running_chat(cx: &mut gpui_kit::TestAppContext) {
    let fake = chat(cx, "", RuntimeMode::FullAccess);
    send(&fake, cx);
    sent(&fake, cx, 1);
    assert!(asked(&fake).is_empty());
    set_mode(&fake, cx, RuntimeMode::ApprovalRequired);
    fake.wait(cx, |_| asked(&fake) == ["off"]);
    send(&fake, cx);
    sent(&fake, cx, 2);
    set_mode(&fake, cx, RuntimeMode::FullAccess);
    fake.wait(cx, |_| asked(&fake) == ["off", "on"]);
}

#[gpui_kit::test]
fn nothing_is_sent_while_autopilot_stays_on(cx: &mut gpui_kit::TestAppContext) {
    for how in ["deny", "stuck"] {
        let fake = chat(cx, how, RuntimeMode::ApprovalRequired);
        send(&fake, cx);
        fake.wait(cx, |ws| fake.idle(ws) && !asked(&fake).is_empty());
        assert!(fake.prompts().is_empty(), "{how}");
        fake.act(cx, |ws, _, cx| {
            assert_eq!(ws.composer.read(cx).value().as_ref(), "go", "{how}");
            let notice = ws.notice.clone().unwrap_or_default();
            assert!(notice.contains("did not turn Autopilot off"), "{notice}");
        });
    }
}

/// A chat whose session has already run in Full access, now taken for a Kiro
/// one and put in Supervised. Only its name changes: the process stays the fake.
fn running_kiro(cx: &mut gpui_kit::TestAppContext, how: &str) -> Fake {
    let fake = chat(cx, how, RuntimeMode::FullAccess);
    send(&fake, cx);
    sent(&fake, cx, 1);
    fake.act(cx, |ws, _, _| {
        ws.live.get_mut(&fake.key).unwrap().provider = "kiro".into();
    });
    set_mode(&fake, cx, RuntimeMode::ApprovalRequired);
    fake
}

fn waiting(fake: &Fake, cx: &mut gpui_kit::TestAppContext) {
    fake.wait(cx, |ws| {
        (ws.live.get(&fake.key)).is_some_and(|live| live.pending_prompt.is_some())
    });
}

fn notice(fake: &Fake, cx: &mut gpui_kit::TestAppContext) -> String {
    let mut said = String::new();
    fake.act(cx, |ws, _, _| {
        said = ws.notice.clone().unwrap_or_default().into()
    });
    said
}

#[gpui_kit::test]
fn a_kiro_without_the_switch_takes_nothing_below_full_access(cx: &mut gpui_kit::TestAppContext) {
    let fake = running_kiro(cx, "old");
    send(&fake, cx);
    waiting(&fake, cx);
    assert_eq!(fake.prompts().len(), 1);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(11));
    fake.wait(cx, |ws| fake.idle(ws));
    let said = notice(&fake, cx);
    assert!(
        said.contains("Update Kiro CLI, or use Full access"),
        "{said}"
    );
    fake.act(cx, |ws, _, cx| {
        assert_eq!(ws.composer.read(cx).value().as_ref(), "go");
    });
    assert_eq!(fake.prompts().len(), 1);
}

#[gpui_kit::test]
fn a_switch_listed_after_the_session_started_is_waited_for(cx: &mut gpui_kit::TestAppContext) {
    let fake = running_kiro(cx, "late");
    send(&fake, cx);
    waiting(&fake, cx);
    assert_eq!(fake.prompts().len(), 1);
    fake.file("late");
    sent(&fake, cx, 2);
    assert_eq!(asked(&fake), ["off"]);
}

#[gpui_kit::test]
fn a_restarted_kiro_is_asked_for_autopilot_again(cx: &mut gpui_kit::TestAppContext) {
    // The session says Autopilot is off; the one brought back says nothing.
    let fake = chat(cx, "offnew", RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    sent(&fake, cx, 1);
    assert!(asked(&fake).is_empty());
    fake.how("");
    fake.act(cx, |ws, _, _| {
        ws.live.remove(&fake.key).unwrap().connection.shutdown();
    });
    send(&fake, cx);
    sent(&fake, cx, 2);
    assert_eq!(fake.requests("session/load").len(), 1);
    assert_eq!(asked(&fake), ["off"]);
}

#[gpui_kit::test]
fn autopilot_turned_on_under_a_reply_is_turned_off_again(cx: &mut gpui_kit::TestAppContext) {
    let fake = chat(cx, "back", RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    sent(&fake, cx, 1);
    assert_eq!(asked(&fake), ["off", "off"]);
    assert!(!notice(&fake, cx).contains("Autopilot"));
}

#[gpui_kit::test]
fn a_reply_stops_when_autopilot_does_not_stay_off(cx: &mut gpui_kit::TestAppContext) {
    for how in ["back-deny", "back-always"] {
        let fake = chat(cx, how, RuntimeMode::ApprovalRequired);
        send(&fake, cx);
        fake.wait(cx, |ws| {
            fake.prompts().len() == 1 && fake.idle(ws) && !ws.live.contains_key(&fake.key)
        });
        let said = notice(&fake, cx);
        assert!(said.contains("did not keep Autopilot off"), "{how}: {said}");
        assert_eq!(asked(&fake), ["off", "off"], "{how}");
    }
}

/// Runs the clock on what Kiro has yet to say.
fn time_is_up(cx: &mut gpui_kit::TestAppContext) {
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(11));
}

#[gpui_kit::test]
fn a_message_that_waits_goes_once_the_chat_has_full_access(cx: &mut gpui_kit::TestAppContext) {
    let fake = running_kiro(cx, "old");
    send(&fake, cx);
    waiting(&fake, cx);
    set_mode(&fake, cx, RuntimeMode::FullAccess);
    sent(&fake, cx, 2);
    // The clock that ran for it ends nothing.
    time_is_up(cx);
    fake.act(cx, |ws, _, _| assert!(ws.live.contains_key(&fake.key)));
}

#[gpui_kit::test]
fn silence_about_autopilot_keeps_the_message_back(cx: &mut gpui_kit::TestAppContext) {
    let fake = chat(cx, "silent", RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    fake.wait(cx, |_| asked(&fake) == ["off"]);
    waiting(&fake, cx);
    time_is_up(cx);
    fake.wait(cx, |ws| fake.idle(ws));
    assert!(fake.prompts().is_empty());
    let said = notice(&fake, cx);
    assert!(said.contains("did not turn Autopilot off"), "{said}");
    // The next one asks again, in a process with nothing left open.
    fake.act(cx, |ws, _, _| assert!(!ws.live.contains_key(&fake.key)));
    fake.how("");
    send(&fake, cx);
    sent(&fake, cx, 1);
    assert_eq!(fake.requests("session/load").len(), 1);
    assert_eq!(asked(&fake), ["off", "off"]);
}

#[gpui_kit::test]
fn a_change_reported_without_an_answer_lets_the_message_go(cx: &mut gpui_kit::TestAppContext) {
    let fake = chat(cx, "told", RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    sent(&fake, cx, 1);
    assert_eq!(under(&fake), ["off"]);
}

#[gpui_kit::test]
fn an_old_answer_does_not_stand_for_a_newer_request(cx: &mut gpui_kit::TestAppContext) {
    for how in ["crowd", "crowd-deny"] {
        let fake = chat(cx, how, RuntimeMode::ApprovalRequired);
        send(&fake, cx);
        fake.wait(cx, |ws| {
            ws.live.contains_key(&fake.key) && asked(&fake) == ["off"]
        });
        set_mode(&fake, cx, RuntimeMode::FullAccess);
        set_mode(&fake, cx, RuntimeMode::ApprovalRequired);
        fake.file("free");
        fake.wait(cx, |ws| fake.idle(ws) && asked(&fake).len() == 3);
        assert_eq!(asked(&fake), ["off", "on", "off"], "{how}");
        let taken: &[&str] = if how == "crowd" { &["off"] } else { &[] };
        assert_eq!(under(&fake), taken, "{how}");
        let refused = notice(&fake, cx).contains("did not turn Autopilot off");
        assert_eq!(refused, how == "crowd-deny");
    }
}

#[gpui_kit::test]
fn silence_about_autopilot_stops_the_reply(cx: &mut gpui_kit::TestAppContext) {
    let fake = chat(cx, "back-silent", RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    fake.wait(cx, |_| asked(&fake) == ["off", "off"]);
    time_is_up(cx);
    fake.wait(cx, |ws| fake.idle(ws) && !ws.live.contains_key(&fake.key));
    let said = notice(&fake, cx);
    assert!(said.contains("did not keep Autopilot off"), "{said}");
}

#[gpui_kit::test]
fn a_reply_put_in_supervised_stops_when_autopilot_stays_on(cx: &mut gpui_kit::TestAppContext) {
    // The reply runs on until Autopilot is off, which no one says.
    let fake = chat(cx, "back-silent", RuntimeMode::FullAccess);
    send(&fake, cx);
    fake.wait(cx, |_| fake.prompts().len() == 1);
    set_mode(&fake, cx, RuntimeMode::ApprovalRequired);
    fake.wait(cx, |_| asked(&fake) == ["off"]);
    time_is_up(cx);
    fake.wait(cx, |ws| fake.idle(ws) && !ws.live.contains_key(&fake.key));
}

#[gpui_kit::test]
fn a_new_session_has_its_own_time_to_list_the_switch(cx: &mut gpui_kit::TestAppContext) {
    let fake = running_kiro(cx, "old");
    send(&fake, cx);
    waiting(&fake, cx);
    time_is_up(cx);
    fake.wait(cx, |ws| fake.idle(ws));
    fake.act(cx, |ws, _, _| {
        let live = ws.live.get_mut(&fake.key).unwrap();
        live.mode.new_session();
    });
    send(&fake, cx);
    waiting(&fake, cx);
    assert!(!notice(&fake, cx).contains("Update Kiro CLI"));
}

/// How Autopilot stood as each message arrived.
fn under(fake: &Fake) -> Vec<String> {
    let log = std::fs::read_to_string(fake.file_path("under")).unwrap_or_default();
    log.lines().map(str::to_owned).collect()
}

#[gpui_kit::test]
fn a_waiting_message_outlasts_autopilot_being_turned_on(cx: &mut gpui_kit::TestAppContext) {
    let fake = chat(cx, "slow", RuntimeMode::FullAccess);
    send(&fake, cx);
    fake.wait(cx, |_| asked(&fake) == ["on"]);
    set_mode(&fake, cx, RuntimeMode::ApprovalRequired);
    waiting(&fake, cx);
    fake.file("free");
    sent(&fake, cx, 1);
    assert_eq!(under(&fake), ["off"]);
    assert_eq!(asked(&fake), ["on", "off"]);
}

#[gpui_kit::test]
fn there_and_back_again_leaves_autopilot_off(cx: &mut gpui_kit::TestAppContext) {
    let fake = chat(cx, "slow", RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    sent(&fake, cx, 1);
    set_mode(&fake, cx, RuntimeMode::FullAccess);
    set_mode(&fake, cx, RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    waiting(&fake, cx);
    fake.file("free");
    sent(&fake, cx, 2);
    assert_eq!(under(&fake), ["off", "off"]);
    assert_eq!(asked(&fake), ["on", "off"]);
}

#[gpui_kit::test]
fn silence_leaves_autopilot_unknown(cx: &mut gpui_kit::TestAppContext) {
    let fake = chat(cx, "mute", RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    sent(&fake, cx, 1);
    set_mode(&fake, cx, RuntimeMode::FullAccess);
    set_mode(&fake, cx, RuntimeMode::ApprovalRequired);
    fake.wait(cx, |_| asked(&fake) == ["on", "off"]);
    time_is_up(cx);
    // It last reported "off", before both requests. Asked again, not refused.
    send(&fake, cx);
    fake.wait(cx, |_| asked(&fake) == ["on", "off", "off"]);
    waiting(&fake, cx);
    time_is_up(cx);
    fake.wait(cx, |ws| fake.idle(ws));
    assert_eq!(fake.prompts().len(), 1);
}

#[gpui_kit::test]
fn nothing_settles_while_autopilot_may_still_come_on(cx: &mut gpui_kit::TestAppContext) {
    let fake = chat(cx, "mute", RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    sent(&fake, cx, 1);
    set_mode(&fake, cx, RuntimeMode::FullAccess);
    set_mode(&fake, cx, RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    waiting(&fake, cx);
    // An update for another reason, then the answer to the second request only.
    fake.act(cx, |ws, _, cx| {
        let live = &ws.live[&fake.key];
        let generation = live.generation;
        let update = AgentEvent::ConfigOptionsUpdated {
            session_id: "s1".into(),
            config_options: live.session_config.clone().unwrap().config_options,
        };
        let answer = AgentEvent::ConfigOptionAnswered {
            session_id: "s1".into(),
            config_id: "autopilot".into(),
            value: "off".into(),
            ok: true,
        };
        for event in [update, answer] {
            ws.on_agent_event(&fake.key, generation, event, cx);
            assert!(ws.live[&fake.key].pending_prompt.is_some());
        }
    });
    time_is_up(cx);
    fake.wait(cx, |ws| fake.idle(ws) && !ws.live.contains_key(&fake.key));
    assert_eq!(asked(&fake), ["on", "off"]);
    assert_eq!(fake.prompts().len(), 1);
}

#[gpui_kit::test]
fn an_answer_of_an_earlier_session_settles_nothing(cx: &mut gpui_kit::TestAppContext) {
    let fake = chat(cx, "silent", RuntimeMode::ApprovalRequired);
    send(&fake, cx);
    fake.wait(cx, |_| asked(&fake) == ["off"]);
    let answer = AgentEvent::ConfigOptionAnswered {
        session_id: "s0".into(),
        config_id: "autopilot".into(),
        value: "off".into(),
        ok: true,
    };
    fake.act(cx, |ws, _, cx| {
        let generation = ws.live[&fake.key].generation;
        ws.on_agent_event(&fake.key, generation, answer, cx);
        assert!(ws.live[&fake.key].pending_prompt.is_some());
    });
}
