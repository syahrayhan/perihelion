//! A made-up year in a throwaway data folder. No agent history is allowed, so none is read.

use super::*;
use crate::command_palette::PaletteEvent;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, ClipboardEntry, TestAppContext, base::Root, size};
use perihelion_core::{
    Item, ItemId, ItemKind, ItemStatus, ProviderSession, ProviderSessionId, Run, RunId, RunStatus,
};
use perihelion_engine::Isolation;

/// 1 June 2026, 08:00 UTC.
const JUNE: i64 = 1_780_300_800_000;

/// A workspace whose one chat holds `prompts` messages of the year.
fn year(
    cx: &mut TestAppContext,
    prompts: i64,
) -> (Entity<Workspace>, AnyWindowHandle, [tempfile::TempDir; 2]) {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(folder.path()).unwrap();
    let thread = engine
        .create_thread(&project.id, "Year", Isolation::ProjectRoot)
        .unwrap();
    let store = engine.store();
    let session = ProviderSession {
        id: ProviderSessionId::generate(),
        thread_id: thread.id.clone(),
        provider: "claude-code".into(),
        account_id: None,
        model: "claude-opus-5-5".into(),
        native_session_id: None,
        last_completed_run_ordinal: 1,
        context_window: None,
        used_tokens: None,
        cost_micros: None,
        native_cost_micros: None,
        cost_currency: None,
        created_at: JUNE,
    };
    store.upsert_session(&session).unwrap();
    let run = Run {
        id: RunId::generate(),
        thread_id: thread.id.clone(),
        ordinal: 1,
        session_id: session.id.clone(),
        status: RunStatus::Completed,
        started_at: JUNE,
        finished_at: Some(JUNE + 60_000),
    };
    store.insert_run(&run).unwrap();
    for n in 0..prompts {
        store
            .insert_item(&Item {
                id: ItemId::generate(),
                thread_id: thread.id.clone(),
                run_id: Some(run.id.clone()),
                run_ordinal: 1,
                session_id: Some(session.id.clone()),
                kind: ItemKind::UserMessage,
                text: "hello".into(),
                detail: None,
                status: ItemStatus::Completed,
                run_status: None,
                created_at: JUNE + n * 60_000,
            })
            .unwrap();
    }
    cx.update(|app| {
        gpui_kit::init(app);
        super::super::init(app);
    });
    let mut workspace = None;
    let window = cx.open_window(size(px(1200.), px(780.)), |window, app| {
        let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
        workspace = Some(entity.clone());
        Root::new(entity, window, app)
    });
    cx.run_until_parked();
    (workspace.unwrap(), window.into(), [data, folder])
}

fn open(
    cx: &mut TestAppContext,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
) -> Entity<Story> {
    let story = cx
        .update_window(window, |_, window, app| {
            workspace.update(app, |this, cx| this.open_wrapped(window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    story
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.press(key, app);
    })
    .unwrap();
    cx.run_until_parked();
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.click(id, app);
    })
    .unwrap();
    cx.run_until_parked();
}

fn has(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> bool {
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.try_find(id).is_some()
    })
    .unwrap()
}

fn open_dialog(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    cx.update_window(window, |_, window, app| window.has_active_dialog(app))
        .unwrap()
}

/// The slide on show and whether it waits.
fn slide(cx: &mut TestAppContext, story: &Entity<Story>) -> (usize, bool) {
    story.read_with(cx, |story, _| match &story.phase {
        Phase::Playing { at, paused, .. } => (*at, *paused),
        Phase::Start { .. } => panic!("the story has not started"),
    })
}

