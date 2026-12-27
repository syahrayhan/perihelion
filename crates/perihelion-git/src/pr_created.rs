//! The pull requests a shell command opened, read from its output as T3 Code does.

use std::collections::HashSet;

use crate::ItemRef;

/// Addresses of the pull requests `command` opened: ones on a line of their own in the
/// `output` of a command that ran `gh pr create` or `glab mr create`. One the command also
/// names, as `gh pr view 12` does, existed before it ran. More addresses than create
/// commands, or a command that lists pull requests, means something else printed some, so
/// none are taken.
pub fn created_pull_requests(command: &str, output: &str) -> Vec<ItemRef> {
    let (mut creates, mut gitlab, mut github) = (0, false, false);
    let Some((code, mut others)) = without_heredocs(script_of(command)) else {
        return Vec::new();
    };
    for segment in segments(&code) {
        let words: Vec<&str> = words_of(segment);
        match words.as_slice() {
            ["gh", "pr", "create" | "new", ..] => (creates, github) = (creates + 1, true),
            ["glab", "mr", "create" | "new", ..] => (creates, gitlab) = (creates + 1, true),
            ["gh", "pr", "list" | "status", ..]
            | ["gh", "search", "prs", ..]
            | ["gh" | "glab", "api", ..]
            | ["glab", "mr", "list", ..] => return Vec::new(),
            _ => {
                others.push_str(segment);
                others.push('\n');
            }
        }
    }
    if creates == 0 {
        return Vec::new();
    }
    let named: HashSet<u64> = others
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter_map(|word| word.parse().ok())
        .collect();
    let mut found: Vec<ItemRef> = Vec::new();
    for line in output.lines().map(str::trim) {
        // Only the host whose create command ran can have printed a new one.
        let of_host =
            (github && line.contains("/pull/")) || (gitlab && line.contains("/-/merge_requests/"));
        if !of_host || !line.starts_with("http") || line.contains(char::is_whitespace) {
            continue;
        }
        if let Some(item) = ItemRef::parse(line).filter(|item| !item.issue)
            && !named.contains(&item.number)
            && !found.contains(&item)
        {
            // Stops here, or a long output of addresses would take seconds to read.
            if found.len() == creates {
                return Vec::new();
            }
            found.push(item);
        }
    }
    found
}

/// The script of `sh -lc '…'`, which some agents run every command through.
fn script_of(command: &str) -> &str {
    let command = command.trim();
    let wrapped = command.split_once(" -lc ").or(command.split_once(" -c "));
    match wrapped {
        Some((shell, script)) if shell.ends_with("sh") && !shell.contains(' ') => {
            script.trim().trim_matches(['\'', '"'])
        }
        _ => command,
    }
}

/// The script without its heredoc bodies, which are text: an apostrophe in one would quote
/// the rest of the script. Also the bodies no create command opened, for what they name.
/// `None` when one never closes: what is text and what is code can't be told then.
fn without_heredocs(script: &str) -> Option<(String, String)> {
    let lines: Vec<&str> = script.lines().collect();
    let (mut code, mut others, mut at) = (String::new(), String::new(), 0);
    while let Some(line) = lines.get(at) {
        code.push_str(line);
        code.push('\n');
        at += 1;
        let creates = line.contains(" create") || line.contains(" new");
        // `<<<` opens none.
        for opener in line.replace("<<<", " ").split("<<").skip(1) {
            let indented = opener.starts_with('-');
            let tag = tag_of(opener.strip_prefix('-').unwrap_or(opener));
            let closes = |body: &&str| match indented {
                true => body.trim_start_matches('\t') == tag,
                false => **body == *tag,
            };
            let length = lines[at..].iter().position(closes)?;
            if !creates {
                for body in &lines[at..at + length] {
                    others.push_str(body);
                    others.push('\n');
                }
            }
            at += length + 1;
        }
    }
    Some((code, others))
}

/// The word that closes a heredoc, from what follows its `<<`, without its quotes.
fn tag_of(opener: &str) -> String {
    let (mut tag, mut quote, mut escaped) = (String::new(), None, false);
    for c in opener.trim_start().chars() {
        if std::mem::take(&mut escaped) {
            tag.push(c);
            continue;
        }
        match (quote, c) {
            (None, '\\') => escaped = true,
            (None, '\'' | '"') => quote = Some(c),
            (Some(open), _) if open == c => quote = None,
            (None, c) if c.is_whitespace() || ";&|<>()".contains(c) => break,
            _ => tag.push(c),
        }
    }
    tag
}

