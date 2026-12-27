use super::prompt_tests::Fake;
use super::*;
use crate::workspace::sign_out::signs_out;
use gpui_kit::component::WindowExt as _;

#[gpui_kit::test]
fn logout_in_an_antigravity_chat_asks_and_then_signs_out(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    let mut choice = fake.choice.clone();
    let mut token = std::path::PathBuf::new();
    fake.act(cx, |ws, w, cx| {
        let account = ws
            .engine
            .add_provider_account("antigravity", "Work")
            .unwrap();
        let dir = ws.engine.provider_account_dir(&account).unwrap();
        token = dir.join("antigravity-acp").join("acp_token.json");
        std::fs::create_dir_all(token.parent().unwrap()).unwrap();
        std::fs::write(&token, "{}").unwrap();
        choice.provider = "antigravity".into();
        choice.account = Some(account);
        ws.agents = vec![choice.clone()];
        ws.agent_ix = 0;
        ws.composer
            .update(cx, |composer, cx| composer.set_value("/logout", w, cx));
        ws.submit(w, cx);
    });
    cx.run_until_parked();
    fake.act(cx, |ws, w, cx| {
        assert!(w.has_active_dialog(cx), "signed out without asking");
        assert!(token.exists());
        // An agent's or the app's own words never sign out.
        let sent = TurnMessage::App("/logout".into());
        assert!(signs_out(&choice, &sent));
        ws.sign_out_of(choice.clone(), w, cx);
    });
    cx.run_until_parked();
    fake.act(cx, |ws, _, cx| {
        assert!(!token.exists());
        assert!(ws.composer.read(cx).value().is_empty());
        let notice = ws.notice.as_ref().unwrap();
        assert!(notice.starts_with("Signed out of "), "{notice}");
    });
    assert!(fake.prompts().is_empty());
}
