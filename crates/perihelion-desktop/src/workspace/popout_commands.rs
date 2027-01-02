//! The built-in `/` commands typed in a chat's own window. Each acts on that
//! chat; those about the app bring the main window forward.

use super::right_panel::Surface;
use super::*;

const MAIN_ONLY: &str = "Bring the chat back to use this command.";

/// What became of a command typed in a window.
pub(super) enum Slash {
    /// It is a message of the chat, sent as these words.
    Send(String),
    Done,
    Refused(SharedString),
}

/// Whether a window carries out `command`. The others work in the main
/// window's own box, bars or dialogs.
pub(super) fn popped_runs(command: SlashCommand) -> bool {
    use SlashCommand::*;
    matches!(
        command,
        Plan | Default
            | Review
            | Explorer
            | Terminal
            | Settings
            | Fork
            | Push
            | New
            | Clear
            | Rename
            | Export
            | Model
            | Memory
            | Import
            | Tour
            | Ship
            | Update
            | Continue
            | UsageLimits
            | Wrapped
    )
}

impl Workspace {
    /// Runs `command` for the chat `id`. Call it in the main window.
    pub(super) fn popped_slash(
        &mut self,
        id: &ThreadId,
        command: SlashCommand,
        args: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Slash {
        if !popped_runs(command) {
            return Slash::Refused(MAIN_ONLY.into());
        }
        let Some(thread) = self.popped_thread(id) else {
            return Slash::Done;
        };
        use SlashCommand::*;
        match command {
            Plan | Default => {
                let mode = match command {
                    Plan => InteractionMode::Plan,
                    _ => InteractionMode::Default,
                };
                self.popped_plan_mode(id, mode, cx);
                if !args.is_empty() {
                    return Slash::Send(args.to_owned());
                }
            }
            Tour => return Slash::Send(perihelion_engine::tour_prompt(args)),
            Clear => {
                if let Err(error) = self.engine.arm_fresh_session(id) {
                    let why = format!("Couldn't start a fresh session: {error}");
                    return Slash::Refused(why.into());
                }
            }
            Review => self.popped_show(id, Surface::Diff, cx),
            Explorer => self.popped_toggle(id, Surface::Files, cx),
            Terminal => self.popped_toggle(id, Surface::Terminal, cx),
            Model => return self.popped_slash_model(&thread, args, cx),
            Continue => {
                if !self.interrupted.contains_key(id) {
                    let why = "This chat has no turn that was cut off when Perihelion closed.";
                    return Slash::Refused(why.into());
                }
                self.continue_interrupted(id, false, window, cx);
            }
            // These ask or tell in the main window.
            Ship | Update => {
                let stop = matches!(args.to_lowercase().as_str(), "stop" | "off" | "cancel");
                if command == Ship && !stop && !args.is_empty() {
                    let why = "Use /ship to ship this chat, or /ship stop.";
                    return Slash::Refused(why.into());
                }
                window.activate_window();
                self.told_popout(id, cx, |this, cx| match command {
                    Ship if stop => this.stop_shipping_of(id, cx),
                    Ship => this.confirm_ship_of(&thread, window, cx),
                    _ => this.update_from_base_of(id, window, cx),
                });
            }
            Settings => {
                window.activate_window();
                self.open_settings(window, cx);
            }
            UsageLimits => {
                window.activate_window();
                self.show_usage_limits(window, cx);
            }
            Wrapped => {
                window.activate_window();
                self.open_wrapped(window, cx);
            }
            Import => {
                window.activate_window();
                self.start_import(&thread.project_id, args, window, cx);
            }
            Rename => {
                window.activate_window();
                self.start_rename(id.clone(), false, window, cx);
            }
            // The main window opens this chat for them, and does them there.
            _ => {
                window.activate_window();
                // Not `open_thread`, which raises the chat's window over this one.
                self.open_thread_inner(id, true, window, cx);
                self.settle_model_fallback(cx);
                if !self.shows(id) {
                    return Slash::Refused(MAIN_ONLY.into());
                }
                match command {
                    Fork => self.fork_thread_id(id, window, cx),
                    Push => self.push_branch(cx),
                    Export => self.export_thread(cx),
                    New => self.new_chat(window, cx),
                    _ => {
                        self.panel = Panel::Memory;
                        self.refresh_side_data(cx);
                    }
                }
            }
        }
        Slash::Done
    }

    fn popped_slash_model(
        &mut self,
        thread: &Thread,
        query: &str,
        cx: &mut Context<Self>,
    ) -> Slash {
        if query.is_empty() {
            return Slash::Refused("Pick the model below the message box.".into());
        }
        if self.picks_locked(Some(&thread.id)) {
            return Slash::Refused("This chat is busy. Try again in a moment.".into());
        }
        let Some((choice, _)) = self.popped_pick(thread) else {
            return Slash::Refused("The agent of this chat is not available.".into());
        };
        let Some(model) = util::pick_by_name(&self.known_models(&choice), query) else {
            let why = format!("No model matches \"{query}\".");
            return Slash::Refused(why.into());
        };
        self.popped_model(&thread.id, model, cx);
        Slash::Done
    }
}
