use std::process::Command;

use perihelion_core::{ProviderSession, ProviderSessionId, Run, RunId, RunStatus, Thread};

use super::*;
use crate::settings::RuntimeMode;
use crate::worktree_setup::ProjectConfig;
use crate::{CleanupScope, Isolation, WorkspaceChoice, is_folder_worktree_root};

/// A worktree of each chosen repository, at its place in the project. Run
/// again it checks out the branch that is there.
const CREATE: &str = r#"for repo in $PERIHELION_WORKTREE_REPOSITORIES; do
  at="$PERIHELION_WORKTREE_PROJECT_PATH/${repo#"$PERIHELION_PROJECT_ROOT"/}"
  git -C "$repo" worktree add -q "$at" "$PERIHELION_WORKTREE_BRANCH" 2>/dev/null \
    || git -C "$repo" worktree add -q -b "$PERIHELION_WORKTREE_BRANCH" "$at" || exit 1
done"#;

/// Takes the chat's whole folder, as many do.
const REMOVE: &str = r#"rm -rf "$PERIHELION_WORKTREE_ROOT"
for repo in $PERIHELION_WORKTREE_REPOSITORIES; do git -C "$repo" worktree prune; done"#;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

struct Shop {
    tmp: tempfile::TempDir,
    engine: Engine,
    project: Project,
    root: PathBuf,
}

const REPOS: [&str; 2] = ["api", "packages/web"];

/// A plain folder holding `api`, `packages/web` and a file.
fn shop() -> Shop {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("shop");
    for repo in REPOS {
        let dir = root.join(repo);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-qm", "one"]);
    }
    std::fs::write(root.join("todo.txt"), "todo\n").unwrap();
    let root = root.canonicalize().unwrap();
    let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
    let project = engine.add_project(&root).unwrap();
    let found = engine.scan_repositories(&project.id).unwrap();
    engine.apply_discovered(&project.id, &found).unwrap();
    Shop {
        tmp,
        engine,
        project,
        root,
    }
}

impl Shop {
    fn declare(&self, create: &str, remove: Option<&str>) {
        let config = serde_json::json!({"worktreeLayout": {"create": create, "remove": remove}});
        std::fs::write(self.root.join("perihelion.json"), config.to_string()).unwrap();
    }

    fn allow(&self) {
        let fingerprint = ProjectConfig::load(&self.root).unwrap().fingerprint();
        self.engine
            .trust_project_scripts(&self.project.id, &fingerprint)
            .unwrap();
    }

    fn laid(&self, create: &str, remove: Option<&str>) {
        self.declare(create, remove);
        self.allow();
    }

    fn chat(&self) -> Result<Thread> {
        self.engine
            .create_thread(&self.project.id, "t", Isolation::Worktree)
    }

    /// A chat and the project's folder in it.
    fn made(&self) -> (Thread, PathBuf) {
        let chat = self.chat().unwrap();
        let dir = PathBuf::from(chat.worktree_path.clone().unwrap());
        (chat, dir)
    }

    fn worktrees(&self, repo: &str) -> usize {
        git(&self.root.join(repo), &["worktree", "list"])
            .lines()
            .count()
            - 1
    }

    /// No worktree, no branch and no chat folder is left, and the project is
    /// as it was.
    fn assert_nothing_made(&self, why: &str) {
        for repo in REPOS {
            assert_eq!(self.worktrees(repo), 0, "{why}: {repo}");
            let branches = ["branch", "--format=%(refname:short)"];
            assert_eq!(git(&self.root.join(repo), &branches), "main", "{why}");
            assert!(self.root.join(repo).join("a.txt").is_file(), "{why}");
        }
        assert!(self.root.join("todo.txt").is_file(), "{why}");
        let folders = self.tmp.path().join("data/worktrees/shop");
        let left = std::fs::read_dir(folders).map_or(0, |all| all.count());
        assert_eq!(left, 0, "{why}");
    }
}

