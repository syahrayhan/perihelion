use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Instant;

use super::*;
use crate::{CustomProviderConfig, EnvVar};

/// A `copilot` that speaks the framing and answers from `answers`, a file of
/// `method=body` lines: `"result":…` or `"error":…`. A method without a line
/// is unknown to it. It exits 9 unless started as the SDK starts the CLI.
const FAKE: &str = r#"#!/bin/sh
set -eu
dir=$(dirname "$0")
[ "$*" = "--headless --no-auto-update --stdio" ] || exit 9
[ -z "${COPILOT_ASSISTED_APPROVAL+x}" ] || exit 9
echo run >> "$dir/runs"
printf '%s' "${GH_TOKEN-}" > "$dir/token"
while IFS= read -r head; do
  length=$(printf '%s' "${head#Content-Length: }" | tr -d '\r')
  IFS= read -r _
  body=$(dd bs=1 count="$length" 2>/dev/null)
  id=${body#*\"id\":}
  id=${id%%,*}
  method=${body#*\"method\":\"}
  method=${method%%\"*}
  echo "$method" >> "$dir/methods"
  answer=$(sed -n "s/^$method=//p" "$dir/answers")
  [ -n "$answer" ] || answer='"error":{"code":-32601,"message":"Unhandled method"}'
  note='{"jsonrpc":"2.0","method":"session.lifecycle","params":{}}'
  printf 'Content-Length: %d\r\n\r\n%s' "${#note}" "$note"
  reply="{\"jsonrpc\":\"2.0\",\"id\":$id,$answer}"
  printf 'Content-Length: %d\r\n\r\n%s' "${#reply}" "$reply"
done
"#;

const CONNECT: &str = r#"connect="result":{"ok":true,"protocolVersion":4,"version":"1.0.0"}"#;
const USER: &str = r#"auth.getStatus="result":{"isAuthenticated":true,"authType":"user","login":"octocat","host":"https://github.com"}"#;
const PRO: &str = r#"account.getCurrentAuth="result":{"authInfo":{"type":"user","login":"octocat","token":"ghu_secretsecretsecret","copilotUser":{"copilot_plan":"individual","chat_enabled":true,"quota_reset_date":"2999-02-01"}}}"#;
const QUOTA: &str = r#"account.getQuota="result":{"quotaSnapshots":{"chat":{"isUnlimitedEntitlement":true,"entitlementRequests":-1,"remainingPercentage":100},"completions":{"isUnlimitedEntitlement":false,"entitlementRequests":2000,"remainingPercentage":5},"premium_interactions":{"isUnlimitedEntitlement":false,"entitlementRequests":300,"remainingPercentage":0,"overageAllowedWithExhaustedQuota":true,"usageAllowedWithExhaustedQuota":false,"resetDate":"2001-01-01T00:00:00Z"}}}"#;

struct Fixture {
    dir: tempfile::TempDir,
    engine: Engine,
}

impl Fixture {
    fn new(answers: &[&str]) -> Self {
        Self::running(FAKE, answers)
    }

    fn running(script: &str, answers: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("copilot");
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(dir.path().join("answers"), answers.join("\n") + "\n").unwrap();
        let engine = Engine::open(&dir.path().join("data")).unwrap();
        let fx = Self { dir, engine };
        fx.add(&program);
        fx
    }

    fn add(&self, program: &Path) {
        self.engine
            .upsert_custom_provider(CustomProviderConfig {
                id: UsageProvider::Copilot.id().to_owned(),
                label: "GitHub Copilot".to_owned(),
                program: program.to_str().unwrap().to_owned(),
                args: vec!["--acp".to_owned()],
                env: Vec::new(),
                default_model: "default".to_owned(),
                enabled: true,
                registry: None,
            })
            .unwrap();
    }

    fn set_env(&self, vars: &[(&str, &str)]) {
        let vars = vars.iter().map(|(name, value)| EnvVar {
            name: (*name).to_owned(),
            value: (*value).to_owned(),
            ..EnvVar::default()
        });
        self.engine
            .set_provider_env(UsageProvider::Copilot.id(), vars.collect())
            .unwrap();
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(file)).unwrap_or_default()
    }

    fn account(&self) -> Result<CopilotAccount, &'static str> {
        self.engine.copilot_account().unwrap()
    }
}

fn unavailable(reason: &'static str) -> ProviderUsage {
    ProviderUsage::Unavailable { reason }
}

#[test]
fn an_account_says_its_name_plan_and_sign_out() {
    let fx = Fixture::new(&[CONNECT, USER, PRO]);
    fx.set_env(&[("COPILOT_ASSISTED_APPROVAL", "1"), ("GH_TOKEN", "own")]);
    let account = fx.account().unwrap();
    assert_eq!(
        account,
        CopilotAccount {
            signed_in: true,
            login: Some("octocat".into()),
            plan: Some("Copilot Pro"),
            auth_type: Some("user".into()),
            no_access: None,
            own_token: true,
        }
    );
    assert!(account.can_sign_out());
    // The agent's own variables pass as for a chat.
    assert_eq!(fx.read("token"), "own");
    assert!(!format!("{account:?}").contains("ghu_"));
}

#[test]
fn a_github_cli_login_and_a_signed_out_cli() {
    let gh =
        r#"auth.getStatus="result":{"isAuthenticated":true,"authType":"gh-cli","login":"octocat"}"#;
    let account = Fixture::new(&[CONNECT, gh, PRO]).account().unwrap();
    assert!(account.signed_in && !account.can_sign_out());

    let out = r#"auth.getStatus="result":{"isAuthenticated":false}"#;
    let fx = Fixture::new(&[CONNECT, out]);
    assert_eq!(fx.account().unwrap(), CopilotAccount::default());
    assert_eq!(
        fx.engine.copilot_limits(),
        unavailable("Sign in to GitHub Copilot to see limits.")
    );
    assert!(!fx.read("methods").contains("account."));
}

#[test]
fn an_account_without_access_says_how_to_get_it() {
    let auth = r#"account.getCurrentAuth="result":{"authInfo":{"copilotUser":{"chat_enabled":false,"can_signup_for_limited":true}}}"#;
    let account = Fixture::new(&[CONNECT, USER, auth]).account().unwrap();
    assert_eq!(account.no_access, Some(NO_ACCESS_SIGN_UP));
    // With models of the user's own, chats work.
    let own = r#"providers.config.read="result":{"providers":[{}],"models":[{}]}"#;
    let account = Fixture::new(&[CONNECT, USER, auth, own]).account().unwrap();
    assert_eq!(account.no_access, None);
}

#[test]
fn limits_are_the_monthly_quotas_an_account_can_run_out_of() {
    let fx = Fixture::new(&[CONNECT, USER, PRO, QUOTA]);
    let mut settings = fx.engine.settings().unwrap();
    let id = UsageProvider::Copilot.id();
    settings.usage.access.insert(id.into(), true);
    fx.engine.save_settings(&settings).unwrap();
    let cli = crate::limits_cli(id).unwrap();
    let ProviderUsage::Reported { windows, .. } = fx.engine.provider_usage(id, None, &cli) else {
        panic!("no limits");
    };
    // The quota's own reset lies in the past, as from an older CLI: the account's counts.
    let reset: jiff::Timestamp = "2999-02-01T00:00:00Z".parse().unwrap();
    assert_eq!(
        windows,
        vec![UsageWindow {
            label: "Monthly".into(),
            amount: UsageAmount::UsedPercent(100.),
            window_minutes: Some(31 * 24 * 60),
            resets_at: Some(reset.as_second()),
            overage_allowed: true,
        }]
    );
    let reading = ProviderUsage::Reported {
        source: "",
        windows,
        credits: None,
    };
    // Used up, but use goes on beyond it.
    assert_eq!(crate::used_up_window(id, &reading, None, 0), None);
}

#[test]
fn an_old_cli_answers_ping_and_another_protocol_is_refused() {
    let ping = r#"ping="result":{"message":"","protocolVersion":4}"#;
    let account = Fixture::new(&[ping, USER, PRO]).account().unwrap();
    assert!(account.signed_in);

    let newer = r#"connect="result":{"protocolVersion":5}"#;
    assert_eq!(
        Fixture::new(&[newer, USER]).account(),
        Err(Failure::Version.said())
    );
}

#[test]
fn broken_huge_and_silent_answers_end_without_a_reading() {
    let broken = "#!/bin/sh\nprintf 'Content-Length: 4\\r\\n\\r\\nnope'\n";
    assert_eq!(
        Fixture::running(broken, &[]).account(),
        Err("GitHub Copilot request failed.")
    );
    // Refused by its head, before anything is read or kept.
    let huge = "#!/bin/sh\nprintf 'Content-Length: 99999999999\\r\\n\\r\\n'\nsleep 30\n";
    // And a head that never ends.
    let endless = "#!/bin/sh\ndd if=/dev/zero bs=1024 count=600 2>/dev/null\nsleep 30\n";
    let before = Instant::now();
    for script in [huge, endless] {
        assert_eq!(
            Fixture::running(script, &[]).account(),
            Err("GitHub Copilot request failed.")
        );
    }
    assert!(before.elapsed() < Duration::from_secs(15));

    let silent = "#!/bin/sh\nsleep 30 &\necho $! > \"$(dirname \"$0\")/helper\"\nwait\n";
    let fx = Fixture::running(silent, &[]);
    let before = Instant::now();
    // Long enough for the script to have begun on a busy machine.
    let account = fx.engine.copilot_account_within(Duration::from_secs(5));
    assert_eq!(account, Some(Err(Failure::TimedOut.said())));
    assert!(before.elapsed() < Duration::from_secs(20));
    // Ended with what it started, which the system takes a moment to clear away.
    let helper = fx.read("helper");
    assert!(!helper.is_empty());
    let alive = || {
        let mut kill = Command::new("/bin/kill");
        kill.args(["-0", helper.trim()]);
        kill.stderr(std::process::Stdio::null());
        kill.status().unwrap().success()
    };
    let until = Instant::now() + Duration::from_secs(10);
    while alive() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!alive());
}

