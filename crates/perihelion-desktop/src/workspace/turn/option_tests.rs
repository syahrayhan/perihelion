//! The chat's picks reach a new session in the order that decides what it
//! offers: backend, model, then the rest.

use super::prompt_tests::Fake;
use super::send_tests::commit;
use super::*;
use crate::workspace::multi_model::ModelPick;
use perihelion_engine::WorkspaceChoice;
use std::time::Duration;

/// An agent whose model and speed options depend on the backend and the model,
/// with a plan mode. The first word of `$0.how` is the model its session starts
/// on; the rest say how it misbehaves: `refuse` plan mode, `deny` a backend,
/// list `nobackend`, refuse a model or `fast` (`nomodel`, `nofast`), take the model by `session/set_model` only (`plain`), or
/// leave a pick unanswered (`mute`), or bring a session back without listing
/// options (`bare`). `$0.hold` holds the answer to a pick back and `$0.wait`
/// the new session.
pub(super) const AGENT: &str = r#"backend=a; model=; fast=off
ch() { printf '{"value":"%s","name":"%s"}' "$1" "$1"; }
opt() { printf '{"id":"%s","name":"%s","type":"select","currentValue":"%s","options":[%s]}' "$1" "$1" "$2" "$3"; }
config() {
  models="$(ch m1),$(ch m2)"; [ $backend = b ] && models="$(ch b1),$(ch b2)"
  list=$(opt effort high "$(ch high)")
  case $how in *nobackend*) ;; *) list="$list,$(opt provider $backend "$(ch a),$(ch b)")" ;; esac
  case $how in *plain*) ;; *) list="$list,$(opt model $model "$models")" ;; esac
  case $model in m2|b1|b2) list="$list,$(opt fast $fast "$(ch off),$(ch on)")" ;; esac
  case $how in *modeopt*) list="$list,{\"id\":\"mode\",\"name\":\"Mode\",\"category\":\"mode\",\"type\":\"select\",\"currentValue\":\"ask\",\"options\":[$(ch ask),$(ch bypass)]}" ;; esac
  printf '[%s]' "$list"
}
modes='{"currentModeId":"default","availableModes":[{"id":"default","name":"Default"},{"id":"plan","name":"Plan"}]}'
while IFS= read -r line; do
printf '%s\n' "$line" >> "$0"
how=$(cat "$0.how")
[ -z "$model" ] && model=${how%% *}
id=${line#*\"id\":}; id=${id%%[!0-9]*}
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
error() { reply '"error":{"code":-32603,"message":"not now"}'; }
case "$line" in
*'"method":"initialize"'*) reply '"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}' ;;
*'"method":"session/load"'*) case $how in
    *bare*) reply "\"result\":{\"modes\":$modes}" ;;
    *) reply "\"result\":{\"modes\":$modes,\"configOptions\":$(config)}" ;;
  esac ;;
*'"method":"session/new"'*) while [ -f "$0.wait" ]; do sleep 0.02; done
  reply "\"result\":{\"sessionId\":\"s1\",\"modes\":$modes,\"configOptions\":$(config)}" ;;
*'"method":"session/set_mode"'*) case $how in *refuse*) error ;; *) reply '"result":{}' ;; esac ;;
*'"method":"session/set_config_option"'*|*'"method":"session/set_model"'*)
  while [ -f "$0.hold" ]; do sleep 0.02; done
  value=${line#*\"value\":\"}; value=${value%%\"*}
  case "$line" in
    *'"modelId":"'*) model=${line#*\"modelId\":\"}; model=${model%%\"*} ;;
    *'"configId":"provider"'*) case "$how $value" in *deny*b) ;; *) backend=$value; [ $value = b ] && model=b1 ;; esac ;;
    *'"configId":"model"'*) case $how in *nomodel*) ;; *) model=$value ;; esac ;;
    *'"configId":"fast"'*) case $how in *nofast*) ;; *) fast=$value ;; esac ;;
  esac
  case "$how $line" in
    *mute*) ;;
    *deny*'"configId":"provider"'*'"value":"b"'*|*nomodel*'"configId":"model"'*) error ;;
    *nofast*'"configId":"fast"'*) error ;;
    *) reply "\"result\":{\"configOptions\":$(config)}" ;;
  esac ;;
*'"method":"session/prompt"'*) reply '"result":{"stopReason":"end_turn"}' ;;
esac
done"#;

fn launch(
    fake: &Fake,
    cx: &mut gpui_kit::TestAppContext,
    mode: InteractionMode,
    model: &str,
    options: &[(&str, &str)],
    text: &str,
) {
    let target = TurnTarget {
        thread_id: fake.thread.clone(),
        workdir: fake.folder.path().into(),
        model: Some(model.into()),
        options: options
            .iter()
            .map(|(id, value)| (id.to_string(), value.to_string()))
            .collect(),
    };
    let choice = fake.choice.clone();
    let message = TurnMessage::Composer(ComposerDraft {
        text: text.to_owned(),
        ..ComposerDraft::default()
    });
    fake.act(cx, |ws, w, cx| {
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == choice.provider)
            .unwrap();
        ws.interaction_mode = mode;
        assert!(ws.launch_turn(target, choice, message, Vec::new(), w, cx));
    });
}

/// What was set, in order.
fn picked(fake: &Fake) -> Vec<String> {
    let log = [
        fake.requests("session/set_config_option"),
        fake.requests("session/set_model"),
    ];
    let mut lines: Vec<serde_json::Value> = log
        .concat()
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    lines.sort_by_key(|line| line["id"].as_u64());
    lines
        .iter()
        .map(|line| {
            let text = |name: &str| line["params"][name].as_str();
            match text("modelId") {
                Some(model) => format!("set_model={model}"),
                None => format!("{}={}", text("configId").unwrap(), text("value").unwrap()),
            }
        })
        .collect()
}