#[test]
fn the_command_lays_out_a_folder_of_several_repositories() {
    let shop = shop();
    let seen = shop.tmp.path().join("seen");
    shop.laid(
        &format!(
            "echo \"$PERIHELION_WORKTREE_ROOT|$PERIHELION_WORKTREE_PROJECT_PATH|\
             $PERIHELION_WORKTREE_BRANCH\" > {0}\n\
             echo \"$PERIHELION_WORKTREE_REPOSITORIES\" >> {0}\n{CREATE}",
            seen.display()
        ),
        Some(REMOVE),
    );
    let (chat, dir) = shop.made();
    let root = layout_root(&dir).unwrap().to_path_buf();
    let branch = chat.branch.clone().unwrap();

    let seen = std::fs::read_to_string(&seen).unwrap();
    let lines: Vec<&str> = seen.lines().collect();
    assert_eq!(
        lines[0],
        format!("{}|{}|{branch}", root.display(), dir.display())
    );
    let chosen: Vec<String> = REPOS
        .iter()
        .map(|repo| shop.root.join(repo).display().to_string())
        .collect();
    assert_eq!(lines[1..], chosen);
    for repo in REPOS {
        assert!(dir.join(repo).join(".git").is_file(), "{repo}");
        assert_eq!(
            git(&dir.join(repo), &["branch", "--show-current"]),
            branch,
            "{repo}"
        );
    }
    // Nothing of the project's is linked in.
    assert!(!dir.join("todo.txt").exists() && !dir.join("todo.txt").is_symlink());
    assert!(is_folder_worktree_root(&dir));
    let found: Vec<PathBuf> = (shop.engine.thread_repos(&chat).unwrap())
        .into_iter()
        .map(|repo| repo.path)
        .collect();
    assert_eq!(found, REPOS.map(|repo| dir.join(repo)));
    assert_eq!(shop.engine.thread_worktrees(&chat).unwrap().len(), 3);

    // What a turn changed is found in the repositories.
    assert!(shop.engine.checkpoint_turn(&chat, &dir, 1).is_empty());
    let session = ProviderSession {
        id: ProviderSessionId::generate(),
        thread_id: chat.id.clone(),
        provider: "claude-code".into(),
        account_id: None,
        model: "opus".into(),
        native_session_id: None,
        last_completed_run_ordinal: 1,
        context_window: None,
        used_tokens: None,
        cost_micros: None,
        native_cost_micros: None,
        cost_currency: None,
        created_at: 1,
    };
    shop.engine.store().upsert_session(&session).unwrap();
    let run = Run {
        id: RunId::generate(),
        thread_id: chat.id.clone(),
        ordinal: 1,
        session_id: session.id,
        status: RunStatus::Completed,
        started_at: 1,
        finished_at: Some(2),
    };
    shop.engine.store().insert_run(&run).unwrap();
    std::fs::write(dir.join("packages/web/a.txt"), "changed\n").unwrap();
    let changed = shop.engine.repo_turn_changes(&chat.id).unwrap().unwrap();
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert_eq!(changed[0].root, dir.join("packages/web"));
    git(&dir.join("packages/web"), &["checkout", "-q", "a.txt"]);

    let kept = shop.engine.delete_thread(&chat.id, true).unwrap();
    assert!(kept.is_empty(), "{kept:?}");
    assert!(!root.exists());
    shop.assert_originals_and_no_worktrees();
}

impl Shop {
    fn assert_originals_and_no_worktrees(&self) {
        for repo in REPOS {
            assert_eq!(self.worktrees(repo), 0, "{repo}");
            assert!(self.root.join(repo).join("a.txt").is_file());
        }
        assert!(self.root.join("todo.txt").is_file());
    }
}

#[test]
fn what_create_leaves_wrong_is_refused_and_taken_back() {
    let shop = shop();
    let outside = shop.tmp.path().join("outside");
    let api = "\"$PERIHELION_WORKTREE_PROJECT_PATH/api\"";
    let web = "git -C \"$PERIHELION_PROJECT_ROOT/packages/web\" worktree add -q \
               -b \"$PERIHELION_WORKTREE_BRANCH\" \
               \"$PERIHELION_WORKTREE_PROJECT_PATH/packages/web\"";
    let on_api = format!(
        "git -C \"$PERIHELION_PROJECT_ROOT/api\" worktree add -q \
         -b \"$PERIHELION_WORKTREE_BRANCH\" {api}"
    );
    let cases = [
        ("true".to_owned(), "left no folder at"),
        // One of the chosen repositories is missing; a file it made goes too.
        (
            format!("{on_api} && echo x > \"$PERIHELION_WORKTREE_ROOT/made.txt\""),
            "left no worktree at",
        ),
        // Another branch.
        (
            format!(
                "{web} && git -C \"$PERIHELION_PROJECT_ROOT/api\" worktree add -q -b other {api}"
            ),
            "on the branch",
        ),
        // A link that leads out of the chat's folder.
        (
            format!(
                "{web} && git -C \"$PERIHELION_PROJECT_ROOT/api\" worktree add -q \
                 -b \"$PERIHELION_WORKTREE_BRANCH\" {0} && ln -s {0} {api}",
                outside.display()
            ),
            "is not a Git worktree of",
        ),
        // A worktree where none belongs.
        (
            format!(
                "{CREATE}\ngit -C \"$PERIHELION_PROJECT_ROOT/api\" worktree add -q -b extra \
                 \"$PERIHELION_WORKTREE_ROOT/elsewhere\""
            ),
            "belongs at",
        ),
    ];
    for (create, words) in cases {
        shop.laid(&create, None);
        let error = shop.chat().unwrap_err().to_string();
        assert!(error.contains(words), "{create}: {error}");
        // What is outside the chat's folder is not the command's to lose.
        if outside.exists() {
            git(
                &shop.root.join("api"),
                &["worktree", "remove", "--force", outside.to_str().unwrap()],
            );
        }
        for repo in REPOS {
            let branches = git(
                &shop.root.join(repo),
                &["branch", "--format=%(refname:short)"],
            );
            for extra in branches.lines().filter(|name| *name != "main") {
                git(&shop.root.join(repo), &["branch", "-qD", extra]);
            }
        }
        shop.assert_nothing_made(&create);
    }
}

