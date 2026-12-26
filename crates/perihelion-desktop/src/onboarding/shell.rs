//! The terminal of an agent that Perihelion cannot install, opened in its row
//! as T3 Code does.

use super::*;
use crate::terminal_view::{TerminalExited, TerminalView};

pub(super) struct SetupTerminal {
    pub(super) view: Entity<TerminalView>,
    /// Whether a program ran at the last change: its end is read for an install.
    busy: bool,
    _changed: Subscription,
    _exited: Subscription,
}

impl OnboardingView {
    fn open_install_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            view,
            busy: false,
            _changed: changed,
            _exited: exited,
        });
        cx.notify();
    }

    pub(super) fn terminal_step(
        &self,
        id: &str,
        name: &str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let terminal = self.setup.terminal.as_ref();
        v_flex()
            .gap_2()
            .child(muted(
                look,
                format!("Perihelion cannot install {name} for you. Install it in a terminal here, following its own instructions, then press Check again."),
            ))
            .child(match terminal {
                None => h_flex().child(
                    Button::new(SharedString::from(format!("welcome-terminal-{id}")))
                        .primary()
                        .small()
                        .label("Open terminal")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_install_terminal(window, cx)
                        })),
                ),
                Some(_) => h_flex().justify_end().child(
                    Button::new(SharedString::from(format!("welcome-terminal-close-{id}")))
                        .ghost()
                        .xsmall()
                        .label("Close terminal")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.setup.terminal = None;
                            cx.notify();
                        })),
                ),
            })
            .children(terminal.map(|terminal| div().h(px(260.)).child(terminal.view.clone())))
            .into_any_element()
    }
}
