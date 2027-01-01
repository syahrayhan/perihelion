//! GitHub Copilot's account: who is signed in, the plan, the monthly limits and
//! signing out. Asked of the CLI's headless mode over JSON-RPC, by the calls T3
//! Code makes through `@github/copilot-sdk` (`provider-copilot`, MIT). Chats do
//! not come this way: they run `copilot --acp`.
//!
//! An answer can hold a token (`authInfo`), so only the fields named here are
//! read from it, and nothing of it is logged.

use std::io::{BufRead, Write};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use crate::provider_usage::{Input, MAX_RESPONSE_BYTES, converse_once_up};
use crate::{Engine, ProviderUsage, UsageAmount, UsageProvider, UsageWindow};

/// T3 Code's limit for a status check.
const TIMEOUT: Duration = Duration::from_secs(20);
const SIGN_OUT_TIMEOUT: Duration = Duration::from_secs(30);
/// For `npx` to answer first: it may have to download the CLI, and to end it
/// midway can leave a package that no longer starts.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// The only protocol version the SDK speaks.
const PROTOCOL_VERSION: i64 = 4;
/// A token under one of these names, inherited by the app, would override the
/// saved login, so neither a chat nor this gets it. The variables set for the
/// agent in Settings still pass.
pub(crate) const GITHUB_TOKENS: [&str; 3] = ["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"];
/// Never passed: Copilot refuses to start with the first one outside its prompt
/// mode, and the second makes an Electron program run as plain Node.
const WITHHELD: [&str; 2] = ["COPILOT_ASSISTED_APPROVAL", "ELECTRON_RUN_AS_NODE"];

const NO_ACCESS_SIGN_UP: &str = "This GitHub account cannot use GitHub Copilot. Sign up at \
                                 https://github.com/features/copilot, then refresh.";
const NO_ACCESS_ASK: &str = "This GitHub account cannot use GitHub Copilot. Check your plan, or \
                             ask your company for access.";

/// What Copilot says about its account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopilotAccount {
    pub signed_in: bool,
    /// The account's name on GitHub.
    pub login: Option<String>,
    pub plan: Option<&'static str>,
    /// `authType`: `user` is the login Copilot saved itself.
    pub auth_type: Option<String>,
    /// The account may not use Copilot: why, in T3 Code's words.
    pub no_access: Option<&'static str>,
    /// The agent's variables in Settings bring a GitHub token of their own.
    pub own_token: bool,
}

impl CopilotAccount {
    /// Only the login Copilot saved itself is its to sign out of.
    pub fn can_sign_out(&self) -> bool {
        self.signed_in && self.auth_type.as_deref() == Some("user")
    }
}

#[derive(Debug, PartialEq)]
enum Failure {
    NotStarted,
    TimedOut,
    /// A CLI of another protocol version.
    Version,
    /// No readable answer.
    Broken,
    /// An error answer. Its text is only matched, never shown.
    Refused {
        code: i64,
        message: String,
    },
}

impl Failure {
    fn said(&self) -> &'static str {
        match self {
            Self::NotStarted => "Could not start GitHub Copilot.",
            Self::TimedOut => {
                "GitHub Copilot CLI took too long to answer. Refresh its status to try again."
            }
            Self::Version => {
                "This GitHub Copilot CLI version is not compatible with Perihelion. Update it in \
                 Settings → Providers, then try again."
            }
            Self::Broken | Self::Refused { .. } => "GitHub Copilot request failed.",
        }
    }
}

/// One conversation with a CLI that has answered the handshake.
struct Rpc<'a> {
    out: &'a mut std::process::ChildStdin,
    input: &'a mut Input,
    next: u64,
}

