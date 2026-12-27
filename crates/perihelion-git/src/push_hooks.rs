//! What a push would run, for the cards that ask to allow it. Only looks.

use std::path::Path;

use crate::Result;
use crate::git::Git;

/// Characters of a name from the repository that are shown.
const SHOWN_CHARS: usize = 120;

/// Whether the shell command pushes, or opens a pull request (which pushes), with the
/// repository's hooks.
// shortcut: a push inside another shell's `-c "…"` is not seen; parse the quotes if agents do that.
pub fn asks_to_push(command: &str) -> bool {
    command.split([';', '&', '|', '\n', '(', ')']).any(|part| {
        let mut words = part
            .split_whitespace()
            .map(|word| word.trim_matches(['`', '"', '\'']))
            // `NAME=value git push`.
            .skip_while(|word| {
                (word.contains('=') && !word.starts_with('-'))
                    || matches!(*word, "sudo" | "command" | "exec" | "time")
            });
        let mut program = words.next().and_then(program_name);
        // `env -u X NAME=value git push`.
        if program == Some("env") {
            program = loop {
                match words.next() {
                    Some("-u" | "-C") => {
                        words.next();
                    }
                    Some(word) if word.starts_with('-') || word.contains('=') => {}
                    word => break word.and_then(program_name),
                }
            };
        }
        match program {
            Some("git") => {
                while let Some(word) = words.next() {
                    match word {
                        "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => {
                            words.next();
                        }
                        flag if flag.starts_with('-') => {}
                        subcommand => {
                            return subcommand == "push"
                                && !words.any(|word| word == "--no-verify");
                        }
                    }
                }
                false
            }
            Some("gh" | "glab") => {
                // The repository may be named before or between the words.
                let mut named = std::iter::from_fn(|| {
                    loop {
                        match words.next()? {
                            "-R" | "--repo" => {
                                words.next();
                            }
                            flag if flag.starts_with('-') => {}
                            word => return Some(word),
                        }
                    }
                });
                matches!(named.next(), Some("pr" | "mr"))
                    && matches!(named.next(), Some("create" | "new"))
            }
            _ => false,
        }
    })
}

fn program_name(word: &str) -> Option<&str> {
    word.rsplit('/').next()
}

/// Git runs these around a push: `pre-push`, and `reference-transaction` as it records the
/// pushed ref.
const PUSH_HOOKS: [&str; 2] = ["pre-push", "reference-transaction"];

/// What husky 9 installs as every hook: it sources `h` beside it, which starts the script of
/// the hook's name one directory up. All three are what the user allows.
const HUSKY_SHIM: &str = "#!/usr/bin/env sh\n. \"$(dirname \"$0\")/h\"";

/// What a push from a checkout runs on this computer. Two of them are equal only when nothing
/// that would run has changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushHooks {
    /// The hook files, relative to the checkout when inside it, made printable.
    pub files: Vec<String>,
    /// The hooks Git's configuration defines: name and command, made printable, each whole.
    pub commands: Vec<(String, String)>,
    /// The bytes of the files and of the configured hooks, as they are.
    covered: Vec<Vec<u8>>,
}

/// The hooks a push from `dir` runs: the files of the hooks folder, `core.hooksPath` too, and
/// `hook.<name>.command` of Git's configuration. `None` for none.
///
/// # Errors
/// When `dir` is not in a repository, or a hook or the configuration cannot be read.
pub fn push_hooks(dir: &Path) -> Result<Option<PushHooks>> {
    let top = Git::new(dir, ["rev-parse", "--show-toplevel"])
        .run()?
        .text();
    let top = Path::new(&top);
    let folder = Git::new(top, ["rev-parse", "--git-path", "hooks"])
        .run()?
        .text();
    let folder = top.join(folder);
    let mut hooks = PushHooks {
        files: Vec::new(),
        commands: Vec::new(),
        covered: Vec::new(),
    };
    for name in PUSH_HOOKS {
        let file = folder.join(name);
        let Some(contents) = read_hook(&file, true)? else {
            continue;
        };
        hooks.files.push(shown(
            &file.strip_prefix(top).unwrap_or(&file).to_string_lossy(),
        ));
        let shim = String::from_utf8_lossy(&contents).replace("\r\n", "\n");
        hooks.covered.push(contents);
        if shim.trim() == HUSKY_SHIM {
            let above = folder.parent().map(|above| above.join(name));
            for named in std::iter::once(folder.join("h")).chain(above) {
                hooks.covered.extend(read_hook(&named, false)?);
            }
        }
    }
    for hook in configured_hooks(top)? {
        if !hook.events.is_empty() {
            for part in [&hook.name, &hook.command, &hook.events.join(",")] {
                hooks.covered.push(part.clone().into_bytes());
            }
            hooks
                .commands
                .push((printable(&hook.name), printable(&hook.command)));
        }
    }
    Ok((!hooks.files.is_empty() || !hooks.commands.is_empty()).then_some(hooks))
}

