//! The terminal of an agent that Perihelion cannot install, opened in its row
//! as T3 Code does.

use super::*;
use crate::terminal_view::{TerminalExited, TerminalView};

pub(super) struct SetupTerminal {
    /// The agent whose row it was opened in.
    pub(super) id: String,
    pub(super) view: Entity<TerminalView>,
    /// Whether a program ran at the last change: its end is read for an install.
    busy: bool,
    _changed: Subscription,
    _exited: Subscription,
}

impl OnboardingView {
    /// The agent whose terminal runs a program, an install perhaps: it is not closed unasked.
    pub(super) fn busy_terminal(&self, cx: &App) -> Option<&str> {
        self.setup
            .terminal
            .as_ref()
            .filter(|terminal| terminal.view.read(cx).is_busy())
            .map(|terminal| &terminal.id[..])
    }

    fn open_install_terminal(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self
            .computer
            .home
            .clone()
            .unwrap_or_else(|| self.engine.data_dir().to_path_buf());
        let environment = std::env::var("PERIHELION_TERMINAL_SHELL").ok();
        let shell = self.settings.new_terminal_shell(environment.as_deref());
        let view = cx.new(
            |cx| match shell.map(|path| path.to_string_lossy().into_owned()) {
                Some(shell) => TerminalView::with_command_env(
                    cwd,
                    &shell,
                    // PowerShell and cmd do not take a login flag.
                    if cfg!(windows) { &[] } else { &["-l"] },
                    vec![("SHELL".into(), shell.clone())],
                    Vec::new(),
                    window,
                    cx,
                ),
                None => TerminalView::new(cwd, window, cx),
            },
        );
        let changed = cx.observe(&view, |this, view, cx| {
            let busy = view.read(cx).is_busy();
            let Some(terminal) = &mut this.setup.terminal else {
                return;
            };
            if std::mem::replace(&mut terminal.busy, busy) && !busy {
                this.with_panel(cx, |panel, cx| panel.welcome_recheck(cx));
            }
            cx.notify();
        });
        let exited = cx.subscribe(&view, |this, _, _: &TerminalExited, cx| {
            this.setup.terminal = None;
            this.with_panel(cx, |panel, cx| panel.welcome_recheck(cx));
            cx.notify();
        });
        window.focus(&view.read(cx).focus_handle(), cx);
        self.setup.terminal = Some(SetupTerminal {
            id: id.to_owned(),
            view,
            busy: false,
            _changed: changed,
            _exited: exited,
        });
        cx.notify();
    }

    /// What the row of an agent Perihelion cannot install says.
    pub(super) fn terminal_step(
        &self,
        id: &str,
        name: &str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.setup.terminal.as_ref().is_some_and(|t| t.id == id);
        let agent = id.to_owned();
        v_flex()
            .gap_2()
            .child(muted(
                look,
                format!("Perihelion cannot install {name} for you. Install it in a terminal here, following its own instructions, then press Check again."),
            ))
            .when(!open, |this| {
                this.child(h_flex().child(
                    Button::new(SharedString::from(format!("welcome-terminal-{id}")))
                        .primary()
                        .small()
                        .label("Open terminal")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_install_terminal(&agent, window, cx)
                        })),
                ))
            })
            .into_any_element()
    }

    /// The terminal of the row, shown for as long as it is open, whatever the agent became.
    pub(super) fn terminal_box(&self, id: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let terminal = self.setup.terminal.as_ref().filter(|t| t.id == id)?;
        Some(
            v_flex()
                .gap_2()
                .child(
                    h_flex().justify_end().child(
                        Button::new(SharedString::from(format!("welcome-terminal-close-{id}")))
                            .ghost()
                            .xsmall()
                            .label("Close terminal")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.setup.terminal = None;
                                cx.notify();
                            })),
                    ),
                )
                .child(div().h(px(260.)).child(terminal.view.clone()))
                .into_any_element(),
        )
    }
}