#[test]
fn signing_out_says_why_it_failed() {
    let done = r#"account.logoutCurrent="result":{}"#;
    let fx = Fixture::new(&[CONNECT, done]);
    assert_eq!(fx.engine.copilot_sign_out(), Ok(()));
    assert_eq!(fx.read("methods"), "connect\naccount.logoutCurrent\n");

    let keychain =
        r#"account.logoutCurrent="error":{"code":-32603,"message":"Keychain is not available"}"#;
    let fx = Fixture::new(&[CONNECT, keychain]);
    fx.set_env(&[("COPILOT_HOME", "/c")]);
    assert_eq!(
        fx.engine.copilot_sign_out().unwrap_err(),
        "GitHub Copilot cannot remove its saved login on a computer without a system keychain. \
         Remove it from config.json in Copilot's folder (/c)."
    );
    let other = r#"account.logoutCurrent="error":{"code":-32603,"message":"disk full"}"#;
    assert_eq!(
        Fixture::new(&[CONNECT, other]).engine.copilot_sign_out(),
        Err("GitHub Copilot could not sign out. Try again.".to_owned())
    );
}

#[test]
fn nothing_runs_without_a_copilot_agent_that_is_on() {
    let fx = Fixture::new(&[CONNECT, USER]);
    let mut agent = fx.engine.custom_providers().unwrap().remove(0);
    agent.enabled = false;
    fx.engine.upsert_custom_provider(agent).unwrap();
    assert_eq!(fx.engine.copilot_account(), None);
    assert_eq!(fx.engine.copilot_limits(), ProviderUsage::Unsupported);
    assert_eq!(fx.read("runs"), "");

    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    assert_eq!(engine.copilot_account(), None);
}

