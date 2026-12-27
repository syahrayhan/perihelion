//! How Kiro is started.

use std::path::Path;
use std::time::Duration;

use perihelion_acp::AgentLaunch;

/// Kiro's V3 engine, which has the `autopilot` option and the agent list, with
/// the access tokens kept inside Kiro. As T3 Code starts it.
const V3: [&str; 2] = ["--agent-engine=v3", "--auth-method=cli"];

/// Adds them when this `kiro-cli` takes them: an older one would refuse to
/// start. Runs the program once, so only off the UI thread.
pub(crate) fn use_v3(launch: &mut AgentLaunch, workdir: &Path) {
    if launch.args.iter().any(|a| a.starts_with("--agent-engine")) {
        return;
    }
    let mut probe = launch.args.clone();
    probe.extend(V3.map(str::to_owned));
    probe.push("--help".to_owned());
    let limit = Duration::from_secs(10);
    if perihelion_acp::launch_output(launch, &probe, workdir, limit)
        .is_ok_and(|output| output.status.success())
    {
        launch.args.extend(V3.map(str::to_owned));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn v3_is_asked_for_only_where_the_cli_takes_it() {
        let dir = tempfile::tempdir().unwrap();
        let args = |script: &str| {
            // A shell stands in for `kiro-cli`: never the machine's own.
            let mut launch = AgentLaunch {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into(), "kiro-cli".into()],
                ..AgentLaunch::default()
            };
            use_v3(&mut launch, dir.path());
            launch.args.split_off(3)
        };
        assert_eq!(args(r#"test "$1" = --agent-engine=v3"#), V3);
        assert!(args("exit 2").is_empty());
    }
}