impl Rpc<'_> {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        self.next += 1;
        let body = json!({"jsonrpc":"2.0","id":self.next,"method":method,"params":params});
        let body = body.to_string();
        write!(self.out, "Content-Length: {}\r\n\r\n{body}", body.len())
            .and_then(|_| self.out.flush())
            .map_err(|_| Failure::Broken)?;
        loop {
            let mut message = read_message(self.input)?;
            // A notification, or a request of the CLI's own.
            if message.get("method").is_some() || message["id"].as_u64() != Some(self.next) {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(Failure::Refused {
                    code: error["code"].as_i64().unwrap_or_default(),
                    message: error["message"].as_str().unwrap_or_default().to_owned(),
                });
            }
            return Ok(message["result"].take());
        }
    }

    /// `connect`, or `ping` for a CLI from before it.
    fn connect(&mut self) -> Result<(), Failure> {
        let kinds = json!({"supportedTaskKinds":["agent","client","shell"]});
        let answer = match self.call("connect", kinds) {
            Err(Failure::Refused { code, message })
                if code == -32601 || message == "Unhandled method connect" =>
            {
                self.call("ping", json!({}))?
            }
            answer => answer?,
        };
        match answer["protocolVersion"].as_i64() {
            Some(PROTOCOL_VERSION) => Ok(()),
            _ => Err(Failure::Version),
        }
    }
}

/// One message with its `Content-Length` head, as in the Language Server
/// Protocol.
fn read_message(input: &mut impl BufRead) -> Result<Value, Failure> {
    let mut length = None;
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line).map_err(|_| Failure::Broken)? == 0 {
            return Err(Failure::Broken);
        }
        let head = line.trim_end();
        if head.is_empty() {
            break;
        }
        if let Some((name, value)) = head.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<u64>().ok();
        }
    }
    // Checked before anything is allocated.
    let length = length
        .filter(|length| *length <= MAX_RESPONSE_BYTES)
        .ok_or(Failure::Broken)?;
    let mut body = vec![0; length as usize];
    input.read_exact(&mut body).map_err(|_| Failure::Broken)?;
    serde_json::from_slice(&body).map_err(|_| Failure::Broken)
}

fn ask<T: Send + 'static>(
    cli: Cli,
    timeout: Duration,
    talk: impl FnOnce(&mut Rpc) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let start = match cli.downloads {
        true => DOWNLOAD_TIMEOUT,
        false => timeout,
    };
    converse_once_up(cli.command, start, timeout, move |out, input, up| {
        let mut rpc = Rpc {
            out,
            input,
            next: 0,
        };
        rpc.connect()?;
        up();
        talk(&mut rpc)
    })
    .map_err(|no| match no {
        crate::provider_usage::NoAnswer::NotStarted => Failure::NotStarted,
        crate::provider_usage::NoAnswer::TimedOut => Failure::TimedOut,
    })?
}

/// The Copilot CLI as the agent of the ACP Registry starts it, in headless mode.
struct Cli {
    command: Command,
    /// A package runner, which fetches the CLI where it is missing.
    downloads: bool,
    /// Copilot's folder, which holds the login it could not give a keychain.
    home: Option<String>,
    own_token: bool,
}

