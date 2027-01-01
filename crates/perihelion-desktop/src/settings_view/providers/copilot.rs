//! GitHub Copilot's row: who is signed in, as T3 Code shows it. Copilot is an
//! agent from the ACP Registry, so its sign-in is the registry row's own; the
//! account is read through [`perihelion_engine::Engine::copilot_account`].

use gpui_kit::{AppContext as _, Context};
use perihelion_acp::{AuthStatus, resolve_program};
use perihelion_engine::CopilotAccount;

use super::page::Tone;
use super::{AccountStatus, AuthProbe, SettingsEvent, SettingsView};

pub(in crate::settings_view) const COPILOT: &str = "registry-github-copilot-cli";

const TOKEN_REFUSED: &str = "GitHub Copilot did not accept this provider's GitHub token. Check it \
                             under Environment variables.";

/// The status line of a signed-in account. Its name is left out while
/// broadcast mode hides addresses.
fn signed_in_line(account: &CopilotAccount, hide_name: bool) -> String {
    let mut line = match account.login.as_deref().filter(|_| !hide_name) {
        Some(name) => format!("Authenticated as {name}"),
        None => "Authenticated".to_owned(),
    };
    let login = match account.auth_type.as_deref() {
        Some("gh-cli") => Some("GitHub CLI login"),
        Some("env" | "token") => Some("GitHub token"),
        _ => None,
    };
    for part in account.plan.into_iter().chain(login) {
        line.push_str(" · ");
        line.push_str(part);
    }
    line
}

impl SettingsView {
    /// The status line of the Copilot row, where it says more than the others'.
    pub(super) fn copilot_status(&self, status: Option<&AuthStatus>) -> Option<(Tone, String)> {
        let account = self.copilot.as_ref();
        match status? {
            AuthStatus::Unknown { reason } => Some((Tone::Warning, reason.clone())),
            AuthStatus::SignedOut => account
                .is_some_and(|account| account.own_token)
                .then(|| (Tone::Warning, TOKEN_REFUSED.to_owned())),
            AuthStatus::SignedIn { .. } => {
                let account = account?;
                Some(match account.no_access {
                    Some(why) => (Tone::Warning, why.to_owned()),
                    None => (
                        Tone::Ready,
                        signed_in_line(account, self.settings.broadcast_mode),
                    ),
                })
            }
        }
    }

    /// Reads Copilot's account off the UI thread. Nothing runs without a
    /// Copilot agent that is on.
    pub(super) fn probe_copilot(&mut self, cx: &mut Context<Self>) {
        let Some(agent) = self.agents.iter().find(|a| a.id == COPILOT && a.enabled) else {
            return;
        };
        let program = agent.launch.program.clone();
        let key = COPILOT.to_owned();
        self.usage.close_if(&key);
        self.probing.insert(key.clone());
        if self.confirm_signout.as_deref() == Some(COPILOT) {
            self.confirm_signout = None;
        }
        self.probed_vars
            .insert(key.clone(), self.settings.env_of(COPILOT).1.to_vec());
        let engine = self.engine.clone();
        let task = cx.spawn(async move |this, cx| {
            let (cli, account) = cx
                .background_spawn(
                    async move { (resolve_program(&program), engine.copilot_account()) },
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                this.probing.remove(COPILOT);
                this.auth_tasks.remove(COPILOT);
                let status = match &account {
                    Some(Ok(account)) if account.signed_in => AuthStatus::SignedIn {
                        detail: account.plan.map(str::to_owned),
                    },
                    Some(Ok(_)) => AuthStatus::SignedOut,
                    Some(Err(reason)) => AuthStatus::Unknown {
                        reason: (*reason).to_owned(),
                    },
                    // It was switched off while being asked.
                    None => {
                        this.asked.remove(COPILOT);
                        cx.notify();
                        return;
                    }
                };
                let before = this.copilot.take();
                this.copilot = account.and_then(Result::ok);
                // Another account with the same plan leaves the status as it was.
                let login = |account: &Option<CopilotAccount>| account.as_ref()?.login.clone();
                let was = login(&before);
                let other = was.is_some() && was != login(&this.copilot);
                // Limits shown may belong to an earlier login.
                cx.emit(SettingsEvent::AccountStatusChanged(AccountStatus::Probed {
                    provider: COPILOT.to_owned(),
                    key: COPILOT.to_owned(),
                    status: status.clone(),
                    asked: this.asked.remove(COPILOT) || other,
                }));
                this.auth
                    .insert(COPILOT.to_owned(), AuthProbe { cli, status });
                cx.notify();
            });
        });
        self.auth_tasks.insert(key, task);
        cx.notify();
    }

    /// After the registry row signed in: the account and its limits are read
    /// again.
    pub(in crate::settings_view) fn copilot_signed_in(&mut self, cx: &mut Context<Self>) {
        self.probe_copilot(cx);
        self.mark_asked(|key| key == COPILOT);
    }
}

#[cfg(all(test, unix))]
pub(super) mod tests;
