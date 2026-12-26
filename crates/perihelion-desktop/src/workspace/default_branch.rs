//! Git steps of the details card that look at the branch first.

use super::*;

impl Workspace {
    /// Fast-forwards the open chat's branch to its upstream.
    pub(super) fn pull_branch(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let workdir = open.workdir.clone();
        let named = self.main_repository_prefix();
        let revision = self.revision;
        if !self.claim_folder(&workdir, cx) {
            return;
        }
        let busy = self.git_busy.clone();
        self.progress("Pulling latest changes...");
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.pull(&thread_id) })
                .await;
            release_git(&busy, &workdir, cx);
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(pulled) if pulled.moved => this.succeed(format!(
                        "{named}Pulled. Updated {} from {}",
                        pulled.branch, pulled.upstream
                    )),
                    Ok(pulled) => this.succeed(format!(
                        "{named}Already up to date. {} is already synchronized.",
                        pulled.branch
                    )),
                    Err(error) => this.fail_and_keep(&format!("{named}Pull failed"), error),
                }
                if this.revision == revision {
                    this.refresh_side_data(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}