/// A repository the command made is not deleted with the rest: it may be the
/// only one of its kind.
#[test]
fn a_clone_is_refused_and_stays() {
    let shop = shop();
    let create = "git clone -q \"$PERIHELION_PROJECT_ROOT/api\" \
         \"$PERIHELION_WORKTREE_PROJECT_PATH/api\" && git -C \
         \"$PERIHELION_PROJECT_ROOT/packages/web\" worktree add -q \
         -b \"$PERIHELION_WORKTREE_BRANCH\" \"$PERIHELION_WORKTREE_PROJECT_PATH/packages/web\"";
    shop.laid(create, None);
    let error = shop.chat().unwrap_err().to_string();
    assert!(error.contains("is not a Git worktree of"), "{error}");
    assert_eq!(shop.worktrees("api") + shop.worktrees("packages/web"), 0);
    let folders = shop.tmp.path().join("data/worktrees/shop");
    let left: Vec<PathBuf> = (std::fs::read_dir(folders).unwrap())
        .map(|entry| entry.unwrap().path())
        .collect();
    let leaf = left[0].file_name().unwrap().to_owned();
    assert!(left[0].join(leaf).join("api/.git").is_dir());
}

#[test]
fn only_the_allowed_text_runs_and_an_agent_needs_full_access() {
    let shop = shop();
    shop.declare(CREATE, None);
    let error = shop.chat().unwrap_err();
    assert!(matches!(error, Error::LayoutNotAllowed), "{error}");
    shop.assert_nothing_made("not allowed");

    shop.allow();
    let parent = (shop.engine)
        .create_thread(&shop.project.id, "p", Isolation::ProjectRoot)
        .unwrap();
    let ask = || {
        shop.engine
            .create_child_thread(&parent, "part", Isolation::Worktree)
    };
    shop.engine
        .set_chat_runtime_mode(&parent.id, RuntimeMode::ApprovalRequired)
        .unwrap();
    assert!(ask().unwrap_err().to_string().contains("Full access"));
    shop.engine
        .set_chat_runtime_mode(&parent.id, RuntimeMode::FullAccess)
        .unwrap();
    let child = ask().unwrap();
    let dir = shop.engine.workdir(&child).unwrap();
    assert!(dir.join("api/.git").is_file());
}

/// A setting of the command's beside the repositories.
const CREATE_MORE: &str =
    r#"printf generated > "$PERIHELION_WORKTREE_PROJECT_PATH/shop.code-workspace""#;

#[test]
fn a_folder_goes_with_remove_or_stays_whole() {
    let shop = shop();
    shop.laid(&format!("{CREATE}\n{CREATE_MORE}"), Some(REMOVE));

    // What `create` made goes with the rest.
    let (chat, dir) = shop.made();
    shop.engine.archive_thread(&chat.id, true).unwrap();
    assert!(!layout_root(&dir).unwrap().exists());

    // A file that exists only there keeps all of it.
    let (chat, dir) = shop.made();
    let notes = dir.join("packages/notes.md");
    std::fs::write(&notes, "only here").unwrap();
    let error = shop.engine.archive_thread(&chat.id, true).unwrap_err();
    assert!(error.to_string().contains("packages/notes.md"), "{error}");
    let kept = shop.engine.delete_thread(&chat.id, true).unwrap();
    assert!(!kept.is_empty());
    assert!(notes.is_file() && dir.join("api/.git").is_file());
    assert!(dir.join("packages/web/.git").is_file());

    // So does work in one checkout.
    let (chat, dir) = shop.made();
    std::fs::write(dir.join("api/new.txt"), "new").unwrap();
    assert!(shop.engine.archive_thread(&chat.id, true).is_err());
    assert!(dir.join("shop.code-workspace").is_file());
    assert!(dir.join("packages/web/.git").is_file());
}

#[test]
fn without_a_remove_command_the_checkouts_go_and_other_files_stay() {
    let shop = shop();
    shop.laid(&format!("{CREATE}\n{CREATE_MORE}"), None);
    let (chat, dir) = shop.made();
    // A link the chat made is not Perihelion's to take.
    std::os::unix::fs::symlink(&shop.root, dir.join("mine")).unwrap();
    let kept = shop.engine.delete_thread(&chat.id, true).unwrap();
    assert_eq!(kept, std::slice::from_ref(&dir));
    assert!(dir.join("shop.code-workspace").is_file());
    assert!(dir.join("mine").is_symlink());
    assert!(!dir.join("packages").exists() && !dir.join("api").exists());
    shop.assert_originals_and_no_worktrees();

    // With nothing else in it, the whole folder goes.
    shop.laid(CREATE, None);
    let (chat, dir) = shop.made();
    let kept = shop.engine.delete_thread(&chat.id, true).unwrap();
    assert!(kept.is_empty(), "{kept:?}");
    assert!(!layout_root(&dir).unwrap().exists());
}