/// The message never went and is back in the composer, the notice says why
/// and the session is gone. `before` prompts had gone already.
fn assert_withheld(
    fake: &Fake,
    cx: &mut gpui_kit::TestAppContext,
    before: usize,
    text: &str,
    why: &str,
) {
    assert_eq!(fake.prompts().len(), before);
    fake.act(cx, |ws, _, cx| {
        assert!(!ws.live.contains_key(&fake.key));
        assert_eq!(ws.composer.read(cx).value().as_ref(), text);
        let notice = ws.notice.clone().unwrap_or_default();
        assert!(notice.contains(why), "{notice}");
    });
}

/// Sends one message of a chat with these picks and returns what was set, in
/// order, before the prompt.
fn sent(
    cx: &mut gpui_kit::TestAppContext,
    starts_on: &str,
    model: &str,
    options: &[(&str, &str)],
) -> (Fake, Vec<String>) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how(starts_on);
    launch(&fake, cx, InteractionMode::Default, model, options, "go");
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    let set = picked(&fake);
    (fake, set)
}

/// Sends a second message with what the composer holds.
fn next(fake: &Fake, cx: &mut gpui_kit::TestAppContext) {
    cx.update_window(fake.frame, |_, w, app| {
        fake.workspace.update(app, |ws, cx| {
            let message = TurnMessage::from("next".to_owned());
            assert!(ws.start_turn(message, Vec::new(), w, cx));
        });
    })
    .unwrap();
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
}

#[gpui_kit::test]
fn a_pick_the_chosen_model_offers_is_sent_after_the_model(cx: &mut gpui_kit::TestAppContext) {
    let (_fake, set) = sent(cx, "m1", "m2", &[("fast", "on")]);
    assert_eq!(set, ["model=m2", "fast=on"]);
}

#[gpui_kit::test]
fn a_pick_the_chosen_model_lacks_is_not_sent(cx: &mut gpui_kit::TestAppContext) {
    let (_fake, set) = sent(cx, "m2", "m1", &[("fast", "on")]);
    assert_eq!(set, ["model=m1"]);
}

/// A mode saved as an option, by any route, must not override the chat's runtime mode.
#[gpui_kit::test]
fn a_saved_mode_option_is_never_sent(cx: &mut gpui_kit::TestAppContext) {
    let (_fake, set) = sent(
        cx,
        "m1 modeopt",
        "m2",
        &[("mode", "bypass"), ("fast", "on")],
    );
    assert_eq!(set, ["model=m2", "fast=on"]);
}

/// The options the user declared for a model stand in for the agent's, and a
/// value it doesn't list is still sent.
#[gpui_kit::test]
fn a_declared_option_of_a_custom_model_is_offered_and_sent(cx: &mut gpui_kit::TestAppContext) {
    use perihelion_engine::{ModelChoice, ModelOption};
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    let choice = |value: &str| ModelChoice {
        value: value.into(),
        label: value.into(),
    };
    let option = ModelOption {
        id: "effort".into(),
        label: "Depth".into(),
        choices: vec![choice("low"), choice("ultra")],
        default: Some("ultra".into()),
    };
    let scope = fake.choice.provider_scope();
    fake.act(cx, |ws, _, _| {
        let saved = ws.engine.set_instance(&scope, |i| {
            i.model_options.insert("m2".into(), vec![option]);
        });
        ws.settings = saved.unwrap();
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.selected_model = Some("m2".into());
        let shown = ws.option_specs();
        assert_eq!(shown.len(), 1);
        assert_eq!(
            (shown[0].label.as_str(), shown[0].current.as_str()),
            ("Depth", "ultra")
        );
    });
    launch(&fake, cx, InteractionMode::Default, "m2", &[], "go");
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    assert_eq!(picked(&fake), ["model=m2", "effort=ultra"]);
}

#[gpui_kit::test]
fn the_backend_goes_first_and_decides_the_rest(cx: &mut gpui_kit::TestAppContext) {
    let (fake, set) = sent(cx, "m1", "b1", &[("fast", "on"), ("provider", "b")]);
    assert_eq!(set, ["provider=b", "fast=on"]);
    // A pick the agent doesn't offer shows as the agent's own value.
    fake.act(cx, |ws, _, _| {
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.selected_options.insert("fast".into(), "turbo".into());
        let shown = ws.option_specs().into_iter().find(|s| s.id == "fast");
        assert_eq!(shown.unwrap().current, "on");
    });
}

#[gpui_kit::test]
fn a_plan_mode_refused_while_the_picks_are_out_gives_the_command_back(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1 refuse");
    launch(&fake, cx, InteractionMode::Plan, "m2", &[], "/deploy now");
    fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
    assert_eq!(fake.prompts().len(), 0);
    fake.act(cx, |ws, _, cx| {
        assert_eq!(ws.composer.read(cx).value().as_ref(), "/deploy now");
        let notice = ws.notice.clone().unwrap();
        assert!(notice.contains("plan mode"), "{notice}");
    });
}

#[gpui_kit::test]
fn a_backend_that_is_gone_or_refused_withholds_the_message(cx: &mut gpui_kit::TestAppContext) {
    for (how, backend, why) in [
        ("m1", "z", "\u{201c}z\u{201d} is no longer offered"),
        ("m1 deny", "b", "did not switch to the backend"),
    ] {
        let fake = Fake::with_agent(cx, AGENT);
        fake.how(how);
        launch(
            &fake,
            cx,
            InteractionMode::Default,
            "m2",
            &[("provider", backend)],
            "go",
        );
        fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
        assert_withheld(&fake, cx, 0, "go", why);
    }
}

#[gpui_kit::test]
fn a_backend_pick_an_agent_without_backends_cannot_take_is_dropped_once_said(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1 nobackend");
    fake.act(cx, |ws, _, _| {
        ws.selected_options.insert("provider".into(), "z".into());
    });
    launch(
        &fake,
        cx,
        InteractionMode::Default,
        "m1",
        &[("provider", "z")],
        "go",
    );
    fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
    assert_withheld(&fake, cx, 0, "go", "lists no backends now");
    fake.act(cx, |ws, _, _| {
        assert!(!ws.selected_options.contains_key("provider"));
    });
}

