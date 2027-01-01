//! Update from base: merges the base branch into the open chat's branch
//! (`/update` or Update branch in the pull request panel). Conflicts go to
//! the chat's agent, which resolves them and commits the merge.

use perihelion_engine::BaseUpdate;

use super::*;

impl Workspace {
    /// Merges the base branch into the open chat's branch off the UI thread.
    pub(super) fn update_from_base(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            self.notice = Some("Open a chat to update its branch.".into());
            return;
        };
        self.update_from_base_of(&id, window, cx);
    }

    /// [`Self::update_from_base`] for the chat `thread_id`.
    pub(super) fn update_from_base_of(
        &mut self,
        thread_id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(Some(thread)) = self.engine.store().get_thread(thread_id) else {
            return;
        };
        if thread.worktree_path.is_none() {
            self.notice = Some(
                "Update from base needs a chat with its own worktree. Start one with New chat \
                 (Worktree)."
                    .into(),
            );
            return;
        }
        let thread_id = thread.id.clone();
        let Some(workdir) = self.draft_workdir(&thread_id) else {
            return;
        };
        if self.thread_busy(&thread_id) {
            self.notice = Some("Wait for the agent to finish before updating the branch.".into());
            return;
        }
        if !self.claim_folder(&workdir, cx) {
            return;
        }
        let busy = self.git_busy.clone();
        self.notice = Some("Merging the base branch\u{2026}".into());
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let result = cx
                .background_spawn(async move { engine.update_from_base(&id) })
                .await;
            // Freed before the conflicts go to the agent, and even when this window is gone.
            release_git(&busy, &workdir, cx);
            let _ = this.update_in(cx, |this, window, cx| {
                this.apply_base_update(&thread_id, result, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn apply_base_update(
        &mut self,
        thread_id: &ThreadId,
        result: perihelion_engine::Result<BaseUpdate>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(BaseUpdate::UpToDate { base }) => {
                self.notice =
                    Some(format!("The branch already has everything from {base}.").into());
            }
            Ok(BaseUpdate::Merged { base }) => {
                self.notice = Some(format!("Merged {base} into this chat's branch.").into());
                self.refresh_side_data(cx);
                self.refresh_popped_panel(thread_id, cx);
            }
            Ok(BaseUpdate::Conflicts {
                base,
                files,
                prompt,
            }) => {
                let count = files.len();
                let plural = if count == 1 { "" } else { "s" };
                if self.still_on_screen(thread_id)
                    && self.send_made_prompt(thread_id, prompt, window, cx)
                {
                    self.notice = Some(
                        format!(
                            "Merging {base} conflicted in {count} file{plural}. The agent is \
                             resolving them."
                        )
                        .into(),
                    );
                } else {
                    self.keep_line(
                        super::toasts::Kind::Warning,
                        format!(
                            "Merging {base} conflicted in {count} file{plural}. The merge is \
                             still in progress; run /update again to send the conflicts to \
                             the agent."
                        ),
                    );
                }
                self.refresh_side_data(cx);
                self.refresh_popped_panel(thread_id, cx);
            }
            Err(error) => self.fail_and_keep("Couldn't update from base", error),
        }
    }
}
