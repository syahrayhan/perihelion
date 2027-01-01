//! A chat's folder of several repositories below a repository of the user's, such as
//! dotfiles at home: nothing of Perihelion's may act on that one.

mod common;

use common::{Driver, Fixture, demo_choices, git, of_kind};
use perihelion_core::{ItemId, ItemKind, Thread};
use perihelion_engine::{Engine, Isolation};

fn commit(dir: &std::path::Path, message: &str) {
    let who = ["-c", "user.name=t", "-c", "user.email=t@t"];
    git(dir, &[&who[..], &["commit", "-qm", message]].concat());
}

/// A repository at `dir` with `a.txt` committed.
fn repo(dir: &std::path::Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a.txt"), "committed\n").unwrap();
    git(dir, &["add", "a.txt"]);
    commit(dir, "one");
}

/// A project of two repositories below a repository at `home`, the data folder in it too.
fn shop_below_home() -> (Fixture, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap().join("home");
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
    (fx, home)
}

#[test]
fn a_folder_worktree_never_restores_the_repository_around_the_data_folder() {
    let (fx, home) = shop_below_home();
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

/// A project in a repository at `home`: its folder, a chat in the current checkout and the
/// message of one mock turn.
fn turn_in(tmp: tempfile::TempDir, project_dir: std::path::PathBuf) -> (Fixture, Thread, ItemId) {
    let data_dir = tmp.path().join("data");
    let engine = Engine::in_memory(&data_dir).unwrap();
    let project = engine.add_project(&project_dir).unwrap();
    let (a, b) = demo_choices(&engine);
    let fx = Fixture {
        _tmp: tmp,
        data_dir,
        engine,
        project,
        project_dir,
        a,
        b,
    };
    let chat = fx.thread("Current", Isolation::ProjectRoot);
    fx.driver().turn(&chat, &fx.a, "please edit the readme");
    let view = fx.engine.thread_view(&chat.id).unwrap();
    let message = of_kind(&view.items, ItemKind::UserMessage)[0].id.clone();
    (fx, chat, message)
}

#[test]
fn a_folder_its_repository_does_not_track_is_never_restored() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap().join("home");
    repo(&home);
    let shop = home.join("shop");
    std::fs::create_dir_all(&shop).unwrap();
    std::fs::write(shop.join("list.txt"), "milk\n").unwrap();

    let (fx, chat, _) = turn_in(tmp, shop.clone());

    assert_eq!(git(&home, &["for-each-ref", "refs/perihelion/"]), "");
    // A snapshot as an earlier build took it.
    let snapshot = perihelion_git::create_checkpoint(&shop, "before").unwrap();
    std::fs::write(home.join("a.txt"), "edited\n").unwrap();
    std::fs::write(home.join("thesis.txt"), "years of work\n").unwrap();
    let panel = || {
        perihelion_git::restore_checkpoint(&shop, &snapshot.id)
            .map(drop)
            .map_err(|error| error.to_string())
    };
    for refused in [
        fx.engine
            .restore_checkpoint(&chat.id, &snapshot.id)
            .map_err(|error| error.to_string()),
        // The review panel's way in.
        panel(),
        // Git walks past an empty `.git` to the repository above.
        std::fs::create_dir(shop.join(".git"))
            .map_err(|error| error.to_string())
            .and_then(|()| panel()),
    ] {
        assert!(
            refused
                .unwrap_err()
                .contains("is not committed to the repository")
        );
    }
    assert_eq!(
        std::fs::read_to_string(home.join("a.txt")).unwrap(),
        "edited\n"
    );
    assert!(home.join("thesis.txt").is_file());
}

#[test]
fn a_tracked_package_is_still_snapshotted_and_restored() {
    let tmp = tempfile::tempdir().unwrap();
    let mono = tmp.path().canonicalize().unwrap().join("mono");
    repo(&mono);
    let package = mono.join("packages/a");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("lib.rs"), "one\n").unwrap();
    git(&mono, &["add", "-A"]);
    commit(&mono, "package");

    let (fx, chat, _) = turn_in(tmp, package.clone());

    let checkpoints = fx.engine.checkpoints(&chat.id).unwrap();
    std::fs::write(package.join("lib.rs"), "two\n").unwrap();
    fx.engine
        .restore_checkpoint(&chat.id, &checkpoints[0].id)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(package.join("lib.rs")).unwrap(),
        "one\n"
    );
}

#[test]
fn a_git_step_closes_the_folder_again_before_it_runs() {
    let (fx, home) = shop_below_home();
    let chat = fx.thread("Shop", Isolation::Worktree);
    let workdir = fx.engine.workdir(&chat).unwrap();
    std::fs::write(home.join("new.txt"), "new\n").unwrap();
    // Something took the boundary.
    std::fs::remove_file(workdir.join(".git")).unwrap();

    assert!(fx.engine.create_branch(&chat.id, "x", None).is_err());
    std::fs::remove_file(workdir.join(".git")).unwrap();
    assert!(fx.engine.commit_all(&chat.id, "all").is_err());

    assert_eq!(git(&home, &["branch", "--show-current"]), "main");
    assert_eq!(git(&home, &["log", "--format=%s"]), "one");
}
