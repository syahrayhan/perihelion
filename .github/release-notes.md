Perihelion is a native Rust desktop app for coding agents: Claude Code, Codex, Gemini CLI, Antigravity, OpenCode, Cursor, Kiro, Fx, Pi, Muse Code and any other agent that speaks ACP. This release is for Macs with Apple silicon.

### Install

1. Download `Perihelion-0.2.1-arm64.dmg` below, open it and drag Perihelion to Applications.
2. Open Perihelion. macOS stops it the first time, because Apple has not notarized it.
3. Open **System Settings → Privacy & Security**, scroll down, choose **Open Anyway** and confirm.

On an Intel Mac, build it from source as the README says.

### Fixed in 0.2.1

- Antigravity no longer asks to sign in again after a finished sign-in. Sign in once more after this update.
- **Update now** works for a Codex program in `~/.local/bin`, instead of only the upgrade guide.
- Codex and Claude Code offer their newest models, asked from the agents themselves.

### Highlights

- Change the agent in the middle of a thread; the next one gets the history within a token budget.
- A Git worktree per thread, with checkpoints, setup scripts and ports of its own.
- Diffs, line comments and pull requests beside the chat, for GitHub, GitLab, Bitbucket, Azure DevOps, Forgejo and Gitea.
- `/ship` takes a branch through checks and review to its merge.
- Agents hand tasks to other agents, and never with more permissions than their own.
- Browser tabs, terminals, simulators and emulators in the same window.
- Scheduled tasks, dictation, read aloud, usage limits, and secrets that never enter the chat.

### Known limits

- Many hosts, agents and screens are covered by automated tests only. Commit your work before you let an agent change it.
- The app tells you about a newer version, but you install it yourself.
- There is no package for Linux and Windows; source builds there are experimental.

Every change is in the [changelog](https://github.com/syahrayhan/perihelion/blob/develop/CHANGELOG.md).