#[gpui_kit::test]
fn picks_made_while_an_answer_is_out_go_with_the_next_message(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    let hold = fake.hold();
    let options = [("provider", "b"), ("fast", "off")];
    launch(&fake, cx, InteractionMode::Default, "b1", &options, "go");
    fake.wait(cx, |_| picked(&fake).len() == 1);
    fake.act(cx, |ws, _, cx| {
        ws.select_model("b2".into(), cx);
        ws.select_option("fast".into(), "on".into(), cx);
    });
    std::fs::remove_file(hold).unwrap();
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    // The message went with what it was sent with.
    assert_eq!(picked(&fake), ["provider=b", "fast=off"]);
    next(&fake, cx);
    let set = picked(&fake);
    assert!(set[2..].contains(&"model=b2".to_owned()), "{set:?}");
    assert!(set[2..].contains(&"fast=on".to_owned()), "{set:?}");
}

#[gpui_kit::test]
fn a_model_without_a_config_option_is_waited_for(cx: &mut gpui_kit::TestAppContext) {
    let (_fake, set) = sent(cx, "m1 plain", "m2", &[("fast", "on")]);
    assert_eq!(set, ["set_model=m2", "fast=on"]);
}

#[gpui_kit::test]
fn a_pick_that_is_never_answered_ends_the_turn(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1 mute");
    launch(&fake, cx, InteractionMode::Default, "m2", &[], "go");
    fake.wait(cx, |_| picked(&fake).len() == 1);
    // An answer for another session is not this one's.
    fake.act(cx, |ws, _, cx| {
        let answer = AgentEvent::ConfigOptionAnswered {
            session_id: "other".into(),
            config_id: "model".into(),
            value: "m2".into(),
            ok: true,
        };
        let generation = ws.live[&fake.key].generation;
        ws.on_agent_event(&fake.key, generation, answer, cx);
        // Nor is the answer to another value of the same option.
        let answer = AgentEvent::ConfigOptionAnswered {
            session_id: "s1".into(),
            config_id: "model".into(),
            value: "m1".into(),
            ok: true,
        };
        ws.on_agent_event(&fake.key, generation, answer, cx);
    });
    assert_eq!(fake.prompts().len(), 0);
    cx.executor().advance_clock(Duration::from_secs(31));
    fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
    assert_withheld(&fake, cx, 0, "go", "did not answer");
}

#[gpui_kit::test]
fn stop_while_a_pick_is_out_lets_the_next_message_go(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1 mute");
    launch(&fake, cx, InteractionMode::Default, "m2", &[], "go");
    fake.wait(cx, |_| picked(&fake).len() == 1);
    fake.act(cx, |ws, _, cx| ws.stop_turn(cx));
    fake.wait(cx, |ws| fake.idle(ws));
    assert_eq!(fake.prompts().len(), 0);
    fake.how("m1");
    launch(&fake, cx, InteractionMode::Default, "m2", &[], "again");
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
}

/// The agent stops, so that the next message brings its session back.
fn end_agent(fake: &Fake, cx: &mut gpui_kit::TestAppContext) {
    fake.act(cx, |ws, _, _| {
        ws.live.remove(&fake.key).unwrap().connection.shutdown();
    });
}

#[gpui_kit::test]
fn a_pick_made_while_the_session_opens_goes_with_the_next_message(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    let wait = fake.file("wait");
    launch(
        &fake,
        cx,
        InteractionMode::Default,
        "m1",
        &[("provider", "a")],
        "go",
    );
    fake.wait(cx, |_| fake.requests("session/new").len() == 1);
    fake.act(cx, |ws, _, cx| {
        ws.select_option("provider".into(), "b".into(), cx);
        ws.select_model("b2".into(), cx);
    });
    std::fs::remove_file(wait).unwrap();
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    assert_eq!(picked(&fake), ["provider=a"]);
    next(&fake, cx);
    assert_eq!(picked(&fake)[1..], ["provider=b", "model=b2"]);
}

#[gpui_kit::test]
fn a_pick_made_while_the_turn_is_planned_is_the_one_sent(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    fake.act(cx, |ws, w, cx| {
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        let target = TurnTarget {
            thread_id: fake.thread.clone(),
            workdir: fake.folder.path().into(),
            model: Some("m1".into()),
            options: vec![("provider".into(), "a".into())],
        };
        let message = TurnMessage::from("go".to_owned());
        assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
        ws.select_option("provider".into(), "b".into(), cx);
        ws.select_model("b2".into(), cx);
    });
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    assert_eq!(picked(&fake), ["provider=b", "model=b2"]);
}

#[gpui_kit::test]
fn a_restored_session_whose_backend_is_gone_gives_the_message_back(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (fake, _) = sent(cx, "m1", "m1", &[("provider", "a")]);
    end_agent(&fake, cx);
    launch(
        &fake,
        cx,
        InteractionMode::Default,
        "m1",
        &[("provider", "z")],
        "second",
    );
    fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
    assert_eq!(fake.requests("session/load").len(), 1);
    assert_eq!(fake.prompts().len(), 1);
    fake.act(cx, |ws, _, cx| {
        assert!(!ws.live.contains_key(&fake.key));
        assert_eq!(ws.composer.read(cx).value().as_ref(), "second");
    });
}

#[gpui_kit::test]
fn a_restored_session_that_lists_nothing_is_judged_by_what_it_last_listed(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (fake, _) = sent(cx, "m1", "b1", &[("provider", "b")]);
    end_agent(&fake, cx);
    fake.how("m1 bare");
    let picks = [("provider", "b")];
    launch(&fake, cx, InteractionMode::Default, "b1", &picks, "second");
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert_eq!(picked(&fake), ["provider=b", "provider=b"]);
    end_agent(&fake, cx);
    let picks = [("provider", "z")];
    launch(&fake, cx, InteractionMode::Default, "b1", &picks, "third");
    fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
    assert_eq!(fake.prompts().len(), 2);
    fake.act(cx, |ws, _, _| {
        let notice = ws.notice.clone().unwrap();
        assert!(notice.contains("Pick another"), "{notice}");
    });
}

