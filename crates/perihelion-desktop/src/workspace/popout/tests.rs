use super::super::shortcuts::tests::window_with_chats;
use gpui_kit::{AppContext as _, TestAppContext};

#[gpui_kit::test]
fn a_chat_pops_out_once_and_returning_or_closing_gives_it_back(cx: &mut TestAppContext) {
    let (view, window, ids, _folders) = window_with_chats(cx, &["One", "Two"]);
    let before = cx.windows().len();
    let pop = |cx: &mut TestAppContext| {
        view.update(cx, |view, cx| view.pop_out(&ids[0], cx));
        cx.run_until_parked();
    };
    pop(cx);
    assert_eq!(cx.windows().len(), before, "off until switched on");
    view.update(cx, |view, _| view.settings.thread_popout_windows = true);
    pop(cx);
    pop(cx);
    assert_eq!(cx.windows().len(), before + 1);
    cx.update_window(window, |_, _, app| {
        view.update(app, |view, cx| view.return_popout(&ids[0], cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), before);
    view.read_with(cx, |view, _| {
        assert_eq!(view.open.as_ref().unwrap().thread.id, ids[0]);
    });
    // Closing the window gives it up too.
    pop(cx);
    let popped = view.read_with(cx, |view, _| view.popouts[&ids[0]].window.unwrap());
    cx.update_window(popped, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.popouts.is_empty()));
    // It goes with the main window.
    pop(cx);
    drop(view);
    cx.update_window(window, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 0);
}

#[gpui_kit::test]
fn a_template_that_came_back_is_the_users_text_once_typed_into(cx: &mut TestAppContext) {
    let (view, _window, ids, _folders) = window_with_chats(cx, &["One", "Two"]);
    view.update(cx, |view, cx| {
        view.settings.thread_popout_windows = true;
        view.pop_out(&ids[0], cx);
    });
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        let draft = view.drafts.entry(ids[0].clone()).or_default();
        (draft.text, draft.template) = ("run $review".into(), true);
        view.popout_typed(&ids[0], "run $review".into(), cx);
        assert!(view.drafts[&ids[0]].template);
        view.popout_typed(&ids[0], "please $review".into(), cx);
        assert!(!view.drafts[&ids[0]].template);
    });
}
