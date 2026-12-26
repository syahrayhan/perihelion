//! The warning with made-up readings.

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use perihelion_engine::{HeavyAgent, HostPressure, PressureKind, PressureLevel};

use super::super::shortcuts::tests::window_with_chats;
use super::*;

fn strained(thread: &ThreadId) -> HostPressure {
    HostPressure {
        memory: PressureLevel::Severe,
        heaviest: vec![HeavyAgent {
            thread: thread.clone(),
            memory_bytes: 3 << 30,
            cpu_cores: 0.0,
        }],
        severe_since: [(PressureKind::Memory, 1)].into(),
        ..Default::default()
    }
}

#[gpui_kit::test]
fn a_strained_computer_is_named_until_the_notice_is_hidden(cx: &mut TestAppContext) {
    let (owner, window, ids, _dirs) = window_with_chats(cx, &["Build", "Other"]);
    cx.update_window(window, |_, window, app| {
        owner.update(app, |this, cx| {
            assert!(this.pressure_button(cx).is_none());
            this.set_pressure(strained(&ids[0]), cx);
            assert!(this.pressure_button(cx).is_some());
            assert_eq!(
                this.strain_note(&ids[0]).unwrap().as_ref(),
                "Using 3.00 GB while this machine is low on memory. Stopping it helps the rest."
            );
            assert!(this.strain_note(&ids[1]).is_none());
        });
        window.render_frame(app);
        assert!(window.try_find("host-pressure-button").is_some());
        owner.update(app, |this, cx| {
            this.hide_warnings(&[PressureKind::Memory], PressureHide::UntilClear, cx);
            assert!(this.pressure_button(cx).is_none());
            // Hidden only as a notice: the row still says what weighs.
            assert!(this.strain_note(&ids[0]).is_some());
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, _, app| {
        let engine = owner.read(app).engine.clone();
        assert_eq!(engine.pressure_dismissals().len(), 1);
    })
    .unwrap();
}

#[gpui_kit::test]
fn machine_load_shows_only_once_turned_on(cx: &mut TestAppContext) {
    let (owner, window, _, _dirs) = window_with_chats(cx, &["Build"]);
    cx.update_window(window, |_, _, app| {
        owner.update(app, |this, cx| {
            this.set_pressure(
                HostPressure {
                    cpu_used: Some(0.5),
                    memory_total: Some(8 << 30),
                    memory_available: Some(4 << 30),
                    disk_space: Some((1 << 30, 10 << 30)),
                    ..Default::default()
                },
                cx,
            );
            assert!(this.machine_load_rows(cx).is_empty());
            this.edit_settings(
                |settings| {
                    crate::workspace::details_rows::toggle_item(
                        &mut settings.hidden_details,
                        "machine",
                    )
                },
                cx,
            );
            assert_eq!(this.machine_load_rows(cx).len(), 3);
        });
    })
    .unwrap();
}