impl Engine {
    /// `None` for a user without a Copilot agent that is on: nothing runs then.
    fn copilot_cli(&self) -> Option<Result<Cli, &'static str>> {
        let id = UsageProvider::Copilot.id();
        let choice = self
            .agents()
            .into_iter()
            .find(|c| c.id == id && c.enabled)?;
        let mut launch = choice.launch.clone();
        if self.apply_provider_env(&choice, &mut launch).is_err() {
            return Some(Err(
                "The variables set for this agent in Settings can't be read.",
            ));
        }
        let Some(program) = perihelion_acp::resolve_program(&launch.program) else {
            return Some(Err("GitHub Copilot's command was not found."));
        };
        let Ok(dir) = self.sign_in_dir() else {
            return Some(Err("Could not start GitHub Copilot."));
        };
        let value = |name: &str| {
            let own = launch.env.iter().find(|(key, _)| key == name);
            own.map(|(_, value)| value.clone())
        };
        let home = value("COPILOT_HOME").or_else(|| std::env::var("COPILOT_HOME").ok());
        let own_token = GITHUB_TOKENS
            .iter()
            .any(|name| value(name).is_some_and(|v| !v.trim().is_empty()));
        let mut command = Command::new(program);
        command
            .args(launch.args.iter().filter(|arg| *arg != "--acp"))
            .args(["--headless", "--no-auto-update", "--stdio"])
            .current_dir(dir)
            .env("PATH", perihelion_acp::login_path());
        for name in launch.env_remove {
            command.env_remove(name);
        }
        command.envs(launch.env);
        for name in WITHHELD {
            command.env_remove(name);
        }
        Some(Ok(Cli {
            command,
            downloads: crate::runs_packages(&launch.program),
            home,
            own_token,
        }))
    }

    /// Who is signed in to Copilot. `None` without a Copilot agent. Starts the
    /// CLI and blocks: call it off the UI thread.
    pub fn copilot_account(&self) -> Option<Result<CopilotAccount, &'static str>> {
        self.copilot_account_within(TIMEOUT)
    }

    fn copilot_account_within(
        &self,
        timeout: Duration,
    ) -> Option<Result<CopilotAccount, &'static str>> {
        let cli = match self.copilot_cli()? {
            Ok(cli) => cli,
            Err(reason) => return Some(Err(reason)),
        };
        let own_token = cli.own_token;
        let account = ask(cli, timeout, read_account);
        Some(match account {
            Ok(account) => Ok(CopilotAccount {
                own_token,
                ..account
            }),
            Err(failure) => Err(failure.said()),
        })
    }

    /// The monthly limits of the signed-in account.
    pub(crate) fn copilot_limits(&self) -> ProviderUsage {
        self.copilot_limits_within(TIMEOUT)
    }

    fn copilot_limits_within(&self, timeout: Duration) -> ProviderUsage {
        let unavailable = |reason| ProviderUsage::Unavailable { reason };
        let cli = match self.copilot_cli() {
            Some(Ok(cli)) => cli,
            Some(Err(reason)) => return unavailable(reason),
            None => return ProviderUsage::Unsupported,
        };
        let read = ask(cli, timeout, |rpc| {
            if !signed_in(&rpc.call("auth.getStatus", json!({}))?)? {
                return Ok(None);
            }
            let quota = rpc.call("account.getQuota", json!({}))?;
            // Only for a reset date the quota has not: its failure loses that alone.
            let auth = rpc.call("account.getCurrentAuth", json!({}));
            let user = auth.ok().map(|a| a["authInfo"]["copilotUser"].clone());
            Ok(Some((quota, user.unwrap_or_default())))
        });
        match read {
            Ok(Some((quota, user))) => {
                let reset = user["quota_reset_date_utc"]
                    .as_str()
                    .or_else(|| user["quota_reset_date"].as_str());
                let windows = windows(&quota, reset, jiff::Timestamp::now());
                if windows.is_empty() {
                    unavailable("This Copilot plan has no monthly limits to show.")
                } else {
                    ProviderUsage::Reported {
                        source: "GitHub Copilot quota",
                        windows,
                        credits: None,
                    }
                }
            }
            Ok(None) => unavailable("Sign in to GitHub Copilot to see limits."),
            Err(failure) => unavailable(failure.said()),
        }
    }

    /// Signs out of the login Copilot saved. The error is a sentence to show.
    /// Starts the CLI and blocks: call it off the UI thread.
    pub fn copilot_sign_out(&self) -> Result<(), String> {
        self.copilot_sign_out_within(SIGN_OUT_TIMEOUT)
    }

    fn copilot_sign_out_within(&self, timeout: Duration) -> Result<(), String> {
        const FAILED: &str = "GitHub Copilot could not sign out. Try again.";
        let mut cli = self.copilot_cli().ok_or(FAILED)??;
        let home = cli.home.take().filter(|home| !home.is_empty());
        ask(cli, timeout, |rpc| {
            rpc.call("account.logoutCurrent", json!({}))
        })
        .map(|_| ())
        .map_err(|failure| match failure {
            Failure::TimedOut => "GitHub Copilot did not finish signing out in time.".to_owned(),
            // Copilot asks the keychain to forget even a login it had to save in its own file.
            Failure::Refused { message, .. }
                if ["keychain", "keyring"]
                    .iter()
                    .any(|word| message.to_ascii_lowercase().contains(word)) =>
            {
                format!(
                    "GitHub Copilot cannot remove its saved login on a computer without a system \
                     keychain. Remove it from config.json in Copilot's folder ({}).",
                    home.as_deref().unwrap_or("~/.copilot")
                )
            }
            _ => FAILED.to_owned(),
        })
    }
}

