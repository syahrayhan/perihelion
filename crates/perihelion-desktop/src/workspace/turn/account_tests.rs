use super::*;
use gpui_kit::base::Root;

#[gpui_kit::test]
fn late_model_results_stay_with_the_originating_chat_and_login(cx: &mut gpui_kit::TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(folder.path()).unwrap();
    let left = engine
        .create_thread(&project.id, "Left", Isolation::ProjectRoot)
        .unwrap();
    let right = engine
        .create_thread(&project.id, "Right", Isolation::ProjectRoot)
        .unwrap();
    let a = engine.add_provider_account("codex", "A").unwrap();
    let b = engine.add_provider_account("codex", "B").unwrap();
    for choice in engine.workspace_agents() {
        engine
            .store()
            .set_setting(
                &format!("model_cache_v2:catalog:{}", choice.provider_scope()),
                &serde_json::to_string(&SessionConfig::default()).unwrap(),
            )
            .unwrap();
    }
    cx.update(gpui_kit::init);
    let mut workspace = None;
    let frame = cx.open_window(gpui_kit::size(px(1200.), px(780.)), |w, app| {
        let entity = app.new(|cx| Workspace::new(engine, data.path().into(), w, cx));
        workspace = Some(entity.clone());
        Root::new(entity, w, app)
    });
    let workspace = workspace.unwrap();
    cx.update_window(frame.into(), |_, w, app| {
        workspace.update(app, |ws, cx| {
            let ai = ws
                .agents
                .iter()
                .position(|c| c.account_id() == Some(a.id.as_str()))
                .unwrap();
            let bi = ws
                .agents
                .iter()
                .position(|c| c.account_id() == Some(b.id.as_str()))
                .unwrap();
            let late = SessionConfig {
                available_models: vec![perihelion_acp::ModelOption {
                    id: "only-on-a".into(),
                    name: "Fixture A".into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let has_a = |ws: &Workspace| ws.model_choices().iter().any(|(id, _)| id == "only-on-a");
            ws.open_thread(&left.id, w, cx);
            ws.select_agent(ai, cx);
            let origin = live_key(&left.id, &ws.agents[ai]);
            ws.select_agent(bi, cx);
            ws.remember_config(&origin, &late); // A answered after B was selected.
            assert!(!has_a(ws));
            ws.selected_model = Some("only-on-left".into());
            ws.open_thread(&right.id, w, cx);
            assert_eq!(ws.selected_model, None);
            ws.select_agent(ai, cx);
            assert!(!has_a(ws));
            ws.open_thread(&left.id, w, cx);
            ws.select_agent(ai, cx);
            assert!(
                has_a(ws),
                "only the original thread/login sees the cached result"
            );
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn disconnected_named_chat_requires_an_explicit_pick_after_reload_and_reopen(
    cx: &mut gpui_kit::TestAppContext,
) {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(folder.path()).unwrap();
    let old = engine
        .create_thread(&project.id, "A history", Isolation::ProjectRoot)
        .unwrap();
    let other = engine
        .create_thread(&project.id, "B chat", Isolation::ProjectRoot)
        .unwrap();
    let a = engine.add_provider_account("codex", "A").unwrap();
    let b = engine.add_provider_account("codex", "B").unwrap();
    let a_scope = perihelion_core::provider_scope("codex", Some(&a.id));
    let choices = engine.workspace_agents();
    let pick_a = choices
        .iter()
        .find(|choice| choice.account_id() == Some(&a.id))
        .unwrap();
    let plan = engine
        .begin_turn(&old.id, pick_a, "Old fixture history", false)
        .unwrap();
    // Create persisted history without starting any vendor process.
    engine.recorder(&plan).finish_if_needed();
    for choice in choices {
        engine
            .store()
            .set_setting(
                &format!("model_cache_v2:catalog:{}", choice.provider_scope()),
                &serde_json::to_string(&SessionConfig::default()).unwrap(),
            )
            .unwrap();
    }
    let for_ws = engine.clone();
    cx.update(gpui_kit::init);
    let mut workspace = None;
    let frame = cx.open_window(gpui_kit::size(px(1200.), px(780.)), |window, app| {
        let view = app.new(|cx| Workspace::new(for_ws, data.path().into(), window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, app)
    });
    cx.update_window(frame.into(), |_, window, app| {
        workspace.unwrap().update(app, |ws, cx| {
            ws.open_thread(&old.id, window, cx);
            assert_eq!(ws.agents[ws.agent_ix].provider_scope(), a_scope);
            engine.remove_provider_account("codex", &a.id).unwrap();
            ws.reload_agents();
            assert_eq!(ws.blocked_named_scope.as_deref(), Some(a_scope.as_str()));
            assert!(!ws.start_turn("Must not send".to_owned(), Vec::new(), window, cx));
            ws.slash_btw("Must not send sideways", window, cx);
            assert!(
                ws.agent_for(&project.id, None).is_none(),
                "no automated prompt can inherit another agent"
            );
            assert!(ws.live.is_empty() && ws.side_chats.is_empty());

            ws.open_thread(&other.id, window, cx);
            let bi = ws
                .agents
                .iter()
                .position(|c| c.account_id() == Some(&b.id))
                .unwrap();
            ws.select_agent(bi, cx);
            ws.open_thread(&old.id, window, cx);
            assert_eq!(ws.blocked_named_scope.as_deref(), Some(a_scope.as_str()));
            assert!(!ws.start_turn("Still no implicit send".to_owned(), Vec::new(), window, cx));
            assert_eq!(engine.store().list_runs(&old.id).unwrap().len(), 1);
            ws.select_agent(bi, cx);
            assert!(ws.blocked_named_scope.is_none());
            assert_eq!(ws.agents[ws.agent_ix].account_id(), Some(b.id.as_str()));
        });
    })
    .unwrap();
}

#[test]
fn saved_default_finds_its_account_and_survives_a_removed_one() {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let a = engine.add_provider_account("codex", "A").unwrap();
    let b = engine.add_provider_account("codex", "B").unwrap();
    let mut agents = engine.workspace_agents();
    for agent in &mut agents {
        agent.available = true;
    }
    let scope_of = |id: &str| perihelion_core::provider_scope("codex", Some(id));
    let ix_b = default_agent_position(&scope_of(&b.id), &agents).unwrap();
    assert_eq!(agents[ix_b].account_id(), Some(b.id.as_str()));
    let ix_a = default_agent_position(&scope_of(&a.id), &agents).unwrap();
    assert_eq!(agents[ix_a].account_id(), Some(a.id.as_str()));
    // A bare provider (onboarding) and a deleted account both land on codex.
    let bare = default_agent_position("codex", &agents).unwrap();
    assert_eq!(agents[bare].provider, "codex");
    let gone = default_agent_position(&scope_of("deleted"), &agents).unwrap();
    assert_eq!(agents[gone].provider, "codex");
    assert_eq!(default_agent_position("no-such-agent", &agents), None);
}

#[gpui_kit::test]
fn an_agents_own_list_takes_the_place_of_the_built_in_models(cx: &mut gpui_kit::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    fn answer(_: &Engine, _: &AgentChoice) -> Option<SessionConfig> {
        // The first ask fails, as an agent without a network does.
        (ASKED.fetch_add(1, Ordering::Relaxed) > 0).then(|| SessionConfig {
            available_models: vec![perihelion_acp::ModelOption {
                id: "brand-new".into(),
                name: "Brand New".into(),
                ..Default::default()
            }],
            ..Default::default()
        })
    }
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    engine
        .set_custom_models("codex", vec!["mine".to_owned()])
        .unwrap();
    cx.update(gpui_kit::init);
    let mut workspace = None;
    let for_ws = engine.clone();
    cx.open_window(gpui_kit::size(px(1200.), px(780.)), |w, app| {
        let entity = app.new(|cx| Workspace::new(for_ws, data.path().into(), w, cx));
        workspace = Some(entity.clone());
        Root::new(entity, w, app)
    });
    let workspace = workspace.unwrap();
    let ask = |cx: &mut gpui_kit::TestAppContext| {
        workspace.update(cx, |ws, cx| ws.load_models(ws.agent_ix, cx));
        cx.run_until_parked();
    };
    let offered = |cx: &mut gpui_kit::TestAppContext| -> Vec<String> {
        workspace.read_with(cx, |ws, _| {
            ws.model_choices().into_iter().map(|(id, _)| id).collect()
        })
    };
    workspace.update(cx, |ws, _| {
        ws.agent_ix = ws.agents.iter().position(|a| a.id == "codex").unwrap();
        ws.agents[ws.agent_ix].available = true;
        ws.model_probe = Some(answer);
    });
    let built_in = offered(cx);
    assert!(built_in.contains(&"gpt-6.3-astra".to_owned()));
    ask(cx);
    ask(cx);
    assert_eq!(ASKED.load(Ordering::Relaxed), 1, "not again at once");
    assert_eq!(offered(cx), built_in, "a failed ask takes nothing away");

    workspace.update(cx, |ws, _| ws.models_ask_after.clear());
    ask(cx);
    ask(cx);
    assert_eq!(ASKED.load(Ordering::Relaxed), 2, "a fresh list is kept");
    // The pick keeps its place until another one is made.
    assert_eq!(offered(cx), ["brand-new", "mine", "gpt-6.3-astra"]);
    workspace.update(cx, |ws, _| ws.selected_model = Some("brand-new".into()));
    assert_eq!(offered(cx), ["brand-new", "mine"]);
    let settings = with_kept_models(&engine, engine.workspace_agents());
    let codex = settings.iter().find(|a| a.id == "codex").unwrap();
    let ids: Vec<_> = codex.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["brand-new", "mine"]);

    // Another login starts from the built-in list, also when the answer to the
    // earlier one is still on its way.
    let acted = crate::settings_view::AccountStatus::Acted(Some("codex".into()));
    workspace.update(cx, |ws, cx| {
        ws.selected_model = None;
        ws.models_ask_after.clear();
        ws.load_models(ws.agent_ix, cx);
        ws.account_status_changed(&acted, cx);
        ws.model_probe = None;
    });
    cx.run_until_parked();
    assert_eq!(offered(cx), built_in);
    assert!(kept_models(&engine, "codex").is_empty());
    workspace.read_with(cx, |ws, _| assert!(ws.probing_models.is_empty()));
}

#[test]
fn the_model_a_provider_was_added_with_stays() {
    let model = |id: &str| PresetModel {
        id: id.to_owned(),
        label: id.to_owned(),
    };
    let mut choice = perihelion_engine::Engine::in_memory(tempfile::tempdir().unwrap().path())
        .unwrap()
        .agents()
        .remove(0);
    let shown = |choice: &AgentChoice, listed| -> Vec<String> {
        presets_beside(choice, &["mine".to_owned()], listed)
            .map(|m| m.id.clone())
            .collect()
    };
    choice.models = vec![model("my-model"), model("mine")];
    assert_eq!(shown(&choice, true), ["my-model", "mine"]);
    choice.models.insert(0, model("other"));
    assert_eq!(shown(&choice, true), ["mine"]);
    assert_eq!(shown(&choice, false), ["other", "my-model", "mine"]);
}
