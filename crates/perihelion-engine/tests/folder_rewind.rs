//! A chat's folder of several repositories below a repository of the user's, such as
//! dotfiles at home: nothing of Perihelion's may act on that one.

mod common;

use common::{Driver, Fixture, demo_choices, git, of_kind};
use perihelion_core::ItemKind;
use perihelion_engine::{Engine, Isolation};

#[test]
fn a_folder_worktree_never_restores_the_repository_around_the_data_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap().join("home");
    let repo = |dir: &std::path::Path| {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.txt"), "committed\n").unwrap();
        git(dir, &["add", "a.txt"]);
        let who = ["-c", "user.name=t", "-c", "user.email=t@t"];
        git(dir, &[&who[..], &["commit", "-qm", "one"]].concat());
    };
    repo(&home);
    let shop = home.join("shop");
    repo(&shop.join("api"));
    repo(&shop.join("packages/web"));
    let data_dir = home.join("data");
    let engine = Engine::in_memory(&data_dir).unwrap();
    let project = engine.add_project(&shop).unwrap();
    let found = engine.scan_repositories(&project.id).unwrap();
    engine.apply_discovered(&project.id, &found).unwrap();
    let (a, b) = demo_choices(&engine);
    let fx = Fixture {
        _tmp: tmp,
        data_dir,
        engine,
        project,
        project_dir: shop,
        a,
        b,
    };
    let chat = fx.thread("Shop", Isolation::Worktree);
    let workdir = fx.engine.workdir(&chat).unwrap();
    assert!(workdir.join("api/a.txt").is_file() && !workdir.join("api").is_symlink());
    let mut driver: Driver = fx.driver();
    driver.turn(&chat, &fx.a, "please edit the readme");
    assert_eq!(git(&home, &["for-each-ref", "refs/perihelion/"]), "");
    // Git stops at the folder, also below it and for whatever runs there.
    for dir in [workdir.clone(), workdir.join("packages")] {
        assert!(perihelion_git::Repo::discover(&dir).is_err(), "{dir:?}");
    }

    std::fs::write(home.join("a.txt"), "edited\n").unwrap();
    std::fs::write(home.join("thesis.txt"), "years of work\n").unwrap();
    let kept = || {
        assert_eq!(
            std::fs::read_to_string(home.join("a.txt")).unwrap(),
            "edited\n"
        );
        assert!(home.join("thesis.txt").is_file());
    };
    // A snapshot of the outer repository, as an earlier build took it.
    let snapshot = perihelion_git::create_checkpoint(&home, "before").unwrap();
    std::fs::write(home.join("later.txt"), "later\n").unwrap();
    let view = fx.engine.thread_view(&chat.id).unwrap();
    let message = of_kind(&view.items, ItemKind::UserMessage)[0].id.clone();
    // Also with the boundary gone, the engine's ways in refuse, and put it back.
    for round in ["as made", "boundary removed"] {
        if round == "boundary removed" {
            std::fs::remove_file(workdir.join(".git")).unwrap();
        }
        let blocker = fx.engine.file_rewind_blocker(&chat.id, &message).unwrap();
        assert!(
            blocker.is_some_and(|why| why.contains("not a git repository")),
            "{round}"
        );
        assert!(
            fx.engine.rewind_thread(&chat.id, &message, true).is_err(),
            "{round}"
        );
        assert!(
            fx.engine
                .restore_checkpoint(&chat.id, &snapshot.id)
                .is_err(),
            "{round}"
        );
        // The review panel's restore runs Git in the folder itself.
        assert!(
            perihelion_git::restore_checkpoint(&workdir, &snapshot.id).is_err(),
            "{round}"
        );
        kept();
        assert!(home.join("later.txt").is_file(), "{round}");
    }

    // The boundary goes with the folder, once nothing of the agent's is left in it.
    let _ = std::fs::remove_file(workdir.join("PERIHELION_MOCK.md"));
    let left = fx.engine.delete_thread(&chat.id, true).unwrap();
    assert!(left.is_empty(), "{left:?}");
    assert!(!workdir.exists());
}