fn signed_in(status: &Value) -> Result<bool, Failure> {
    status["isAuthenticated"].as_bool().ok_or(Failure::Broken)
}

fn read_account(rpc: &mut Rpc) -> Result<CopilotAccount, Failure> {
    let status = rpc.call("auth.getStatus", json!({}))?;
    if !signed_in(&status)? {
        return Ok(CopilotAccount::default());
    }
    let text = |value: &Value| {
        let text: String = value
            .as_str()?
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        Some(text.trim().chars().take(100).collect::<String>()).filter(|t| !t.is_empty())
    };
    let mut account = CopilotAccount {
        signed_in: true,
        login: text(&status["login"]),
        auth_type: text(&status["authType"]),
        ..CopilotAccount::default()
    };
    // The plan is a detail: without it the row still says who is signed in.
    let Ok(auth) = rpc.call("account.getCurrentAuth", json!({})) else {
        return Ok(account);
    };
    let user = &auth["authInfo"]["copilotUser"];
    account.plan = user["copilot_plan"].as_str().and_then(plan_label);
    if user["chat_enabled"] == false && !has_models(rpc) {
        account.no_access = Some(match user["can_signup_for_limited"] == true {
            true => NO_ACCESS_SIGN_UP,
            false => NO_ACCESS_ASK,
        });
    }
    Ok(account)
}

/// Whether there is a model to chat with: one of GitHub's, or one of the
/// user's own in `providers.json`.
fn has_models(rpc: &mut Rpc) -> bool {
    ["models.list", "providers.config.read"]
        .iter()
        .any(|method| {
            rpc.call(method, json!({}))
                .is_ok_and(|a| a["models"].as_array().is_some_and(|m| !m.is_empty()))
        })
}

fn plan_label(plan: &str) -> Option<&'static str> {
    Some(match plan {
        "free" => "Copilot Free",
        "individual" => "Copilot Pro",
        "individual_pro" => "Copilot Pro+",
        "individual_max" => "Copilot Max",
        "access_pay_as_you_go" => "Copilot Access",
        "business" => "Copilot Business",
        "enterprise" => "Copilot Enterprise",
        _ => return None,
    })
}

/// A time, or a day that starts at midnight UTC.
fn time(text: &str) -> Option<jiff::Timestamp> {
    text.parse().ok().or_else(|| {
        let day: jiff::civil::Date = text.parse().ok()?;
        Some(
            day.to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .ok()?
                .timestamp(),
        )
    })
}

/// The quotas an account can run out of, by T3 Code's `usageLimits.ts`. Copilot
/// also reports editor completions, which the CLI never spends.
fn windows(quota: &Value, account_reset: Option<&str>, now: jiff::Timestamp) -> Vec<UsageWindow> {
    // In T3 Code's order, by id.
    [
        ("chat", "Monthly chat"),
        ("premium_interactions", "Monthly"),
    ]
    .iter()
    .filter_map(|(id, label)| {
        let quota = &quota["quotaSnapshots"][id];
        // A plan that includes none of these would show as used up.
        if quota["isUnlimitedEntitlement"] == true
            || quota["entitlementRequests"].as_f64() == Some(0.)
        {
            return None;
        }
        let left = quota["remainingPercentage"].as_f64()?;
        // Older CLIs put the snapshot's time in `resetDate`.
        let reset = [quota["resetDate"].as_str(), account_reset]
            .into_iter()
            .flatten()
            .filter_map(time)
            .find(|at| *at > now);
        let minutes = reset.and_then(|end| {
            let month = jiff::Span::new().months(1);
            let start = end
                .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .checked_sub(month);
            u64::try_from((end.as_second() - start.ok()?.timestamp().as_second()) / 60).ok()
        });
        Some(UsageWindow {
            label: (*label).to_owned(),
            amount: UsageAmount::UsedPercent((100. - left).clamp(0., 100.)),
            window_minutes: minutes,
            resets_at: reset.map(|at| at.as_second()),
            overage_allowed: quota["usageAllowedWithExhaustedQuota"] == true
                || quota["overageAllowedWithExhaustedQuota"] == true,
        })
    })
    .collect()
}

#[cfg(all(test, unix))]
mod tests;
