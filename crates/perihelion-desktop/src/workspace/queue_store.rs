//! The queue over a restart: each chat's follow-ups are kept in the store as
//! drafts are, and come back paused.

use perihelion_engine::SavedQueued;

use super::queue::QueuedPrompt;
use super::*;

impl Workspace {
    /// Writes the queues that changed.
    pub(super) fn save_queue(&mut self, _: &mut Context<Self>) {
        for id in self.queue.take_dirty() {
            // One on its way is kept, held, until the transcript has it: a
            // restart neither loses it nor sends it again.
            let on_way = self.queue.on_their_way(&id).map(|item| (item, true));
            let waiting = self.queue.for_thread(&id);
            let queued: Vec<SavedQueued> = on_way
                .chain(waiting.map(|item| (item, item.maybe_sent)))
                .map(|(item, maybe_sent)| SavedQueued {
                    draft: self.saved_with_files(&id, &item.draft),
                    fresh: item.fresh,
                    agent: item.agent.clone(),
                    steer: item.steer.and_then(|how| serde_json::to_value(how).ok()),
                    by_app: item.by_app,
                    maybe_sent,
                    pick: item.pick.as_ref().map(turn::encode_chat_pick),
                })
                .collect();
            if self.engine.save_queued_messages(&id, &queued).is_err() {
                // Do not put the words or other user data in logs.
                log::warn!("couldn't save the queued messages of a chat");
                self.queue.mark_dirty(id);
            }
        }
    }

    /// Takes back what waited when the app was closed. It stays paused.
    pub(super) fn load_saved_queues(&mut self) {
        let store = self.engine.store().clone();
        for id in store.threads_with_queues().unwrap_or_default() {
            let saved = match store.queued_messages(&id) {
                Ok(saved) => saved,
                Err(_) => {
                    log::warn!("couldn't read the queued messages of a chat");
                    // The next message of this chat must not write over them.
                    if store.set_queued_messages_aside(&id).is_err() {
                        log::warn!("couldn't set them aside");
                    }
                    continue;
                }
            };
            // Only a quote is checked against the chat it is from.
            let items = if saved.iter().any(|queued| queued.draft.reply.is_some()) {
                store.list_items(&id).unwrap_or_default()
            } else {
                Vec::new()
            };
            for queued in saved {
                let draft = self.revive_with_files(&id, queued.draft, &items);
                if !draft.is_empty() {
                    let steer = queued
                        .steer
                        .and_then(|how| serde_json::from_value(how).ok());
                    let item = self.queue.restore(
                        id.clone(),
                        draft,
                        queued.fresh,
                        queued.agent,
                        steer,
                        queued.by_app,
                    );
                    self.queue.set_maybe_sent(item, queued.maybe_sent);
                    let pick = queued.pick.as_deref();
                    self.queue
                        .set_pick(item, pick.and_then(turn::decode_chat_pick));
                }
            }
            self.queue.pause(id);
        }
        // What was just read needs no writing.
        self.queue.take_dirty();
    }

    /// A follow-up that was on its way could not go: it waits at the front,
    /// paused.
    pub(super) fn queue_again(&mut self, item: QueuedPrompt) {
        let thread_id = item.thread_id.clone();
        self.queue.put_back(item);
        self.queue.pause(thread_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::Root;
    use gpui_kit::{TestAppContext, size};
    use perihelion_engine::Steer;

    fn open(cx: &mut TestAppContext, data: &std::path::Path) -> Entity<Workspace> {
        let engine = Engine::open(data).unwrap();
        let mut owner = None;
        cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        cx.run_until_parked();
        owner.unwrap()
    }

    #[gpui_kit::test]
    fn the_queue_comes_back_paused_and_in_order(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let code = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(code.path()).unwrap();
        let [chat, gone] = ["A", "B"].map(|title| {
            engine
                .create_thread(&project.id, title, Isolation::ProjectRoot)
                .unwrap()
                .id
        });
        drop(engine);
        let attached = code.path().join("notes.txt");
        std::fs::write(&attached, "kept").unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::workspace::init(app);
        });

        let first = open(cx, data.path());
        first.update(cx, |ws, cx| {
            let one = ws.queue.push(chat.clone(), "one".into());
            let two = ws.queue.push_draft(
                chat.clone(),
                ComposerDraft {
                    text: "two".into(),
                    files: vec!["notes.txt".into()],
                    ..ComposerDraft::default()
                },
            );
            ws.queue.push_by_app(chat.clone(), "three".into());
            ws.queue.mark_fresh(one);
            let pick = ChatModelChoice {
                agent_id: "codex@work".into(),
                model: Some("m2".into()),
                options: [("effort".to_owned(), "low".to_owned())].into(),
            };
            ws.queue.set_pick(one, Some(pick));
            ws.queue.mark_steer(one, Steer::Queued);
            ws.queue
                .rewrite(two, "two, rewritten".into(), Some(gone.clone()));
            ws.queue.push(gone.clone(), "with a deleted chat".into());
            ws.queue.move_down(one);
            cx.notify();
        });
        first.update(cx, |ws, cx| {
            ws.engine.delete_thread(&gone, false).unwrap();
            ws.forget_chats(|id| *id == gone);
            cx.notify();
        });
        // The app is closed here.
        let again = open(cx, data.path());
        again.update(cx, |ws, _| {
            let waiting: Vec<_> = ws.queue.for_thread(&chat).cloned().collect();
            let texts: Vec<_> = waiting.iter().map(|q| q.draft.text.as_str()).collect();
            assert_eq!(texts, ["two, rewritten", "one", "three"]);
            assert_eq!(waiting[0].draft.files, ["notes.txt"]);
            assert_eq!(waiting[0].agent, Some(gone.clone()));
            assert!(waiting[2].by_app && !waiting[1].by_app);
            assert!(waiting[1].fresh);
            let pick = waiting[1].pick.as_ref().unwrap();
            assert_eq!(pick.agent_id, "codex@work");
            assert_eq!(pick.model.as_deref(), Some("m2"));
            assert_eq!(pick.options["effort"], "low");
            assert_eq!(waiting[0].pick, None);
            assert_eq!(waiting[1].steer, Some(Steer::Queued));
            assert!(ws.queue.is_paused(&chat));
            assert!(
                ws.queue.pop_next(&chat).is_none(),
                "nothing leaves by itself"
            );
            assert!(!ws.queue.has(&gone));
            assert!(ws.engine.store().queued_messages(&gone).unwrap().is_empty());
        });
    }
}