#[gpui_kit::test]
fn the_gift_the_command_and_the_palette_open_the_story(cx: &mut TestAppContext) {
    let (workspace, window, _dirs) = year(cx, 25);
    click(cx, window, "open-wrapped");
    assert!(open_dialog(cx, window) && has(cx, window, "wrapped-start"));
    press(cx, window, "escape");
    assert!(!open_dialog(cx, window));

    cx.update_window(window, |_, window, app| {
        workspace.update(app, |this, cx| {
            this.run_slash(SlashCommand::Wrapped, "", window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert!(open_dialog(cx, window) && has(cx, window, "wrapped-start"));
    press(cx, window, "escape");

    cx.update_window(window, |_, window, app| {
        workspace.update(app, |this, cx| this.open_command_palette(window, cx));
        let (palette, ..) = workspace.read(app).palette.as_ref().unwrap();
        palette
            .clone()
            .update(app, |_, cx| cx.emit(PaletteEvent::OpenWrapped));
    })
    .unwrap();
    cx.run_until_parked();
    assert!(open_dialog(cx, window) && has(cx, window, "wrapped-start"));
}

#[gpui_kit::test]
fn keys_and_time_move_through_the_slides_and_the_card_is_copied(cx: &mut TestAppContext) {
    let (workspace, window, _dirs) = year(cx, 25);
    let story = open(cx, &workspace, window);
    click(cx, window, "wrapped-start");
    assert!(has(cx, window, "wrapped-slide"));
    assert_eq!(slide(cx, &story), (0, false));

    press(cx, window, "right");
    press(cx, window, "space");
    assert_eq!(slide(cx, &story).0, 2);
    press(cx, window, "left");
    assert_eq!(slide(cx, &story).0, 1);

    click(cx, window, "wrapped-pause");
    cx.executor().advance_clock(SLIDE_TIME * 2);
    cx.run_until_parked();
    assert_eq!(slide(cx, &story), (1, true));
    click(cx, window, "wrapped-pause");
    cx.executor().advance_clock(SLIDE_TIME);
    cx.run_until_parked();
    assert_eq!(slide(cx, &story), (2, false));

    story.update(cx, |story, cx| story.go(isize::MAX, cx));
    cx.run_until_parked();
    assert!(has(cx, window, "wrapped-card"));
    click(cx, window, "wrapped-copy");
    let copied = cx.read_from_clipboard().unwrap();
    let Some(ClipboardEntry::Image(image)) = copied.entries().first() else {
        panic!("no picture was copied");
    };
    assert!(image.bytes().starts_with(b"\x89PNG"));

    press(cx, window, "escape");
    assert!(!open_dialog(cx, window));
}

#[gpui_kit::test]
fn reduced_motion_waits_and_a_thin_year_does_not_start(cx: &mut TestAppContext) {
    let (workspace, window, _dirs) = year(cx, 25);
    cx.update(|app| app.set_reduce_motion(true));
    let story = open(cx, &workspace, window);
    click(cx, window, "wrapped-start");
    assert_eq!(slide(cx, &story), (0, true));
    press(cx, window, "escape");

    let (workspace, window, _dirs) = year(cx, 5);
    let story = open(cx, &workspace, window);
    click(cx, window, "wrapped-start");
    story.read_with(cx, |story, _| {
        assert!(matches!(story.phase, Phase::Start { tried: true }));
    });
    assert!(!has(cx, window, "wrapped-start"));
}

#[gpui_kit::test]
fn a_slide_too_tall_for_the_window_starts_at_its_first_words(cx: &mut TestAppContext) {
    let (workspace, window, _dirs) = year(cx, 25);
    open(cx, &workspace, window);
    click(cx, window, "wrapped-start");
    cx.simulate_window_resize(window, size(px(1200.), px(260.)));
    cx.run_until_parked();
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        let slide = window.find("wrapped-slide").bounds();
        let title = window.find("wrapped-title").bounds();
        assert!(
            title.top() >= slide.top(),
            "{title:?} starts above {slide:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn the_gift_has_a_dot_until_the_story_was_opened(cx: &mut TestAppContext) {
    let (_workspace, window, _dirs) = year(cx, 25);
    assert!(has(cx, window, "wrapped-dot"));
    click(cx, window, "open-wrapped");
    press(cx, window, "escape");
    assert!(!has(cx, window, "wrapped-dot"));
}
