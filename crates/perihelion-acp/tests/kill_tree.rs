//! `kill_tree`, on a process of the test's own.

#![cfg(unix)]

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use perihelion_acp::processes::started_at;
use perihelion_acp::{AgentConnection, AgentLaunch};

#[test]
fn a_hurried_kill_does_not_wait_for_a_tree_that_ignores_term() {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let script = "trap '' TERM; read -r init; \
        echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}'; \
        : > ready; exec sleep 30";
    let (connection, _events) = AgentConnection::spawn(
        AgentLaunch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            ..Default::default()
        },
        dir.path().into(),
        Default::default(),
    )
    .unwrap();
    while !ready.exists() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid = connection.pid();
    let asked = Instant::now();
    connection.kill_tree(&AtomicBool::new(true)).unwrap();
    // Unhurried, it gets a second to leave.
    assert!(
        asked.elapsed() < Duration::from_millis(900),
        "{:?}",
        asked.elapsed()
    );
    while started_at(pid).is_some() {
        assert!(asked.elapsed() < Duration::from_secs(10), "it lives on");
        std::thread::sleep(Duration::from_millis(10));
    }
}
