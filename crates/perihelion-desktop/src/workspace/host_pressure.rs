//! T3 Code's warning that this computer is short on memory, CPU or disk: the
//! sidebar's notice with the chats whose agents use most, a mark on their rows,
//! and the machine's load in the thread details.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    popover::Popover,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, div, prelude::FluentBuilder as _, px,
};
use perihelion_core::{ThreadId, now_ms};
use perihelion_engine::{
    HeavyAgent, HostPressure, PressureDismissal, PressureHide, PressureKind, PressureLevel,
    PressureMonitor, ProcessOwner, hide_pressure, local_now, shown_pressure,
};

use super::Workspace;
use super::header::icon_button;
use super::render::details_card::row;
use crate::settings_view::format_bytes;
use crate::theme;

/// T3's `PRESSURE_INTERVAL`.
const INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct PressureState {
    pub(super) latest: HostPressure,
    pub(super) dismissed: Vec<PressureDismissal>,
    open: bool,
    /// The warnings shown at the last sample.
    shown: Vec<PressureKind>,
}

fn title(kind: PressureKind) -> &'static str {
    match kind {
        PressureKind::Memory => "Low on memory",
        PressureKind::Disk => "Almost out of disk space",
        PressureKind::Io => "Disk I/O waits",
        PressureKind::Cpu => "Machine overloaded",
    }
}

fn explanation(kind: PressureKind, pressure: &HostPressure) -> String {
    match kind {
        PressureKind::Memory => match &pressure.mac_memory {
            Some(Some(memory)) => match memory.agent_bytes {
                Some(bytes) => format!(
                    "Local agents and their tools use about {}. macOS can include this in \
                     Perihelion’s memory total.",
                    format_bytes(bytes)
                ),
                None => "macOS can include local agents and their tools in Perihelion’s memory \
                         total."
                    .to_owned(),
            },
            _ => "Agents keep waiting while the system frees up memory, so they may stop \
                  responding. Stopping the largest agent helps the rest."
                .to_owned(),
        },
        PressureKind::Disk => match pressure.disk_free_bytes {
            Some(free) => format!(
                "{} left where Perihelion keeps its data and worktrees. Agents fail once it is \
                 full. Remove worktrees you no longer need.",
                format_bytes(free)
            ),
            None => {
                "Agents fail once the disk is full. Remove worktrees you no longer need.".to_owned()
            }
        },
        PressureKind::Cpu => "Some tasks are waiting for a free CPU.".to_owned(),
        PressureKind::Io => "Some tasks are waiting for disk reads or writes.".to_owned(),
    }
}

/// Memory or cores, whichever the agents were ranked by.
fn usage(agent: &HeavyAgent, by_memory: bool) -> String {
    match (by_memory, agent.cpu_cores) {
        (true, _) => format_bytes(agent.memory_bytes),
        (false, 1.0) => "1 core".to_owned(),
        (false, cores) => format!("{cores} cores"),
    }
}

impl Workspace {
    /// Reads the computer every few seconds, for as long as the window lives.
    pub fn watch_pressure(&mut self, cx: &mut Context<Self>) {
        self.pressure.dismissed = self.engine.pressure_dismissals();
        cx.spawn(async move |this, cx| {
            let mut monitor = PressureMonitor::default();
            loop {
                let Ok((engine, roots)) = this.update(cx, |this, cx| {
                    let roots: Vec<(u32, ThreadId)> = this
                        .process_roots(cx)
                        .into_iter()
                        .filter_map(|(pid, owner)| match owner {
                            ProcessOwner::Chat(thread) => Some((pid, thread)),
                            ProcessOwner::Named(_) => None,
                        })
                        .collect();
                    (this.engine.clone(), roots)
                }) else {
                    break;
                };
                let (next, pressure) = cx
                    .background_spawn(async move {
                        let sample = engine.pressure_sample();
                        let pressure =
                            monitor.observe(&sample, now_ms(), || engine.agent_usage(&roots));
                        (monitor, pressure)
                    })
                    .await;
                monitor = next;
                if this
                    .update(cx, |this, cx| this.set_pressure(pressure, cx))
                    .is_err()
                {
                    break;
                }
                cx.background_executor().timer(INTERVAL).await;
            }
        })
        .detach();
    }