impl Shop {
    /// "Remove unused worktrees", two days on.
    fn clean_up(&self) -> crate::CleanupReport {
        let at = perihelion_core::now_ms() + 48 * 60 * 60 * 1000;
        let plan = (self.engine)
            .plan_cleanup(CleanupScope::Unused, &[], at, &|_| Ok(None))
            .unwrap();
        let mut report = plan.report;
        for candidate in &plan.candidates {
            (self.engine)
                .remove_candidate(candidate, &[], at, &mut report)
                .unwrap();
        }
        report
    }

    /// A chat nobody uses any more, and the project's folder in it.
    fn archived(&self) -> PathBuf {
        let (chat, dir) = self.made();
        self.engine.archive_thread(&chat.id, false).unwrap();
        dir
    }
}

#[test]
fn the_clean_up_removes_a_laid_out_folder_but_never_work() {
    let shop = shop();
    shop.laid(CREATE, Some(REMOVE));
    let dir = shop.archived();
    std::fs::write(dir.join("packages/web/new.txt"), "new").unwrap();
    let report = shop.clean_up();
    assert!(dir.join("api/.git").is_file(), "{report:?}");
    std::fs::remove_file(dir.join("packages/web/new.txt")).unwrap();
    std::fs::write(dir.join("notes.md"), "only here").unwrap();
    let report = shop.clean_up();
    assert!(dir.join("api/.git").is_file(), "{report:?}");
    assert!(report.entries[0].reason.contains("notes.md"), "{report:?}");
    std::fs::remove_file(dir.join("notes.md")).unwrap();
    let report = shop.clean_up();
    assert!(!layout_root(&dir).unwrap().exists(), "{report:?}");
    shop.assert_originals_and_no_worktrees();
}

#[test]
fn the_clean_up_without_a_remove_command_leaves_what_is_not_a_checkout() {
    let shop = shop();
    shop.laid(CREATE, None);
    let dir = shop.archived();
    let report = shop.clean_up();
    assert!(!layout_root(&dir).unwrap().exists(), "{report:?}");

    shop.laid(&format!("{CREATE}\n{CREATE_MORE}"), None);
    let dir = shop.archived();
    let report = shop.clean_up();
    assert!(!dir.join("api").exists(), "{report:?}");
    assert!(dir.join("shop.code-workspace").is_file());
    let reason = &report.entries[0].reason;
    assert!(reason.contains("stays for the files in it"), "{report:?}");
    let report = shop.clean_up();
    let reason = &report.entries[0].reason;
    assert!(reason.contains("only files of its own"), "{report:?}");
    shop.assert_originals_and_no_worktrees();
}

#[test]
fn a_missing_folder_or_checkout_comes_back() {
    let shop = shop();
    let ran = shop.tmp.path().join("ran");
    let create = format!("echo x >> {}\n{CREATE}", ran.display());
    shop.laid(&create, Some(REMOVE));
    let runs = || std::fs::read_to_string(&ran).unwrap().lines().count();
    let (chat, dir) = shop.made();
    let branch = chat.branch.clone().unwrap();
    git(
        &dir.join("api"),
        &["commit", "-q", "--allow-empty", "-m", "mine"],
    );
    let mine = git(&dir.join("api"), &["rev-parse", "HEAD"]);
    assert!(!shop.engine.restorable_worktree(&chat.id));

    // One checkout.
    std::fs::remove_dir_all(dir.join("api")).unwrap();
    assert!(shop.engine.restorable_worktree(&chat.id));
    shop.engine.restore_worktree(&chat.id).unwrap();
    assert_eq!(git(&dir.join("api"), &["rev-parse", "HEAD"]), mine);
    assert_eq!(runs(), 2);

    // The whole folder, by the command.
    std::fs::remove_dir_all(layout_root(&dir).unwrap()).unwrap();
    shop.engine.restore_worktree(&chat.id).unwrap();
    assert_eq!(git(&dir.join("api"), &["rev-parse", "HEAD"]), mine);
    assert!(!dir.join("todo.txt").exists());
    assert_eq!(runs(), 3);

    // A command nobody allowed as it is now gives plain checkouts.
    std::fs::remove_dir_all(layout_root(&dir).unwrap()).unwrap();
    shop.declare(&format!("{create}\ntrue"), Some(REMOVE));
    shop.engine.restore_worktree(&chat.id).unwrap();
    assert_eq!(runs(), 3);
    for repo in REPOS {
        assert_eq!(git(&dir.join(repo), &["branch", "--show-current"]), branch);
    }
    assert!(dir.join("todo.txt").is_symlink());
}