/// A chat that already ran picks what its agent refuses, and sends the next
/// message with it: after the refusal was said, and `at_once` as well.
fn refused_between_turns(
    cx: &mut gpui_kit::TestAppContext,
    how: &str,
    started: (&str, &str, &str),
    picked: (&str, &str, &str),
    why: &str,
    at_once: &[bool],
) {
    for &at_once in at_once {
        let fake = Fake::with_agent(cx, AGENT);
        fake.how(how);
        let (model, id, value) = started;
        launch(
            &fake,
            cx,
            InteractionMode::Default,
            model,
            &[(id, value)],
            "go",
        );
        fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
        let (model, id, value) = picked;
        let pick = |ws: &mut Workspace, cx: &mut Context<Workspace>| {
            if model == started.0 {
                ws.select_option(id.into(), value.into(), cx);
            } else {
                ws.select_model(model.into(), cx);
            }
        };
        let send = |cx: &mut gpui_kit::TestAppContext, text| {
            launch(
                &fake,
                cx,
                InteractionMode::Default,
                model,
                &[(id, value)],
                text,
            );
        };
        if at_once {
            fake.act(cx, |ws, w, cx| {
                pick(ws, cx);
                let target = TurnTarget {
                    thread_id: fake.thread.clone(),
                    workdir: fake.folder.path().into(),
                    model: Some(model.into()),
                    options: vec![(id.into(), value.into())],
                };
                let message = TurnMessage::Composer(ComposerDraft {
                    text: "second".to_owned(),
                    ..ComposerDraft::default()
                });
                assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
            });
        } else {
            fake.act(cx, |ws, _, cx| pick(ws, cx));
            fake.wait(cx, |ws| ws.notice.is_some());
            send(cx, "second");
        }
        fake.wait(cx, |ws| fake.idle(ws) && !ws.live.contains_key(&fake.key));
        assert_withheld(&fake, cx, 1, "second", why);
        // The session is brought back and asked again: still no.
        send(cx, "third");
        fake.wait(cx, |ws| fake.idle(ws) && !ws.live.contains_key(&fake.key));
        assert_eq!(fake.prompts().len(), 1);
        // With what it had before, the message goes.
        let (model, id, value) = started;
        launch(
            &fake,
            cx,
            InteractionMode::Default,
            model,
            &[(id, value)],
            "fourth",
        );
        fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    }
}

#[gpui_kit::test]
fn a_backend_refused_between_turns_takes_no_message_to_the_old_one(
    cx: &mut gpui_kit::TestAppContext,
) {
    refused_between_turns(
        cx,
        "m1 deny",
        ("m1", "provider", "a"),
        ("m1", "provider", "b"),
        "did not switch to the backend",
        &[false, true],
    );
}

#[gpui_kit::test]
fn a_model_refused_between_turns_takes_no_message_to_the_old_one(
    cx: &mut gpui_kit::TestAppContext,
) {
    refused_between_turns(
        cx,
        "m1 nomodel",
        ("m1", "effort", "high"),
        ("m2", "effort", "high"),
        "did not switch to \u{201c}m2\u{201d}",
        // Another model is another session: nothing to ask the old one.
        &[false],
    );
}

#[gpui_kit::test]
fn an_option_refused_between_turns_takes_no_message_to_the_old_one(
    cx: &mut gpui_kit::TestAppContext,
) {
    refused_between_turns(
        cx,
        "m2 nofast",
        ("m2", "fast", "off"),
        ("m2", "fast", "on"),
        "did not switch to \u{201c}on\u{201d}",
        &[false, true],
    );
}

#[gpui_kit::test]
fn a_pick_taken_back_while_it_is_refused_lets_the_message_go(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m2 nofast");
    let off = [("fast", "off")];
    launch(&fake, cx, InteractionMode::Default, "m2", &off, "go");
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    fake.act(cx, |ws, _, cx| {
        ws.select_option("fast".into(), "on".into(), cx)
    });
    fake.wait(cx, |ws| ws.notice.is_some());
    fake.act(cx, |ws, w, cx| {
        let target = TurnTarget {
            thread_id: fake.thread.clone(),
            workdir: fake.folder.path().into(),
            model: Some("m2".into()),
            options: vec![("fast".into(), "on".into())],
        };
        let message = TurnMessage::from("second".to_owned());
        assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
        assert_eq!(fake.prompts().len(), 1, "the answer is waited for");
        ws.select_option("fast".into(), "off".into(), cx);
    });
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
}

#[gpui_kit::test]
fn a_model_picked_while_the_worktree_is_made_is_the_one_sent(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    commit(fake.folder.path());
    let mut thread = None;
    fake.act(cx, |ws, w, cx| {
        let project = ws.projects[0].project.id.clone();
        let made = ws
            .engine
            .create_unstarted_thread(&project, "New chat", Isolation::Worktree, false, None)
            .unwrap();
        let choice = WorkspaceChoice::NewWorktree {
            base: None,
            from_origin: false,
        };
        ws.engine
            .set_workspace_choice(&made.id, choice, &[])
            .unwrap();
        ws.reload_projects();
        ws.open_thread(&made.id, w, cx);
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        let target = TurnTarget {
            thread_id: made.id.clone(),
            workdir: fake.folder.path().into(),
            model: Some("m1".into()),
            options: Vec::new(),
        };
        let message = TurnMessage::from("go".to_owned());
        assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
        assert!(ws.strip.making.contains_key(&made.id));
        ws.select_model("m2".into(), cx);
        thread = Some(made.id);
    });
    let thread = thread.unwrap();
    fake.wait(cx, |ws| {
        fake.prompts().len() == 1
            && ws.preparing.is_empty()
            && !ws.strip.making.contains_key(&thread)
    });
    assert_eq!(picked(&fake), ["model=m2"]);
}