/// The commands of a script: cut at `;`, `&`, `|`, newlines and parentheses outside quotes.
fn segments(script: &str) -> impl Iterator<Item = &str> {
    let (mut quote, mut escaped) = (None, false);
    script.split(move |c: char| {
        if std::mem::take(&mut escaped) {
            return false;
        }
        match (quote, c) {
            (_, '\\') if quote != Some('\'') => escaped = true,
            (None, '\'' | '"' | '`') if c != '`' => quote = Some(c),
            (Some(open), _) if open == c => quote = None,
            (None, ';' | '&' | '|' | '\n' | '(' | ')') => return true,
            _ => {}
        }
        false
    })
}

/// The program and the words that are not flags, past `NAME=value` and wrappers.
fn words_of(segment: &str) -> Vec<&str> {
    // `timeout` is followed by how long, not by the program.
    let mut duration = false;
    let mut words = segment
        .split_whitespace()
        .map(|word| word.trim_matches(['`', '"', '\'', '$']))
        .skip_while(move |word| {
            if std::mem::take(&mut duration) {
                return true;
            }
            duration = *word == "timeout";
            duration
                || (word.contains('=') && !word.starts_with('-'))
                || matches!(
                    *word,
                    "sudo" | "command" | "exec" | "time" | "env" | "nohup"
                )
                || matches!(*word, "if" | "then" | "do" | "else" | "{" | "!")
        });
    let Some(program) = words.next() else {
        return Vec::new();
    };
    let mut kept = vec![program.rsplit('/').next().unwrap_or(program)];
    while let Some(word) = words.next() {
        match word {
            "-R" | "--repo" => {
                words.next();
            }
            flag if flag.starts_with('-') => {}
            word => kept.push(word),
        }
        if kept.len() == 3 {
            break;
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(command: &str, output: &str) -> Vec<String> {
        created_pull_requests(command, output)
            .iter()
            .map(|item| format!("{}#{}", item.repo.path, item.number))
            .collect()
    }

    const URL: &str = "Creating pull request…\nhttps://github.com/o/r/pull/7\n";

    #[test]
    fn a_created_pull_request_is_read_from_the_output() {
        for command in [
            "gh pr create --fill",
            "cd api && GH_PAGER= gh -R o/r pr create --title 'x; y' --body \"Fixes #3; done\"",
            "/bin/zsh -lc 'git push && gh pr new --fill'",
            "timeout 60 gh pr create --fill",
            "if git push; then gh pr create --fill; fi",
            "cat <<'EOF' > body.md\nIt doesn't break.\nEOF\ngh pr create --body-file body.md",
            "gh pr create --body \"$(cat <<-EOF\n\tFixes #7, it doesn't\n\tEOF\n)\"",
            "tr a b <<< it && gh pr create --body \"$(cat <<'EOF'\nIt's\nEOF\n)\"",
        ] {
            assert_eq!(urls(command, URL), ["o/r#7"], "{command}");
        }
        assert_eq!(
            urls(
                "glab mr create --fill",
                "https://gitlab.com/g/p/-/merge_requests/2"
            ),
            ["g/p#2"]
        );
    }

    #[test]
    fn an_address_something_else_printed_is_not_taken() {
        for (command, output) in [
            ("echo 'gh pr create'", URL),
            ("gh pr view 7 --json url", URL),
            ("gh pr create --fill; gh pr list", URL),
            ("gh pr view 7; gh pr create --fill", URL),
            ("cat <<EOF\ngh pr create\nEOF", URL),
            ("cat <<EOF\nsee 7\nEOF\ngh pr create --fill", URL),
            (
                "cat > n.md <<'END-DOC'\ngh pr create\nEND-DOC\ncat prs",
                URL,
            ),
            ("cat > n.md <<\\EOF\ngh pr create\nEOF\ncat prs", URL),
            ("cat <<'end of doc' | tee n\ngh pr create\nend of doc", URL),
            ("cat <<EOF.md\ngh pr create\nEOF.md\ncat prs", URL),
            ("cat <<EOF\n  EOF\ngh pr create\nEOF\ncat prs", URL),
            ("cat <<EOF\ngh pr create --fill", URL),
            (
                "gh pr create --fill",
                "https://github.com/o/r/pull/7\nhttps://github.com/o/r/pull/8",
            ),
            (
                "gh pr create --fill",
                "see https://github.com/o/r/pull/7 here",
            ),
            ("gh pr create --fill", "https://github.com/o/r/issues/7"),
        ] {
            assert!(urls(command, output).is_empty(), "{command}: {output}");
        }
    }

    #[test]
    fn a_long_output_of_addresses_is_dropped_at_once() {
        let output: String = (1..=40_000)
            .map(|n| format!("https://github.com/o/r/pull/{n}\n"))
            .collect();
        let began = std::time::Instant::now();
        assert!(urls("gh pr create --fill", &output).is_empty());
        assert!(began.elapsed().as_secs() < 5, "{:?}", began.elapsed());
    }
}
