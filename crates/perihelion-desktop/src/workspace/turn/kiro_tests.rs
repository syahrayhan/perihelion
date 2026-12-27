//! Kiro's Autopilot follows the chat's permissions before anything is sent.

use super::prompt_tests::Fake;
use super::*;

/// Sessions start with Autopilot on, as Kiro's do. `$0.how` `deny` refuses to
/// turn it off and `stuck` answers without turning it off.
const AGENT: &str = r#"auto=on
config() { printf '[{"id":"autopilot","name":"Autopilot","type":"select","currentValue":"%s","options":[{"value":"on","name":"Autopilot"},{"value":"off","name":"Supervised"}]},{"id":"mode","name":"Mode","category":"mode","type":"select","currentValue":"vibe","options":[{"value":"vibe","name":"Default"},{"value":"spec","name":"Spec"}]}]' "$auto"; }
while IFS= read -r line; do
printf '%s\n' "$line" >> "$0"
how=$(cat "$0.how")
id=${line#*\"id\":}; id=${id%%[!0-9]*}
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
case "$line" in
*'"method":"initialize"'*) reply '"result":{"protocolVersion":1,"agentCapabilities":{}}' ;;
*'"method":"session/new"'*) reply "\"result\":{\"sessionId\":\"s1\",\"configOptions\":$(config)}" ;;
*'"method":"session/set_config_option"'*'"configId":"autopilot"'*)
  value=${line#*\"value\":\"}; value=${value%%\"*}
  case $how in
    deny) reply '"error":{"code":-32603,"message":"not now"}' ;;
    stuck) reply "\"result\":{\"configOptions\":$(config)}" ;;
    *) auto=$value; reply "\"result\":{\"configOptions\":$(config)}" ;;
  esac ;;
*'"method":"session/set_config_option"'*) reply "\"result\":{\"configOptions\":$(config)}" ;;
*'"method":"session/prompt"'*) reply '"result":{"stopReason":"end_turn"}' ;;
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