#[gpui_kit::test]
fn a_model_picked_while_several_chats_are_made_is_the_one_sent(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    commit(fake.folder.path());
    fake.act(cx, |ws, _, _| {
        ws.reload_agents();
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.open.as_mut().unwrap().repository = Some(true);
        let picks = ["m1", "default"].map(|model| ModelPick {
            scope: fake.choice.provider_scope(),
            model: model.into(),
            label: model.into(),
        });
        ws.multi_models.insert(fake.thread.clone(), picks.into());
    });
    // Not `act`, which would let every chat be made at once.
    cx.update_window(fake.frame, |_, w, app| {
        fake.workspace.update(app, |ws, cx| {
            let draft = ComposerDraft {
                text: "go".to_owned(),
                ..ComposerDraft::default()
            };
            ws.send_to_models(None, draft, w, cx);
        });
    })
    .unwrap();
    // The first chat is there, the second not yet.
    let made = |ws: &Workspace| ws.preparing.iter().find(|id| **id != fake.thread).cloned();
    let first = loop {
        if let Some(id) = fake.workspace.read_with(cx, |ws, _| made(ws)) {
            break id;
        }
        assert!(cx.executor().tick(), "no chat was made");
    };
    fake.act(cx, |ws, w, cx| {
        ws.reload_projects();
        ws.open_thread(&first, w, cx);
        assert_eq!(ws.selected_model.as_deref(), Some("m1"));
        ws.select_model("m2".into(), cx);
    });
    fake.wait(cx, |ws| {
        fake.prompts().len() == 2 && ws.preparing.is_empty()
    });
    assert_eq!(picked(&fake), ["model=m2"]);
}

#[gpui_kit::test]
fn a_pick_still_on_its_way_is_waited_for_and_then_the_message_goes(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (fake, _) = sent(cx, "m2", "m2", &[("fast", "off")]);
    let hold = fake.hold();
    cx.update_window(fake.frame, |_, w, app| {
        fake.workspace.update(app, |ws, cx| {
            ws.select_option("fast".into(), "on".into(), cx);
            let target = TurnTarget {
                thread_id: fake.thread.clone(),
                workdir: fake.folder.path().into(),
                model: Some("m2".into()),
                options: vec![("fast".into(), "on".into())],
            };
            let message = TurnMessage::from("second".to_owned());
            assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
        });
    })
    .unwrap();
    fake.wait(cx, |ws| {
        !ws.preparing.contains(&fake.thread) && ws.live[&fake.key].pending_prompt.is_some()
    });
    assert_eq!(fake.prompts().len(), 1);
    std::fs::remove_file(hold).unwrap();
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert_eq!(fake.requests("session/new").len(), 1);
}

#[gpui_kit::test]
fn a_model_the_session_never_took_takes_no_second_message(cx: &mut gpui_kit::TestAppContext) {
    // The first goes as before, with the agent's refusal said.
    let (fake, _) = sent(cx, "m1 nomodel", "m2", &[]);
    launch(&fake, cx, InteractionMode::Default, "m2", &[], "second");
    fake.wait(cx, |ws| fake.idle(ws) && !ws.live.contains_key(&fake.key));
    assert_withheld(
        &fake,
        cx,
        1,
        "second",
        "did not switch to \u{201c}m2\u{201d}",
    );
}

/// A project action the first message of a new worktree waits for.
fn waits_for(ws: &mut Workspace) {
    ws.settings = ws
        .engine
        .update_settings(|s| {
            s.recover_composer_drafts = true;
            s.project_actions = vec![perihelion_engine::ProjectAction {
                id: "up".into(),
                name: "Up".into(),
                command: "sleep 60".into(),
                run_on_worktree_create: true,
                run_async: false,
                ..Default::default()
            }];
        })
        .unwrap();
}

