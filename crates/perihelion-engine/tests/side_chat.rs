//! Side chats (`/side`, `/btw`): real, saved forks listed under their chat.

mod common;

use common::Fixture;
use perihelion_core::{ItemStatus, ThreadStatus};
use perihelion_engine::{Isolation, RuntimeMode, SIDE_CHAT_FRAMING};

fn ids(chats: &[perihelion_core::Thread]) -> Vec<&perihelion_core::ThreadId> {
    chats.iter().map(|chat| &chat.id).collect()
}

#[test]
fn a_side_chat_is_a_fork_listed_under_its_chat_alone() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::Worktree);
    assert!(
        fx.engine.create_side_chat(&parent.id, "Side").is_err(),
        "nothing to ask about yet"
    );
    let mut driver = fx.driver();
    driver.turn(&parent, &fx.a, "which parser do we use");
    fx.engine
        .set_chat_runtime_mode(&parent.id, RuntimeMode::FullAccess)
        .unwrap();

    let side = fx.engine.create_side_chat(&parent.id, "Side").unwrap();
    assert_eq!(side.parent_thread_id.as_ref(), Some(&parent.id));
    assert_eq!(side.worktree_path, parent.worktree_path);
    assert_eq!(side.branch, parent.branch);
    assert_eq!(
        fx.engine.chat_runtime_mode(&side.id),
        RuntimeMode::FullAccess
    );
    assert_eq!(
        fx.engine.side_chat_parent(&side.id).unwrap().as_ref(),
        Some(&parent.id)
    );
    assert_eq!(ids(&fx.engine.side_chats(&parent.id).unwrap()), [&side.id]);
    let listed = fx.engine.threads(&fx.project.id).unwrap();
    assert_eq!(ids(&listed), [&parent.id]);
    let hits = fx.engine.search("parser", 20).unwrap();
    assert!(hits.iter().all(|hit| hit.item.thread_id == parent.id));
    assert!(
        fx.engine.create_side_chat(&side.id, "Deeper").is_err(),
        "side chats do not nest"
    );

    // Its first prompt carries T3 Code's framing and the parent's history.
    let plan = fx
        .engine
        .begin_turn(&side.id, &fx.a, "and why", false)
        .unwrap();
    assert!(plan.prompt_text.contains(SIDE_CHAT_FRAMING));
    assert!(plan.prompt_text.contains("which parser do we use"));
    assert!(
        !fx.engine
            .thread_view(&parent.id)
            .unwrap()
            .items
            .iter()
            .any(|item| item.text == "and why")
    );
}

#[test]
fn a_side_chat_of_a_working_chat_has_nothing_left_unfinished() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::ProjectRoot);
    fx.engine
        .begin_turn(&parent.id, &fx.a, "still going", false)
        .unwrap();
    let side = fx.engine.create_side_chat(&parent.id, "Side").unwrap();
    let items = fx.engine.thread_view(&side.id).unwrap().items;
    assert!(!items.is_empty());
    assert!(
        items
            .iter()
            .all(|item| item.status != ItemStatus::InProgress)
    );
}

#[test]
fn only_a_side_chat_nobody_wrote_in_is_thrown_away() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&parent, &fx.a, "hello");
    assert!(!fx.engine.delete_unused_side_chat(&parent.id).unwrap());

    let unused = fx.engine.create_side_chat(&parent.id, "Side").unwrap();
    assert!(fx.engine.delete_unused_side_chat(&unused.id).unwrap());
    assert!(fx.engine.side_chats(&parent.id).unwrap().is_empty());
    assert!(fx.engine.side_chat_parent(&unused.id).unwrap().is_none());

    let used = fx.engine.create_side_chat(&parent.id, "Side").unwrap();
    driver.turn(&used, &fx.a, "a question");
    assert!(!fx.engine.delete_unused_side_chat(&used.id).unwrap());
    assert_eq!(ids(&fx.engine.side_chats(&parent.id).unwrap()), [&used.id]);
}