    pub(super) fn set_pressure(&mut self, pressure: HostPressure, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.pressure.latest, pressure);
        let shown = self.shown_warnings();
        // The next episode does not open a notice by itself.
        self.pressure.open &= !shown.is_empty();
        // A timed hide ends with no change in the readings.
        let ended = std::mem::replace(&mut self.pressure.shown, shown) != self.pressure.shown;
        let new = &self.pressure.latest;
        // The load figures move with every sample and are drawn only on demand.
        if ended
            || self.details_item("machine")
            || old.warning_kinds() != new.warning_kinds()
            || old.heaviest != new.heaviest
            || old.disk_free_bytes != new.disk_free_bytes
        {
            cx.notify();
        }
    }

    fn chat_title(&self, thread: &ThreadId) -> String {
        self.projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .find(|known| known.id == *thread)
            .map_or_else(|| "A chat".to_owned(), |known| known.title.clone())
    }

    /// What a chat's row says when its agent is among the heaviest.
    pub(super) fn strain_note(&self, thread: &ThreadId) -> Option<SharedString> {
        let pressure = &self.pressure.latest;
        let agent = pressure.culprit(thread)?;
        let by_memory = pressure.ranks_by_memory();
        let short = if by_memory {
            "low on memory"
        } else {
            "overloaded"
        };
        Some(
            format!(
                "Using {} while this machine is {short}. Stopping it helps the rest.",
                usage(agent, by_memory)
            )
            .into(),
        )
    }

    /// The warnings not hidden now.
    fn shown_warnings(&self) -> Vec<PressureKind> {
        shown_pressure(&self.pressure.dismissed, &self.pressure.latest, now_ms())
    }

    pub(super) fn hide_warnings(
        &mut self,
        kinds: &[PressureKind],
        hide: PressureHide,
        cx: &mut Context<Self>,
    ) {
        self.pressure.dismissed = hide_pressure(
            &self.pressure.dismissed,
            &self.pressure.latest,
            kinds,
            hide,
            &local_now(),
        );
        self.pressure.open = false;
        let (engine, dismissed) = (self.engine.clone(), self.pressure.dismissed.clone());
        cx.background_spawn(async move { engine.save_pressure_dismissals(&dismissed) })
            .detach();
        cx.notify();
    }

    /// The sidebar footer's warning, so it never moves the chat list.
    pub(super) fn pressure_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let kinds = self.shown_warnings();
        let title = title(*kinds.first()?);
        let shown = self.pressure.open;
        Some(
            Popover::new("host-pressure")
                .anchor(gpui_kit::Anchor::BottomLeft)
                .open(shown)
                .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                    this.pressure.open = *open;
                    cx.notify();
                }))
                .trigger(
                    icon_button("host-pressure-button", IconName::TriangleAlert)
                        .size_8()
                        .text_color(theme::palette(cx).warning)
                        .accessibility_label(title)
                        .tooltip(title),
                )
                .p_3()
                .when(shown, |popover| {
                    popover.child(self.render_pressure_notice(kinds, cx))
                })
                .into_any_element(),
        )
    }

    fn render_pressure_notice(
        &self,
        kinds: Vec<PressureKind>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pressure = &self.pressure.latest;
        let muted = theme::palette(cx).text_secondary;
        let by_memory = pressure.ranks_by_memory();
        let explained: Vec<_> = kinds
            .iter()
            .map(|kind| {
                v_flex()
                    .gap_1()
                    .child(div().text_sm().child(title(*kind)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(explanation(*kind, pressure)),
                    )
            })
            .collect();
        let agents: Vec<_> = pressure
            .heaviest
            .iter()
            .enumerate()
            .map(|(index, agent)| {
                let (open, stop) = (agent.thread.clone(), agent.thread.clone());
                let name = self.chat_title(&agent.thread);
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .child(
                        h_flex().flex_1().min_w_0().child(
                            Button::new(("pressure-chat", index))
                                .link()
                                .xsmall()
                                .max_w_full()
                                .label(name.clone())
                                .accessibility_label(name.clone())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.pressure.open = false;
                                    this.open_thread(&open, window, cx);
                                })),
                        ),
                    )
                    .child(div().text_color(muted).child(usage(agent, by_memory)))
                    .child(
                        Button::new(("pressure-stop", index))
                            .ghost()
                            .xsmall()
                            .label("Force stop")
                            .accessibility_label(format!("Force stop {name}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Err(error) = this.force_stop(&stop, None, cx) {
                                    this.notice = Some(
                                        format!("Could not force stop the agent: {error}").into(),
                                    );
                                    cx.notify();
                                }
                            })),
                    )
            })
            .collect();
        let choices = [
            (
                "Until it clears",
                IconName::CircleCheck,
                PressureHide::UntilClear,
            ),
            ("For 1 hour", IconName::Clock, PressureHide::Hour),
            ("Until tomorrow", IconName::Calendar, PressureHide::Tomorrow),
        ];
        let choices: Vec<_> = choices
            .into_iter()
            .map(|(label, icon, hide)| {
                let kinds = kinds.clone();
                h_flex().child(
                    Button::new(label)
                        .ghost()
                        .small()
                        .icon(icon)
                        .label(label)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.hide_warnings(&kinds, hide, cx)),
                        ),
                )
            })
            .collect();
        v_flex()
            .w(px(280.))
            .gap_3()
            .children(explained)
            .when(!agents.is_empty(), |notice| {
                notice.child(v_flex().gap_1().children(agents))
            })
            .child(
                v_flex()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(div().text_xs().text_color(muted).child("Dismiss notice"))
                    .children(choices),
            )
            .into_any_element()
    }

    /// CPU, memory and disk in the thread details, coloured by whether work
    /// stalls on them.
    pub(super) fn machine_load_rows(&self, cx: &App) -> Vec<AnyElement> {
        if !self.details_item("machine") {
            return Vec::new();
        }
        let pressure = &self.pressure.latest;
        let palette = theme::palette(cx);
        let line = |id: &'static str, icon, level, label: String, hint: String| {
            row(id, icon, &label, cx)
                .w_full()
                .when(level == PressureLevel::Elevated, |row| {
                    row.text_color(palette.warning)
                })
                .when(level == PressureLevel::Severe, |row| {
                    row.text_color(cx.theme().danger)
                })
                .tooltip(hint)
                .into_any_element()
        };
        let cpu = pressure.cpu_used.map_or_else(
            || "Unavailable".to_owned(),
            |used| format!("{}%", (used * 100.0).round()),
        );
        let cpu_hint = match (pressure.cpu, pressure.cpus) {
            (PressureLevel::None, 1) => "1 CPU".to_owned(),
            (PressureLevel::None, cpus) => format!("{cpus} CPUs"),
            _ => explanation(PressureKind::Cpu, pressure),
        };
        let mut rows = vec![line(
            "machine-cpu",
            IconName::Cpu,
            pressure.cpu,
            format!("CPU · {cpu}"),
            cpu_hint,
        )];
        if let (Some(total), Some(available)) = (pressure.memory_total, pressure.memory_available) {
            let hint = if pressure.memory == PressureLevel::None {
                format!("{} available", format_bytes(available))
            } else {
                "Agents keep waiting while the system frees up memory.".to_owned()
            };
            rows.push(line(
                "machine-memory",
                IconName::MemoryStick,
                pressure.memory,
                format!(
                    "Memory · {} / {}",
                    format_bytes(total.saturating_sub(available)),
                    format_bytes(total)
                ),
                hint,
            ));
        }
        if let Some((free, total)) = pressure.disk_space {
            let free_of = format!("{} free of {}", format_bytes(free), format_bytes(total));
            let hint = match pressure.disk {
                PressureLevel::Severe => format!(
                    "Almost out of disk space · {free_of}. Agents fail once the disk is full. Free \
                     space or remove unused worktrees."
                ),
                PressureLevel::Elevated => format!("Running low on disk space · {free_of}"),
                PressureLevel::None => free_of,
            };
            rows.push(line(
                "machine-disk",
                IconName::HardDrive,
                pressure.disk,
                format!(
                    "Disk · {} / {}",
                    format_bytes(total.saturating_sub(free)),
                    format_bytes(total)
                ),
                hint,
            ));
        }
        if pressure.io != PressureLevel::None {
            let wait = if pressure.io == PressureLevel::Severe {
                "High wait time"
            } else {
                "Elevated wait time"
            };
            rows.push(line(
                "machine-io",
                IconName::HardDrive,
                pressure.io,
                format!("Disk I/O · {wait}"),
                explanation(PressureKind::Io, pressure),
            ));
        }
        rows
    }
}

#[cfg(test)]
mod tests;