#[test]
fn the_chosen_repositories_go_to_the_command() {
    let shop = shop();
    let seen = shop.tmp.path().join("seen");
    shop.laid(
        &format!(
            "echo \"$PERIHELION_WORKTREE_REPOSITORIES\" > {}\n{CREATE}",
            seen.display()
        ),
        None,
    );
    let chat = (shop.engine)
        .create_unstarted_thread(&shop.project.id, "t", Isolation::Worktree, false, None)
        .unwrap();
    assert!(matches!(
        shop.engine.workspace_choice(&chat.id).unwrap(),
        WorkspaceChoice::NewWorktree { .. }
    ));
    let api = shop.root.join("api").display().to_string();
    let key = format!("thread_repos_left_out.{}", chat.id.as_str());
    let left = serde_json::to_string(&[&api]).unwrap();
    shop.engine.store().set_setting(&key, &left).unwrap();
    use crate::{SetupStep::Checkout, StepState};
    let setup = crate::SetupProgress::new(&[Checkout]);
    let made = setup
        .watch(|| shop.engine.make_workspace(&chat.id, &Default::default()))
        .unwrap()
        .unwrap();
    assert_eq!(setup.state(Checkout), Some(StepState::Done));
    let dir = shop.engine.workdir(&made.thread).unwrap();
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap().trim(),
        shop.root.join("packages/web").display().to_string()
    );
    assert!(!dir.join("api").exists());
    // One added later is a plain worktree, and comes back like the rest.
    shop.engine
        .set_thread_repo(&chat.id, &api, true, &[])
        .unwrap();
    std::fs::remove_dir_all(dir.join("api")).unwrap();
    assert!(shop.engine.restorable_worktree(&chat.id));
}