#[test]
fn a_side_chat_an_older_version_left_without_its_chat_is_listed() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&parent, &fx.a, "hello");
    let side = fx.engine.create_side_chat(&parent.id, "Side").unwrap();
    driver.turn(&side, &fx.a, "about ropes");
    fx.engine.store().delete_thread(&parent.id).unwrap();

    assert_eq!(ids(&fx.engine.threads(&fx.project.id).unwrap()), [&side.id]);
    assert!(fx.engine.side_chats_by_parent().unwrap().is_empty());
    assert!(!fx.engine.search("ropes", 20).unwrap().is_empty());
    // And is a chat like any other for the rest of the app too.
    assert!(fx.engine.side_chat_parent(&side.id).unwrap().is_none());
}

#[test]
fn a_chat_is_not_archived_under_a_side_chat_at_work() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::Worktree);
    let mut driver = fx.driver();
    driver.turn(&parent, &fx.a, "hello");
    let side = fx.engine.create_side_chat(&parent.id, "Side").unwrap();
    let workdir = fx.engine.workdir(&parent).unwrap();
    let set = |status| {
        let store = fx.engine.store();
        store
            .modify_thread(&side.id, |side| side.status = status)
            .unwrap();
    };
    let pr = perihelion_git::PullRequestInfo {
        host: perihelion_git::PrHost::GitHub,
        number: 1,
        title: String::new(),
        url: String::new(),
        state: "MERGED".into(),
        is_draft: false,
        head_branch: String::new(),
        base_branch: String::new(),
        head_sha: String::new(),
        ended_at: String::new(),
    };

    set(ThreadStatus::Running);
    let error = fx.engine.archive_thread(&parent.id, true).unwrap_err();
    assert!(error.to_string().contains("“Side” is at work"), "{error}");
    let verdict = fx.engine.archive_merged_thread(&parent.id, &pr).unwrap();
    assert_eq!(verdict, perihelion_engine::MergedCleanup::Busy);
    assert!(workdir.is_dir());
    assert_eq!(ids(&fx.engine.side_chats(&parent.id).unwrap()), [&side.id]);

    set(ThreadStatus::Idle);
    fx.engine.archive_thread(&parent.id, true).unwrap();
    assert!(!workdir.exists());
}

#[test]
fn a_side_chat_archived_by_itself_is_among_the_archived() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&parent, &fx.a, "hello");
    let side = fx.engine.create_side_chat(&parent.id, "Side").unwrap();

    fx.engine.archive_thread(&side.id, false).unwrap();
    let archived = || fx.engine.archived_threads(&fx.project.id).unwrap();
    assert_eq!(ids(&archived()), [&side.id]);
    fx.engine.unarchive_thread(&side.id).unwrap();
    assert!(archived().is_empty());
    assert_eq!(ids(&fx.engine.side_chats(&parent.id).unwrap()), [&side.id]);
}

#[test]
fn side_chats_are_archived_restored_and_deleted_with_their_chat() {
    let fx = Fixture::new();
    let parent = fx.thread("Parent", Isolation::Worktree);
    let mut driver = fx.driver();
    driver.turn(&parent, &fx.a, "hello");
    let side = fx.engine.create_side_chat(&parent.id, "Side").unwrap();
    let workdir = fx.engine.workdir(&parent).unwrap();
    let status = |id| {
        fx.engine
            .store()
            .get_thread(id)
            .unwrap()
            .map(|thread| thread.status)
    };

    fx.engine.archive_thread(&parent.id, false).unwrap();
    assert_eq!(status(&side.id), Some(ThreadStatus::Archived));
    assert!(fx.engine.side_chats(&parent.id).unwrap().is_empty());
    assert!(
        fx.engine
            .archived_threads(&fx.project.id)
            .unwrap()
            .iter()
            .all(|thread| thread.id == parent.id)
    );
    fx.engine.unarchive_thread(&parent.id).unwrap();
    assert_eq!(status(&side.id), Some(ThreadStatus::Idle));

    // Deleting the side chat alone never takes the folder, asked for or not.
    let second = fx.engine.create_side_chat(&parent.id, "Second").unwrap();
    fx.engine.delete_thread(&second.id, true).unwrap();
    assert!(workdir.is_dir());

    fx.engine.delete_thread(&parent.id, true).unwrap();
    assert_eq!(status(&side.id), None);
    assert!(!workdir.exists(), "the chat's own worktree still goes");
}