/// Lets the shells and the timers of a waiting message run until `done`.
fn advance(fake: &Fake, cx: &mut gpui_kit::TestAppContext, done: impl Fn(&Workspace) -> bool) {
    let started = std::time::Instant::now();
    loop {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        if fake.workspace.read_with(cx, |ws, _| done(ws)) {
            return;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_new_worktrees_action_leaves_the_checkout_and_the_keys_and_stop_ends_the_wait(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    commit(fake.folder.path());
    let mut thread = None;
    fake.act(cx, |ws, w, cx| {
        waits_for(ws);
        let project = ws.projects[0].project.id.clone();
        let made = ws
            .engine
            .create_unstarted_thread(&project, "New chat", Isolation::Worktree, false, None)
            .unwrap();
        let choice = WorkspaceChoice::NewWorktree {
            base: None,
            from_origin: false,
        };
        ws.engine
            .set_workspace_choice(&made.id, choice, &[])
            .unwrap();
        ws.reload_projects();
        ws.open_thread(&made.id, w, cx);
        ws.composer.update(cx, |input, cx| input.focus(w, cx));
        let target = TurnTarget {
            thread_id: made.id.clone(),
            workdir: fake.folder.path().into(),
            model: Some("m1".into()),
            options: Vec::new(),
        };
        let message = TurnMessage::from("go".to_owned());
        assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
        thread = Some(made.id);
    });
    let thread = thread.unwrap();
    advance(&fake, cx, |ws| {
        ws.actions.waiting.contains_key(&thread) && !ws.terminals.is_empty()
    });
    fake.act(cx, |ws, w, cx| {
        // Only the new worktree is busy, and the message box keeps the keys.
        assert!(ws.git_busy.read(cx).is_empty());
        assert!(ws.composer.focus_handle(cx).is_focused(w));
        assert!(ws.making_open() && ws.unsent_warning("quit").is_some());
        ws.stop(cx);
    });
    advance(&fake, cx, |ws| {
        ws.actions.waiting.is_empty() && ws.preparing.is_empty()
    });
    assert!(fake.prompts().is_empty());
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_message_to_several_models_is_kept_until_their_worktree_actions_end(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    commit(fake.folder.path());
    let source = fake.thread.clone();
    fake.act(cx, |ws, w, cx| {
        waits_for(ws);
        ws.reload_agents();
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.open.as_mut().unwrap().repository = Some(true);
        let picks = ["m1", "default"].map(|model| ModelPick {
            scope: fake.choice.provider_scope(),
            model: model.into(),
            label: model.into(),
        });
        ws.multi_models.insert(fake.thread.clone(), picks.into());
        ws.composer
            .update(cx, |input, cx| input.set_value("go", w, cx));
        let draft = ws.current_draft(cx);
        ws.send_to_models(None, draft, w, cx);
    });
    let kept = |ws: &Workspace| ws.engine.store().saved_composer_draft(&source).unwrap();
    advance(&fake, cx, |ws| {
        ws.actions.waiting.len() == 2 && !ws.preparing.contains(&source)
    });
    fake.act(cx, |ws, _, _| {
        assert_eq!(kept(ws).map(|draft| draft.text).as_deref(), Some("go"));
        assert!(
            ws.unsent_warning("quit")
                .unwrap()
                .contains("project action")
        );
    });
    // Closing their terminals lets them go.
    fake.act(cx, |ws, w, cx| {
        let tabs: Vec<_> = (ws.terminals.values().flatten())
            .map(|tab| tab.entity_id())
            .collect();
        for tab in tabs {
            ws.close_action_tab(tab, w, cx);
        }
    });
    advance(&fake, cx, |ws| {
        ws.actions.waiting.is_empty() && fake.prompts().len() == 2
    });
    fake.act(cx, |ws, _, _| {
        assert!(kept(ws).is_none());
        assert!(ws.unsent_warning("quit").is_none());
    });
}

/// [`AGENT`] with two efforts, whose turns go on while `$0.how` says `hang`.
fn working_agent() -> String {
    AGENT
        .replace(r#""$(ch high)")"#, r#""$(ch low),$(ch high)")"#)
        .replace(
            r#"*'"method":"session/prompt"'*) reply '"result":{"stopReason":"end_turn"}' ;;"#,
            r#"*'"method":"session/prompt"'*) case $how in *hang*) ;; *) reply '"result":{"stopReason":"end_turn"}' ;; esac ;;"#,
        )
}

/// A turn on `m1` that does not end by itself, with the fake agent picked.
fn working(cx: &mut gpui_kit::TestAppContext) -> Fake {
    let fake = Fake::with_agent(cx, &working_agent());
    cx.update(crate::workspace::init);
    fake.how("m1 hang");
    launch(&fake, cx, InteractionMode::Default, "m1", &[], "go");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    // As the composer holds it when the message is its own.
    fake.act(cx, |ws, _, _| ws.selected_model = Some("m1".into()));
    fake
}

/// Draws the main window and does `act` on it.
fn on_window(
    fake: &Fake,
    cx: &mut gpui_kit::TestAppContext,
    act: impl FnOnce(&mut Window, &mut gpui_kit::App),
) {
    use gpui_kit::test::TestWindowExt as _;
    cx.update_window(fake.frame, |_, window, app| {
        app.set_reduce_motion(true);
        window.render_frame(app);
        act(window, app);
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_pick_made_while_the_agent_works_goes_with_the_next_message(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;
    let fake = working(cx);
    let model = |cx: &mut gpui_kit::TestAppContext| {
        fake.workspace
            .read_with(cx, |ws, _| ws.selected_model.clone())
    };
    // By mouse.
    on_window(&fake, cx, |window, app| {
        window.click("model-picker-button", app)
    });
    on_window(&fake, cx, |window, app| {
        window.click("model-choice-m2", app)
    });
    assert_eq!(model(cx).as_deref(), Some("m2"));
    // By Enter in the search.
    on_window(&fake, cx, |window, app| window.input("m1", app));
    on_window(&fake, cx, |window, app| window.press("enter", app));
    assert_eq!(model(cx).as_deref(), Some("m1"));
    // By number key and by the effort key.
    cx.update_window(fake.frame, |_, window, app| {
        fake.workspace.update(app, |ws, cx| {
            ws.open_model_menu(cx);
            ws.model_query = "m2".into();
            ws.jump_to_model(0, window, cx);
            ws.step_effort(false, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(model(cx).as_deref(), Some("m2"));
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.selected_options["effort"], "low");
        // The turn under way keeps what it began with.
        assert_eq!(ws.live[&fake.key].model.as_deref(), Some("m1"));
        assert!(ws.live[&fake.key].options.is_empty());
    });
    assert!(picked(&fake).is_empty(), "{:?}", picked(&fake));

    fake.act(cx, |ws, _, cx| {
        super::queue_tests::end_turn(ws, &fake.key, cx)
    });
    let hold = fake.hold();
    fake.how("m1");
    cx.update_window(fake.frame, |_, window, app| {
        fake.workspace.update(app, |ws, cx| {
            let message = TurnMessage::from("next".to_owned());
            assert!(ws.start_turn(message, Vec::new(), window, cx));
        });
    })
    .unwrap();
    fake.wait(cx, |_| !picked(&fake).is_empty());
    assert_eq!(fake.prompts().len(), 1, "the message waits for the picks");
    std::fs::remove_file(hold).unwrap();
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    let set = picked(&fake);
    assert!(set.contains(&"model=m2".to_owned()), "{set:?}");
    assert!(set.contains(&"effort=low".to_owned()), "{set:?}");
}

#[gpui_kit::test]
fn picking_another_agent_and_back_while_it_works_changes_nothing(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = working(cx);
    let (other, _) = super::send_tests::add_other(&fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.reload_agents();
        ws.select_model("m2".into(), cx);
        ws.select_option("effort".into(), "low".into(), cx);
        let mine = ws.agent_ix;
        let theirs = ws.agents.iter().position(|a| a.provider == other).unwrap();
        ws.select_agent(theirs, cx);
        assert_eq!(ws.selected_model, None);
        // What is shown of the running turn stays its own.
        let running = ws.running_agent(&fake.thread).unwrap();
        assert_eq!(running.provider, fake.choice.provider);
        assert_eq!(running.model, "m1");
        assert!(ws.shown_live().is_some());
        ws.select_agent(mine, cx);
        assert_eq!(ws.selected_model.as_deref(), Some("m2"));
        assert_eq!(ws.selected_options["effort"], "low");
        let kept = ws.saved_chat_pick(&fake.thread).unwrap();
        assert_eq!(kept.model.as_deref(), Some("m2"));
    });
    assert!(picked(&fake).is_empty());
}

/// A turn that ends in an error leaves the pick made during it.
#[gpui_kit::test]
fn a_pick_stays_when_the_turn_fails(cx: &mut gpui_kit::TestAppContext) {
    let fake = working(cx);
    fake.act(cx, |ws, _, cx| {
        ws.select_model("m2".into(), cx);
        let generation = ws.live[&fake.key].generation;
        let session_id = ws.live[&fake.key].native.clone().unwrap();
        let failed = AgentEvent::PromptFinished {
            session_id,
            stop_reason: "error".into(),
        };
        ws.on_agent_event(&fake.key, generation, failed, cx);
        assert_eq!(ws.selected_model.as_deref(), Some("m2"));
        let kept = ws.saved_chat_pick(&fake.thread).unwrap();
        assert_eq!(kept.model.as_deref(), Some("m2"));
    });
}

#[gpui_kit::test]
fn a_queued_message_keeps_the_pick_it_was_queued_with(cx: &mut gpui_kit::TestAppContext) {
    let fake = working(cx);
    let send = |fake: &Fake, cx: &mut gpui_kit::TestAppContext, text: &str| {
        cx.update_window(fake.frame, |_, window, app| {
            fake.workspace.update(app, |ws, cx| {
                ws.composer
                    .update(cx, |state, cx| state.set_value(text.to_owned(), window, cx));
                assert!(ws.send(window, cx));
            });
        })
        .unwrap();
    };
    send(&fake, cx, "before");
    fake.act(cx, |ws, _, cx| ws.select_model("m2".into(), cx));
    send(&fake, cx, "after");
    fake.workspace.read_with(cx, |ws, _| {
        let waiting = ws.queue.for_thread(&fake.thread);
        let models: Vec<_> = waiting
            .map(|item| item.pick.as_ref().unwrap().model.clone().unwrap())
            .collect();
        assert_eq!(models, ["m1", "m2"]);
    });
    fake.how("m1");
    fake.act(cx, |ws, _, cx| {
        super::queue_tests::end_turn(ws, &fake.key, cx)
    });
    fake.wait(cx, |ws| {
        fake.prompts().len() == 3 && fake.idle(ws) && !ws.queue.has(&fake.thread)
    });
    // The first went on the old model, so only the second set the new one.
    let lines = std::fs::read_to_string(&fake.log).unwrap();
    let order: Vec<&str> = lines
        .lines()
        .filter_map(|line| {
            // "after" comes with the earlier messages handed over.
            [r"User message:\nafter", "\"value\":\"m2\"", "\"before\""]
                .into_iter()
                .find(|mark| line.contains(mark))
        })
        .collect();
    assert_eq!(
        order,
        ["\"before\"", "\"value\":\"m2\"", r"User message:\nafter"],
        "{lines}"
    );
    // The chat's pick is the newer one still.
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.selected_model.as_deref(), Some("m2"));
    });
}

#[gpui_kit::test]
fn editing_a_queued_message_brings_its_pick_back(cx: &mut gpui_kit::TestAppContext) {
    let fake = working(cx);
    cx.update_window(fake.frame, |_, window, app| {
        fake.workspace.update(app, |ws, cx| {
            ws.composer
                .update(cx, |state, cx| state.set_value("queued", window, cx));
            assert!(ws.send(window, cx));
            ws.select_model("m2".into(), cx);
            let id = ws.queue.for_thread(&fake.thread).next().unwrap().id;
            ws.edit_queued(id, window, cx);
            assert_eq!(ws.selected_model.as_deref(), Some("m1"));
        });
    })
    .unwrap();
}

/// The context meter is the running turn's, whatever is picked for the next.
#[gpui_kit::test]
fn the_context_shown_is_the_running_turns(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;
    let fake = working(cx);
    let (other, _) = super::send_tests::add_other(&fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.reload_agents();
        let mut sessions = ws.engine.store().list_sessions(&fake.thread).unwrap();
        // The turn runs on `m1`.
        sessions[0].used_tokens = Some(10);
        sessions[0].context_window = Some(100);
        ws.open.as_mut().unwrap().sessions = sessions;
        let theirs = ws.agents.iter().position(|a| a.provider == other).unwrap();
        ws.select_agent(theirs, cx);
        cx.notify();
    });
    on_window(&fake, cx, |window, app| {
        if window.try_find("details-card").is_none() {
            window.click("toggle-details", app);
            window.render_frame(app);
        }
        assert!(window.try_find("context-meter").is_some());
    });
}

/// Queues a message for a second agent in the chat `fake` works in, which stays
/// the picked one unless `back`.
fn queue_for_other(
    fake: &Fake,
    back: bool,
    cx: &mut gpui_kit::TestAppContext,
) -> (String, std::path::PathBuf) {
    let (other, log) = super::send_tests::add_other(fake, cx);
    cx.update_window(fake.frame, |_, window, app| {
        fake.workspace.update(app, |ws, cx| {
            ws.reload_agents();
            let of = |ws: &Workspace, id: &str| ws.agents.iter().position(|a| a.provider == id);
            ws.select_agent(of(ws, &other).unwrap(), cx);
            ws.composer
                .update(cx, |state, cx| state.set_value("for Other", window, cx));
            assert!(ws.send(window, cx));
            if back {
                ws.select_agent(of(ws, &fake.choice.provider).unwrap(), cx);
            }
        });
    })
    .unwrap();
    (other, log)
}

fn change_provider(
    ws: &mut Workspace,
    id: &str,
    change: impl FnOnce(&mut perihelion_engine::CustomProviderConfig),
) {
    let all = ws.engine.custom_providers().unwrap();
    let mut it = all.into_iter().find(|it| it.id == id).unwrap();
    change(&mut it);
    ws.engine.upsert_custom_provider(it).unwrap();
    ws.reload_agents();
}

/// A queued message whose agent was removed says so, and Edit gets it out.
#[gpui_kit::test]
fn a_queued_message_of_a_removed_agent_says_to_edit_it(cx: &mut gpui_kit::TestAppContext) {
    let fake = working(cx);
    let (other, _) = queue_for_other(&fake, true, cx);
    fake.act(cx, |ws, _, cx| {
        ws.engine.remove_custom_provider(&other).unwrap();
        ws.reload_agents();
        super::queue_tests::end_turn(ws, &fake.key, cx);
    });
    fake.wait(cx, |ws| ws.queue.is_paused(&fake.thread));
    fake.act(cx, |ws, window, cx| {
        let said = ws.notice.clone().unwrap_or_default();
        assert!(said.contains(&other) && said.contains("Edit"), "{said}");
        let id = ws.queue.for_thread(&fake.thread).next().unwrap().id;
        ws.edit_queued(id, window, cx);
        assert_eq!(ws.composer.read(cx).value().as_ref(), "for Other");
        // The chat keeps the agent it has now.
        assert_eq!(ws.agents[ws.agent_ix].provider, fake.choice.provider);
    });
}

/// While the sent chat still shows, Edit's pick is the next draft's alone.
#[gpui_kit::test]
fn editing_while_the_next_chat_is_made_keeps_the_sent_chats_pick(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = working(cx);
    cx.update_window(fake.frame, |_, window, app| {
        fake.workspace.update(app, |ws, cx| {
            ws.composer
                .update(cx, |state, cx| state.set_value("queued", window, cx));
            assert!(ws.send(window, cx));
            ws.select_model("m2".into(), cx);
            ws.creating = true;
            ws.moving_draft = Some(fake.thread.clone());
            assert!(ws.holding_send());
            let id = ws.queue.for_thread(&fake.thread).next().unwrap().id;
            ws.edit_queued(id, window, cx);
            let kept = ws.saved_chat_pick(&fake.thread).unwrap();
            assert_eq!(kept.model.as_deref(), Some("m2"));
            let carried = ws.carried_pick.as_ref().unwrap();
            assert_eq!(carried.model.as_deref(), Some("m1"));
        });
    })
    .unwrap();
}

/// "Starting …" names the agent the queued message is for, not the composer's.
#[gpui_kit::test]
fn a_queued_message_for_another_agent_says_that_one_starts(cx: &mut gpui_kit::TestAppContext) {
    let fake = working(cx);
    let (other, _) = super::send_tests::add_other(&fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.reload_agents();
        let of = |ws: &Workspace, id: &str| ws.agents.iter().position(|a| a.provider == id);
        ws.select_agent(of(ws, &other).unwrap(), cx);
        let draft = crate::workspace::drafts::ComposerDraft {
            text: "for Other".into(),
            ..Default::default()
        };
        ws.queue_typed(fake.thread.clone(), draft);
        ws.select_agent(of(ws, &fake.choice.provider).unwrap(), cx);
        // The queued message is on its way.
        let item = ws.queue.pop_next(&fake.thread).unwrap();
        ws.queue.going(item);
        let starting = ws.starting_agent(&fake.thread).unwrap();
        assert_eq!(starting.label.to_string(), "Other");
    });
}

/// So does one whose agent was turned off while it is still the picked one.
#[gpui_kit::test]
fn a_queued_message_of_an_agent_turned_off_says_to_edit_it(cx: &mut gpui_kit::TestAppContext) {
    let fake = working(cx);
    let (other, _) = queue_for_other(&fake, false, cx);
    fake.act(cx, |ws, _, cx| {
        change_provider(ws, &other, |it| it.enabled = false);
        super::queue_tests::end_turn(ws, &fake.key, cx);
    });
    fake.wait(cx, |ws| ws.queue.is_paused(&fake.thread));
    fake.workspace.read_with(cx, |ws, _| {
        let said = ws.notice.clone().unwrap_or_default();
        assert!(said.contains("Edit it"), "{said}");
    });
}

/// In the message box it would go to the agent picked since.
#[gpui_kit::test]
fn a_queued_message_whose_agent_does_not_start_waits_with_its_pick(
    cx: &mut gpui_kit::TestAppContext,
) {
    for dies in [false, true] {
        let fake = working(cx);
        let (other, log) = queue_for_other(&fake, true, cx);
        std::fs::write(log.with_extension("how"), "nosession").unwrap();
        fake.act(cx, |ws, _, cx| {
            if dies {
                change_provider(ws, &other, |it| it.program = "/usr/bin/false".into());
            }
            super::queue_tests::end_turn(ws, &fake.key, cx)
        });
        fake.wait(cx, |ws| ws.queue.is_paused(&fake.thread));
        fake.workspace.read_with(cx, |ws, cx| {
            assert_eq!(ws.composer.read(cx).value().as_ref(), "", "{dies}");
            let item = ws.queue.for_thread(&fake.thread).next().unwrap();
            assert_eq!(item.draft.text, "for Other");
            assert_eq!(item.pick.as_ref().unwrap().agent_id, other);
        });
    }
}

/// Nor when its worktree could not be made.
#[gpui_kit::test]
fn a_queued_message_without_its_worktree_waits_with_its_pick(cx: &mut gpui_kit::TestAppContext) {
    let fake = working(cx);
    let (other, _) = queue_for_other(&fake, true, cx);
    fake.act(cx, |ws, window, cx| {
        let item = ws.queue.pop_next(&fake.thread).unwrap();
        let draft = item.draft.clone();
        ws.queue.going(item);
        ws.not_sent(&fake.thread, draft, None, window, cx);
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
        let item = ws.queue.for_thread(&fake.thread).next().unwrap();
        assert_eq!(item.pick.as_ref().unwrap().agent_id, other);
        assert!(ws.queue.is_paused(&fake.thread));
    });
}

/// A menu that was open when the message went out changes nothing of it.
#[gpui_kit::test]
fn a_pick_in_the_chats_own_window_waits_for_the_message_on_its_way(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = working(cx);
    fake.act(cx, |ws, _, cx| {
        ws.preparing.insert(fake.thread.clone());
        let before = ws.selected_options.clone();
        ws.popped_option(&fake.thread, "effort".into(), "low".into(), cx);
        ws.popped_model(&fake.thread, "m2".into(), cx);
        assert_eq!(ws.selected_options, before);
        assert_eq!(ws.selected_model.as_deref(), Some("m1"));
        ws.preparing.remove(&fake.thread);
        ws.popped_option(&fake.thread, "effort".into(), "low".into(), cx);
        assert_ne!(ws.selected_options, before);
    });
}