#[test]
fn inherited_tokens_reach_neither_a_chat_nor_the_account() {
    let fx = Fixture::new(&[]);
    fx.set_env(&[("GITHUB_TOKEN", "own")]);
    let mut agents = fx.engine.agents().into_iter();
    let chat = agents
        .find(|c| c.id == UsageProvider::Copilot.id())
        .unwrap();
    assert_eq!(chat.launch.env_remove, GITHUB_TOKENS);

    let cli = fx.engine.copilot_cli().unwrap().unwrap();
    let value = |name: &str| {
        let mut vars = cli.command.get_envs();
        vars.find(|(key, _)| *key == name).unwrap().1
    };
    assert_eq!(value("GITHUB_TOKEN"), Some("own".as_ref()));
    for name in ["GH_TOKEN", "COPILOT_GITHUB_TOKEN"].iter().chain(&WITHHELD) {
        assert_eq!(value(name), None, "{name}");
    }
}

/// `npx` may have to fetch the CLI before it answers.
fn through_npx(script: &str, answers: &[&str]) -> Fixture {
    let fx = Fixture::running(script, answers);
    let npx = fx.dir.path().join("npx");
    std::fs::rename(fx.dir.path().join("copilot"), &npx).unwrap();
    fx.add(&npx);
    fx
}

#[test]
fn a_download_before_the_first_answer_is_not_cut_short() {
    let slow = FAKE.replacen("set -eu", "set -eu\nsleep 6", 1);
    let fx = through_npx(&slow, &[CONNECT, USER, PRO]);
    let account = fx.engine.copilot_account_within(Duration::from_secs(5));
    assert!(account.unwrap().unwrap().signed_in);
}

#[test]
fn a_cli_through_npx_that_goes_silent_is_ended_in_time() {
    let silent = FAKE.replacen(
        "  answer=$(sed",
        "  [ \"$method\" = connect ] || sleep 60\n  answer=$(sed",
        1,
    );
    let fx = through_npx(&silent, &[CONNECT, USER]);
    let before = Instant::now();
    let account = fx.engine.copilot_account_within(Duration::from_secs(2));
    assert_eq!(account, Some(Err(Failure::TimedOut.said())));
    assert!(before.elapsed() < Duration::from_secs(40));
}

#[test]
fn an_odd_account_answer_loses_only_its_reset() {
    let odd = r#"account.getCurrentAuth="result":["odd"]"#;
    let fx = Fixture::new(&[CONNECT, USER, odd, QUOTA]);
    let ProviderUsage::Reported { windows, .. } = fx.engine.copilot_limits() else {
        panic!("no limits");
    };
    assert_eq!(windows[0].resets_at, None);
}
