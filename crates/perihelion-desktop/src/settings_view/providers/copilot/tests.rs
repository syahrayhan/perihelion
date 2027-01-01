use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{Entity, TestAppContext};
use perihelion_acp::{AuthMethod, TerminalAuth};
use perihelion_engine::{CustomProviderConfig, Engine};

use super::*;

/// A `copilot` with a saved login until it is told to sign out. Run with
/// `login`, as a terminal sign-in does, it has one again.
const FAKE: &str = r#"#!/bin/sh
dir=$(dirname "$0")
case "$*" in *login*) rm -f "$dir/out"; exit 0 ;; esac
while IFS= read -r head; do
  length=$(printf '%s' "${head#Content-Length: }" | tr -d '\r')
  IFS= read -r _
  body=$(dd bs=1 count="$length" 2>/dev/null)
  id=${body#*\"id\":}
  id=${id%%,*}
  case $body in
    *'"method":"connect"'*) result='{"protocolVersion":4}' ;;
    *'"method":"auth.getStatus"'*)
      login=octocat; [ ! -f "$dir/other" ] || login=hubot
      result="{\"isAuthenticated\":true,\"authType\":\"user\",\"login\":\"$login\"}"
      [ ! -f "$dir/out" ] || result='{"isAuthenticated":false}' ;;
    *'"method":"account.getCurrentAuth"'*)
      result='{"authInfo":{"copilotUser":{"copilot_plan":"business"}}}' ;;
    *'"method":"account.logoutCurrent"'*) : > "$dir/out"; result='{}' ;;
    *) result='{}' ;;
  esac
  reply="{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":$result}"
  printf 'Content-Length: %d\r\n\r\n%s' "${#reply}" "$reply"
done
"#;

/// An engine whose Copilot agent is the fake in `dir`.
pub(in crate::settings_view) fn engine(dir: &Path) -> Engine {
    let program = dir.join("copilot");
    std::fs::write(&program, FAKE).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let engine = Engine::in_memory(dir).unwrap();
    engine
        .upsert_custom_provider(CustomProviderConfig {
            id: COPILOT.into(),
            label: "GitHub Copilot".into(),
            program: program.to_str().unwrap().into(),
            args: vec!["--acp".into()],
            env: Vec::new(),
            default_model: "default".into(),
            enabled: true,
            registry: None,
        })
        .unwrap();
    engine
}

/// Waits for the background reads to end, and what a terminal does.
pub(in crate::settings_view) fn settle(
    view: &Entity<SettingsView>,
    cx: &mut TestAppContext,
    done: impl Fn(&SettingsView) -> bool,
) {
    for _ in 0..1000 {
        cx.run_until_parked();
        if cx.update(|app| done(view.read(app))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the view did not settle");
}

fn signed_in(view: &SettingsView) -> bool {
    matches!(
        view.auth.get(COPILOT).map(|probe| &probe.status),
        Some(AuthStatus::SignedIn { .. })
    ) && view.probing.is_empty()
}

#[gpui_kit::test]
fn a_sign_in_of_the_registry_row_reads_the_account_again(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path());
    std::fs::write(data.path().join("out"), "").unwrap();
    cx.update(gpui_kit::init);
    let window = cx.add_window(|window, cx| {
        let mut this = SettingsView::new_unprobed(engine, None, window, cx);
        this.agents = this.engine.agents();
        this.agents.retain(|agent| agent.id == COPILOT);
        this.after_registry_change(cx);
        this
    });
    let view = window.root(cx).unwrap();
    settle(&view, cx, |view| {
        view.auth.get(COPILOT).map(|p| &p.status) == Some(&AuthStatus::SignedOut)
    });

    window
        .update(cx, |this, window, cx| {
            let method = AuthMethod {
                id: "login".into(),
                name: "Log in".into(),
                description: None,
                terminal: Some(TerminalAuth {
                    args: vec!["login".into()],
                    env: Vec::new(),
                }),
            };
            this.run_sign_in(COPILOT, method, window, cx);
        })
        .unwrap();
    settle(&view, cx, signed_in);
}

#[gpui_kit::test]
fn another_login_or_agent_is_not_taken_for_the_earlier_one(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path());
    let config = engine.custom_providers().unwrap().remove(0);
    cx.update(gpui_kit::init);
    let window = cx.add_window(|window, cx| {
        let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
        // Another agent is added while this one is still asked.
        this.probing.insert(COPILOT.to_owned());
        this.after_registry_change(cx);
        assert!(this.auth_tasks.is_empty());
        this.probing.clear();
        this.after_registry_change(cx);
        this
    });
    let view = window.root(cx).unwrap();
    // Whether each reading has the limits read again.
    let again = Rc::new(RefCell::new(Vec::new()));
    let heard = again.clone();
    let _events = cx.update(|app| {
        app.subscribe(&view, move |_, event, _| {
            if let SettingsEvent::AccountStatusChanged(AccountStatus::Probed { asked, .. }) = event
            {
                heard.borrow_mut().push(*asked);
            }
        })
    });
    settle(&view, cx, signed_in);
    let read = |cx: &mut TestAppContext| {
        view.update(cx, |this, cx| this.probe_copilot(cx));
        settle(&view, cx, signed_in);
    };
    read(cx);
    std::fs::write(data.path().join("other"), "").unwrap();
    read(cx);
    read(cx);
    assert_eq!(*again.borrow(), [false, false, true, false]);

    view.update(cx, |this, cx| this.remove_registry_agent(COPILOT, cx));
    settle(&view, cx, |view| view.removing.is_empty());
    view.update(cx, |this, cx| {
        assert!(this.copilot.is_none());
        this.engine.upsert_custom_provider(config).unwrap();
        this.after_registry_change(cx);
        assert!(this.probing.contains(COPILOT));
    });
    settle(&view, cx, signed_in);
}

#[test]
fn the_name_is_left_out_while_addresses_are_hidden() {
    let account = CopilotAccount {
        signed_in: true,
        login: Some("octocat".into()),
        plan: Some("Copilot Pro"),
        auth_type: Some("gh-cli".into()),
        ..CopilotAccount::default()
    };
    assert_eq!(
        signed_in_line(&account, false),
        "Authenticated as octocat · Copilot Pro · GitHub CLI login"
    );
    assert_eq!(
        signed_in_line(&account, true),
        "Authenticated · Copilot Pro · GitHub CLI login"
    );
}