#[test]
fn a_repository_checked_out_unasked_is_the_chats_and_one_outside_goes_beside() {
    let shop = shop();
    let lib = shop.tmp.path().join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    git(&lib, &["init", "-q", "-b", "main"]);
    git(&lib, &["commit", "-q", "--allow-empty", "-m", "one"]);
    shop.engine.link_repo(&shop.project.id, &lib).unwrap();
    // `lib` lies outside the project, so the script names its place itself, and
    // takes `api` whatever was chosen.
    let create = r#"for repo in $PERIHELION_WORKTREE_REPOSITORIES "$PERIHELION_PROJECT_ROOT/api"; do
  case "$repo" in
    "$PERIHELION_PROJECT_ROOT"/*) at="$PERIHELION_WORKTREE_PROJECT_PATH/${repo#"$PERIHELION_PROJECT_ROOT"/}" ;;
    *) at="$PERIHELION_WORKTREE_PROJECT_PATH+$(basename "$repo")" ;;
  esac
  [ -e "$at" ] || git -C "$repo" worktree add -q -b "$PERIHELION_WORKTREE_BRANCH" "$at" || exit 1
done"#;
    shop.laid(create, None);
    let chat = (shop.engine)
        .create_unstarted_thread(&shop.project.id, "t", Isolation::Worktree, false, None)
        .unwrap();
    let api = shop.root.join("api").display().to_string();
    let key = format!("thread_repos_left_out.{}", chat.id.as_str());
    let left = serde_json::to_string(&[&api]).unwrap();
    shop.engine.store().set_setting(&key, &left).unwrap();
    let made = (shop.engine)
        .make_workspace(&chat.id, &Default::default())
        .unwrap()
        .unwrap();
    let dir = shop.engine.workdir(&made.thread).unwrap();
    assert!(shop.engine.repos_left_out(&chat.id).unwrap().is_empty());
    let found: Vec<PathBuf> = (shop.engine.thread_repos(&made.thread).unwrap())
        .into_iter()
        .map(|repo| repo.path)
        .collect();
    let leaf = dir.file_name().unwrap().to_str().unwrap();
    let beside = dir.with_file_name(format!("{leaf}+lib"));
    assert!(found.contains(&beside), "{found:?}");
    assert!(found.contains(&dir.join("api")), "{found:?}");
    let kept = shop.engine.delete_thread(&chat.id, true).unwrap();
    assert!(kept.is_empty(), "{kept:?}");
    assert!(!layout_root(&dir).unwrap().exists());
}

/// A file of the command's in a folder of its own.
const CREATE_DOCS: &str = r#"mkdir -p "$PERIHELION_WORKTREE_PROJECT_PATH/docs/more"
printf one > "$PERIHELION_WORKTREE_PROJECT_PATH/docs/readme""#;

#[test]
fn what_is_new_or_changed_in_a_folder_of_the_commands_holds_it() {
    let shop = shop();
    shop.laid(&format!("{CREATE}\n{CREATE_DOCS}"), Some(REMOVE));

    // As it was made, whatever Finder adds.
    let (chat, dir) = shop.made();
    std::fs::write(dir.join("docs/.DS_Store"), "finder").unwrap();
    shop.engine.archive_thread(&chat.id, true).unwrap();
    assert!(!layout_root(&dir).unwrap().exists());

    // A new file, a changed one of the same size, a link, and a file made executable.
    let write = |path: &Path| std::fs::write(path, "two").unwrap();
    let link = |path: &Path| std::os::unix::fs::symlink("/", path).unwrap();
    let allow = |path: &Path| {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    for (path, change) in [
        ("docs/more/plan.md", &write as &dyn Fn(&Path)),
        ("docs/readme", &write),
        ("docs/to", &link),
        ("docs/readme", &allow),
    ] {
        let (chat, dir) = shop.made();
        change(&dir.join(path));
        let error = shop.engine.archive_thread(&chat.id, true).unwrap_err();
        assert!(error.to_string().contains("/docs"), "{path}: {error}");
        let report = shop.clean_up();
        assert!(dir.join(path).symlink_metadata().is_ok(), "{report:?}");
        assert!(
            !shop
                .engine
                .delete_thread(&chat.id, true)
                .unwrap()
                .is_empty()
        );
        assert!(dir.join(path).symlink_metadata().is_ok(), "{path}");
        assert!(dir.join("api/.git").is_file(), "{path}");
    }
}

#[test]
fn a_restore_keeps_what_it_could_not_bring_back_on_record() {
    let shop = shop();
    let ran = shop.tmp.path().join("ran");
    // The second time it makes only `web`, and says that all went well.
    let create = format!(
        "if [ -e {0} ]; then git -C \"$PERIHELION_PROJECT_ROOT/packages/web\" worktree add -q \
         \"$PERIHELION_WORKTREE_PROJECT_PATH/packages/web\" \"$PERIHELION_WORKTREE_BRANCH\"\n\
         exit 0\nfi\ntouch {0}\n{CREATE}",
        ran.display()
    );
    shop.laid(&create, None);
    let (chat, dir) = shop.made();
    let branch = chat.branch.clone().unwrap();
    std::fs::remove_dir_all(layout_root(&dir).unwrap()).unwrap();
    // The plain checkout of `api` fails too: its branch is taken.
    let api = shop.root.join("api");
    git(&api, &["worktree", "prune"]);
    git(&api, &["checkout", "-q", &branch]);
    assert!(shop.engine.restore_worktree(&chat.id).is_err());
    assert!(shop.engine.restorable_worktree(&chat.id));

    git(&api, &["checkout", "-q", "main"]);
    shop.engine.restore_worktree(&chat.id).unwrap();
    assert!(dir.join("api/.git").is_file());
}

#[test]
fn a_found_repository_with_a_clone_in_its_place_is_left_as_t3_does() {
    let shop = shop();
    shop.laid(CREATE, None);
    let (chat, dir) = shop.made();
    std::fs::remove_dir_all(dir.join("api")).unwrap();
    let api = shop.root.join("api");
    git(&dir, &["clone", "-q", api.to_str().unwrap(), "api"]);
    assert!(shop.engine.restorable_worktree(&chat.id));
    shop.engine.restore_worktree(&chat.id).unwrap();
    assert!(dir.join("api/.git").is_dir());
    assert!(!shop.engine.restorable_worktree(&chat.id));
    let found = shop.engine.thread_repos(&chat).unwrap();
    assert_eq!(found.len(), 1, "{:?}", found[0].path);
}

#[test]
fn a_deleted_checkout_on_another_branch_comes_back_on_the_chats() {
    let shop = shop();
    shop.laid(CREATE, None);
    let (chat, dir) = shop.made();
    let branch = chat.branch.clone().unwrap();
    let api = dir.join("api");
    let commit = |message: &str| {
        git(&api, &["commit", "-q", "--allow-empty", "-m", message]);
        git(&api, &["rev-parse", "HEAD"])
    };
    // Switched to a branch, then to none.
    for to in [
        &["switch", "-qc", "fix"][..],
        &["checkout", "-q", "--detach"],
    ] {
        git(&api, to);
        let mine = commit(to[0]);
        std::fs::remove_dir_all(&api).unwrap();
        shop.engine.restore_worktree(&chat.id).unwrap();
        assert_eq!(git(&api, &["branch", "--show-current"]), branch);
        let holding = git(&shop.root.join("api"), &["branch", "--contains", &mine]);
        assert!(!holding.is_empty(), "{to:?}: {mine} is on no branch");
    }
}

#[test]
fn the_links_of_a_plain_restore_do_not_keep_the_folder() {
    for remove in [Some(REMOVE), None] {
        let shop = shop();
        shop.laid(CREATE, remove);
        let (chat, dir) = shop.made();
        std::fs::remove_dir_all(layout_root(&dir).unwrap()).unwrap();
        // Restored while nobody had allowed the command as it is now.
        shop.declare(&format!("{CREATE}\ntrue"), remove);
        shop.engine.restore_worktree(&chat.id).unwrap();
        assert!(dir.join("todo.txt").is_symlink());
        shop.allow();
        let kept = shop.engine.delete_thread(&chat.id, true).unwrap();
        assert!(kept.is_empty(), "{remove:?}: {kept:?}");
        assert!(!layout_root(&dir).unwrap().exists(), "{remove:?}");
        shop.assert_originals_and_no_worktrees();
    }
}

#[test]
fn a_dropped_repository_leaves_the_record() {
    let shop = shop();
    shop.laid(CREATE, None);
    let (chat, dir) = shop.made();
    let api = shop.root.join("api").display().to_string();
    assert!(
        shop.engine
            .layout_repos(&dir)
            .unwrap()
            .unwrap()
            .contains(&api)
    );
    shop.engine
        .set_thread_repo(&chat.id, &api, false, &[])
        .unwrap();
    let recorded = shop.engine.layout_repos(&dir).unwrap().unwrap();
    assert_eq!(
        recorded,
        [shop.root.join("packages/web").display().to_string()]
    );
}

#[test]
fn a_branch_made_while_waiting_for_the_project_is_not_deleted() {
    let shop = shop();
    shop.laid("false", None);
    let root = shop.tmp.path().join("data/worktrees/shop/late");
    let turn = super::super::turn(&shop.project.id);
    let held = turn.lock().unwrap();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            let id = ThreadId::from("late".to_owned());
            let place = (&*root.join("late"), "mine");
            shop.engine
                .lay_out_folder(&shop.project, &id, place, None, None)
        });
        // Long enough for it to reach the wait.
        std::thread::sleep(std::time::Duration::from_millis(500));
        git(&shop.root.join("api"), &["branch", "mine"]);
        drop(held);
        assert!(waiting.join().unwrap().is_err());
    });
    git(&shop.root.join("api"), &["rev-parse", "--verify", "mine"]);
}

#[test]
fn what_appears_while_a_restore_runs_is_not_taken_for_the_commands() {
    let shop = shop();
    let late = shop.tmp.path().join("late");
    // Run again it makes what is missing, while someone writes in the folder.
    let create = format!(
        "[ -e \"$PERIHELION_WORKTREE_PROJECT_PATH/docs\" ] && sh {}\n\
         for repo in $PERIHELION_WORKTREE_REPOSITORIES; do\n\
         at=\"$PERIHELION_WORKTREE_PROJECT_PATH/${{repo#\"$PERIHELION_PROJECT_ROOT\"/}}\"\n\
         [ -e \"$at\" ] || git -C \"$repo\" worktree add -q \"$at\" \
         \"$PERIHELION_WORKTREE_BRANCH\" 2>/dev/null || git -C \"$repo\" worktree add -q -b \
         \"$PERIHELION_WORKTREE_BRANCH\" \"$at\" || exit 1\ndone\n{CREATE_DOCS}",
        late.display()
    );
    shop.laid(&create, Some(REMOVE));
    for path in ["docs/plan.md", "plan.md", "plans/one.md"] {
        let (chat, dir) = shop.made();
        let plan = dir.join(path);
        std::fs::write(
            &late,
            format!(
                "mkdir -p '{}'; echo mine > '{}'",
                plan.parent().unwrap().display(),
                plan.display()
            ),
        )
        .unwrap();
        std::fs::remove_dir_all(dir.join("api")).unwrap();
        shop.engine.restore_worktree(&chat.id).unwrap();
        assert!(dir.join("api/.git").is_file() && plan.is_file(), "{path}");
        assert!(shop.engine.archive_thread(&chat.id, true).is_err());
        assert!(plan.is_file(), "{path}");
    }
}

impl Shop {
    fn beside(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    /// Has Git run a program for each look at the checkout of `repo`, which
    /// notes the look.
    fn watched(&self, repo: &str) {
        let at = |name: &str| self.beside(name).display().to_string();
        let filter = format!(
            "cat\necho x >> '{0}'\n\
             [ \"$(wc -l < '{0}' | tr -d ' ')\" = \"$(cat '{1}')\" ] && sh '{2}'\ntrue\n",
            at("looks"),
            at("when"),
            at("write")
        );
        std::fs::write(self.beside("filter"), filter).unwrap();
        let repo = self.root.join(repo);
        std::fs::write(repo.join(".gitattributes"), "a.txt filter=late\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "filter"]);
        let run = format!("sh '{}'", at("filter"));
        git(&repo, &["config", "filter.late.clean", &run]);
    }

    /// Archives a new chat while someone writes `file` during look number
    /// `when` at `repo`. Returns the number of looks and where the file is.
    fn archive_written_to(
        &self,
        repo: &str,
        when: usize,
        file: &str,
    ) -> (Result<()>, usize, PathBuf) {
        let (chat, dir) = self.made();
        let file = dir.join(file);
        std::fs::write(self.beside("when"), when.to_string()).unwrap();
        let write = format!("echo mine > '{}'", file.display());
        std::fs::write(self.beside("write"), write).unwrap();
        // The same words anew, so that Git reads them each time.
        std::fs::write(dir.join(repo).join("a.txt"), "a\n").unwrap();
        std::fs::write(self.beside("looks"), "").unwrap();
        let done = self.engine.archive_thread(&chat.id, true);
        let looks = std::fs::read_to_string(self.beside("looks")).unwrap();
        (done.map(drop), looks.lines().count(), file)
    }
}

#[test]
fn what_is_written_while_git_looks_at_the_checkouts_stays() {
    let shop = shop();
    shop.watched("api");
    shop.laid(&format!("{CREATE}\n{CREATE_DOCS}"), Some(REMOVE));
    let (done, looks, _) = shop.archive_written_to("api", 0, "docs/plan.md");
    done.unwrap();
    assert!(looks > 0);
    let (done, _, plan) = shop.archive_written_to("api", looks, "docs/plan.md");
    assert!(plan.is_file(), "{done:?}");
    assert!(done.unwrap_err().to_string().contains("docs"));
}

#[test]
fn what_is_written_into_a_checkout_git_has_looked_at_stays() {
    let shop = shop();
    // Looked at after `api`.
    shop.watched("packages/web");
    shop.laid(CREATE, Some(REMOVE));
    let (done, looks, new) = shop.archive_written_to("packages/web", 1, "api/new.txt");
    assert!(new.is_file() && looks > 0, "{done:?}");
    assert!(done.is_err());
}

#[test]
fn what_no_restore_can_bring_back_does_not_run_the_command_each_time() {
    let shop = shop();
    shop.laid(CREATE, None);
    let (chat, dir) = shop.made();

    // A folder that was moved away and linked back.
    let moved = shop.tmp.path().join("moved");
    std::fs::rename(dir.join("packages"), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, dir.join("packages")).unwrap();
    let error = shop.engine.restore_worktree(&chat.id).unwrap_err();
    assert!(error.to_string().contains("is in the way"), "{error}");
    std::fs::remove_file(dir.join("packages")).unwrap();
    std::fs::rename(&moved, dir.join("packages")).unwrap();

    // A repository that was started anew.
    let api = shop.root.join("api");
    std::fs::remove_dir_all(dir.join("api")).unwrap();
    assert!(shop.engine.restorable_worktree(&chat.id));
    std::fs::remove_dir_all(api.join(".git")).unwrap();
    git(&api, &["init", "-q", "-b", "main"]);
    assert!(!shop.engine.restorable_worktree(&chat.id));
}

#[test]
fn the_links_around_a_repository_added_later_do_not_keep_the_folder() {
    let shop = shop();
    let deep = shop.root.join("x/y/deep");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(shop.root.join("x/note"), "note").unwrap();
    shop.laid(CREATE, Some(REMOVE));
    let (chat, dir) = shop.made();
    std::fs::remove_dir_all(layout_root(&dir).unwrap()).unwrap();
    shop.declare(&format!("{CREATE}\ntrue"), Some(REMOVE));
    shop.engine.restore_worktree(&chat.id).unwrap();
    assert!(dir.join("x").is_symlink());

    git(&deep, &["init", "-q", "-b", "main"]);
    git(&deep, &["commit", "-q", "--allow-empty", "-m", "one"]);
    let repo = shop.engine.link_repo(&shop.project.id, &deep).unwrap();
    shop.engine
        .set_thread_repo(&chat.id, &repo.root_path, true, &[])
        .unwrap();
    assert!(dir.join("x/y/deep/.git").is_file() && dir.join("x/note").is_symlink());
    shop.allow();
    shop.engine.archive_thread(&chat.id, true).unwrap();
    assert!(!layout_root(&dir).unwrap().exists());
    assert!(shop.root.join("x/note").is_file());
}

#[test]
fn a_detached_checkout_leaves_no_branch_for_a_commit_that_has_one() {
    let shop = shop();
    shop.laid(CREATE, None);
    let (chat, dir) = shop.made();
    let api = shop.root.join("api");
    git(&api, &["commit", "-q", "--allow-empty", "-m", "newer"]);
    git(&dir.join("api"), &["checkout", "-q", "--detach", "main"]);
    let branches = || git(&api, &["branch", "--format=%(refname:short)"]);
    let before = branches();
    std::fs::remove_dir_all(dir.join("api")).unwrap();
    shop.engine.restore_worktree(&chat.id).unwrap();
    assert_eq!(branches(), before);
}

#[test]
fn what_finder_leaves_does_not_make_a_restore_hold_the_folder() {
    let shop = shop();
    shop.laid(&format!("{CREATE}\n{CREATE_DOCS}"), Some(REMOVE));
    let (chat, dir) = shop.made();
    let root = layout_root(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(root.join(".DS_Store"), "finder").unwrap();
    shop.engine.restore_worktree(&chat.id).unwrap();
    assert!(dir.join("docs/readme").is_file());
    shop.engine.archive_thread(&chat.id, true).unwrap();
    assert!(!root.exists());
}