/// The file's contents. `None` when there is no such file, or `runnable` and Git would skip it.
fn read_hook(file: &Path, runnable: bool) -> Result<Option<Vec<u8>>> {
    use std::io::ErrorKind;
    let meta = match std::fs::metadata(file) {
        Ok(meta) => meta,
        // A hooks path that is not a folder, such as `/dev/null`, holds no hook either.
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    // Git runs only a file, and on Unix only an executable one.
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = true;
    if !meta.is_file() || runnable && !executable {
        return Ok(None);
    }
    Ok(Some(std::fs::read(file)?))
}

/// A `hook.<name>` section of Git's configuration. Git 2.54 and later run these beside the
/// hook files.
pub(crate) struct ConfiguredHook {
    pub name: String,
    command: String,
    /// The points of a push that start it; empty for none.
    events: Vec<String>,
}

/// Every hook Git's configuration defines, from all of its files and what they include.
pub(crate) fn configured_hooks(dir: &Path) -> Result<Vec<ConfiguredHook>> {
    let listed = Git::new(
        dir,
        [
            "config",
            "--null",
            "--get-regexp",
            // `[hook ""]` and a plain `[hook]` are one hook with an empty name, and Git runs it.
            r"^hook\.(.*\.)?(command|event|enabled)$",
        ],
    )
    // Git exits 1 when no key matches.
    .allow_exit(1)
    .run()?;
    // A name that is not kept as it is could not be switched off again.
    let listed = String::from_utf8(listed.stdout).map_err(|_| {
        crate::Error::InvalidInput("a `hook` entry of Git's configuration is not UTF-8".into())
    })?;
    let mut sections: Vec<(String, String, Vec<String>, bool)> = Vec::new();
    // One `key\nvalue` per record, or the key alone for one without a value.
    for record in listed.split('\0').filter(|r| !r.is_empty()) {
        let (key, value) = match record.split_once('\n') {
            Some((key, value)) => (key, Some(value)),
            None => (record, None),
        };
        let Some((name, variable)) = key
            .strip_prefix("hook.")
            .map(|rest| rest.rsplit_once('.').unwrap_or(("", rest)))
        else {
            continue;
        };
        let at = match sections.iter().position(|section| section.0 == name) {
            Some(at) => at,
            None => {
                sections.push((name.to_owned(), String::new(), Vec::new(), false));
                sections.len() - 1
            }
        };
        let section = &mut sections[at];
        match variable {
            "command" => section.1 = value.unwrap_or_default().to_owned(),
            // Only what Git surely reads as false turns a hook off here.
            "enabled" => {
                section.3 = value.is_some_and(|value| {
                    ["false", "no", "off", "0", ""].contains(&value.to_ascii_lowercase().as_str())
                });
            }
            // An empty value clears the events before it; a missing one counts as any.
            _ if value == Some("") => section.2.clear(),
            _ => section.2.push(value.unwrap_or(PUSH_HOOKS[0]).to_owned()),
        }
    }
    Ok(sections
        .into_iter()
        // `hook.<event>.enabled` alone switches an event and is no hook.
        .filter(|(_, command, events, _)| !command.is_empty() || !events.is_empty())
        .map(|(name, command, mut events, off)| {
            events.retain(|event| !off && PUSH_HOOKS.contains(&event.as_str()));
            ConfiguredHook {
                name,
                command,
                events,
            }
        })
        .collect())
}

/// `text` on one line, without characters that hide or reorder it.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                '\u{fffd}'
            }
            c if c.is_control() => '\u{fffd}',
            c => c,
        })
        .collect()
}

/// `text` [`printable`], the end kept when long.
fn shown(text: &str) -> String {
    let clean: Vec<char> = printable(text).chars().collect();
    match clean.len().checked_sub(SHOWN_CHARS) {
        Some(over) if over > 0 => std::iter::once('…')
            .chain(clean[over + 1..].iter().copied())
            .collect(),
        _ => clean.into_iter().collect(),
    }
}
