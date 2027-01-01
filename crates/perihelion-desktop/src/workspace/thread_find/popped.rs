//! Find in the transcript of a chat's own window: the main window's search and
//! marks, with a bar and a scroll of that window's own.

use super::*;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{ScrollHandle, Subscription};

/// The Find bar of a window.
pub(in crate::workspace) struct PopFind {
    finder: Finder,
    input: Entity<InputState>,
    /// The selected match is still to be scrolled to.
    jump: Rc<Cell<bool>>,
    /// The state of the reply the selected match is in, as last drawn.
    reply: RefCell<Option<WeakEntity<TextViewState>>>,
    _typed: Subscription,
}

/// The messages a window shows in full, and so can be searched.
fn searched_here(item: &Item) -> bool {
    matches!(
        item.kind,
        ItemKind::UserMessage | ItemKind::AssistantMessage
    )
}

impl Workspace {
    /// The search whose matches the transcript of `thread` marks.
    pub(super) fn finder_of(&self, thread: &ThreadId) -> Option<&Finder> {
        match self.popouts.get(thread) {
            Some(popout) => popout.find.as_ref().map(|find| &find.finder),
            None => (self.thread_find.as_ref()).filter(|find| find.thread == *thread),
        }
    }

    /// The room the Find bar takes above the transcript of `thread`, which
    /// starts below it: nothing jumped to, the first message too, is under it.
    pub(in crate::workspace) fn find_room(&self, thread: &ThreadId) -> Pixels {
        use crate::find_bar::{GAP, HEIGHT};
        match self.finder_of(thread) {
            Some(_) => HEIGHT + GAP,
            None => px(0.),
        }
    }

    fn pop_find_mut(&mut self, id: &ThreadId) -> Option<&mut PopFind> {
        self.popouts.get_mut(id)?.find.as_mut()
    }

    /// Opens the bar of the window of `id`, which `window` is, or focuses it.
    pub(in crate::workspace) fn popped_open_find(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.popouts.contains_key(id) {
            return;
        }
        if self.pop_find_mut(id).is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in thread"));
            let chat = id.clone();
            let typed = cx.subscribe(&input, move |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    this.popped_find_typed(&chat, &text, cx);
                }
            });
            let find = PopFind {
                finder: Finder::new(id.clone()),
                input,
                jump: Rc::default(),
                reply: RefCell::default(),
                _typed: typed,
            };
            if let Some(popout) = self.popouts.get_mut(id) {
                // The bar takes its room from the transcript, whose end stays in view.
                let scroll = &popout.pane.scroll;
                if scroll.offset().y <= px(1.) - scroll.max_offset().y {
                    scroll.scroll_to_bottom();
                }
                popout.find = Some(find);
            }
        }
        if let Some(find) = self.pop_find_mut(id) {
            find.input.update(cx, |input, cx| input.focus(window, cx));
            window.dispatch_action(Box::new(gpui_kit::component::input::SelectAll), cx);
        }
        cx.notify();
    }

    fn popped_find_typed(&mut self, id: &ThreadId, text: &str, cx: &mut Context<Self>) {
        let Some(find) = self.pop_find_mut(id) else {
            return;
        };
        if !find.finder.set_query(text) || find.finder.query.is_empty() {
            return cx.notify();
        }
        let items: Vec<Item> = (self.items_shown(id).iter())
            .filter(|item| searched_here(item))
            .cloned()
            .collect();
        let Some(find) = self.pop_find_mut(id) else {
            return;
        };
        let due = find.finder.due(&items, None);
        let query = find.finder.query.clone();
        let chat = id.clone();
        let task = cx.background_spawn(async move { counted(due, &query) });
        find.finder.searching = Some(cx.spawn(async move |this, cx| {
            let found = task.await;
            let _ = this.update(cx, |this, cx| this.popped_searched(&chat, found, cx));
        }));
        cx.notify();
    }

    fn popped_searched(&mut self, id: &ThreadId, found: Vec<Found>, cx: &mut Context<Self>) {
        let items = self.items_shown(id).to_vec();
        let Some(find) = self.pop_find_mut(id) else {
            return;
        };
        find.finder.searching = None;
        // The places are of the messages searched, not of all: by id.
        let mut index = Index::default();
        for mut found in found {
            if let Some(ix) = items.iter().position(|item| item.id == found.id) {
                found.ix = ix;
                index.add(found);
            }
        }
        index.indexed = true;
        *find.finder.index.get_mut() = index;
        // shortcut: the last match, where a window reads; the main window takes
        // the first in view.
        let last = (find.finder.index.borrow().hits.last())
            .map(|&(ix, count)| (items[ix].id.clone(), count - 1));
        if let Some(selected) = last {
            find.finder.selected = Some(selected);
            find.finder.reveal.set(true);
            find.jump.set(true);
        }
        cx.notify();
    }

    pub(super) fn popped_find_step(
        &mut self,
        id: &ThreadId,
        backwards: bool,
        cx: &mut Context<Self>,
    ) {
        let items = self.items_shown(id).to_vec();
        let Some(find) = self.pop_find_mut(id) else {
            return;
        };
        if find.finder.searching.is_some() {
            return;
        }
        let hit = {
            let cache = find.finder.index.borrow();
            let n = cache.total();
            if n == 0 {
                return;
            }
            let at = match (find.finder.position(&items, &cache), backwards) {
                (None, false) => 0,
                (None, true) => n - 1,
                (Some(i), true) => (i + n - 1) % n,
                (Some(i), false) => (i + 1) % n,
            };
            cache.nth(at)
        };
        if let Some((ix, occurrence)) = hit {
            find.finder.selected = Some((items[ix].id.clone(), occurrence));
            find.finder.reveal.set(true);
            find.jump.set(true);
            cx.notify();
        }
    }

    pub(super) fn popped_close_find(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(find) = self
            .popouts
            .get_mut(id)
            .and_then(|popout| popout.find.take())
        else {
            return;
        };
        find.finder.clear_marks(cx);
        if let Some(input) = self.input_of(Some(id)) {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    pub(in crate::workspace) fn render_popped_find(
        &self,
        id: &ThreadId,
        items: &[Item],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let find = self.popouts.get(id)?.find.as_ref()?;
        // What arrived since the search.
        if find.finder.searching.is_none() {
            find.finder.refresh_from(items, Some(0), None);
        }
        Some(self.find_strip(&find.finder, items, &find.input, Some(id), cx))
    }

    /// Notes the drawn state of a window's reply, for [`Self::found_row`].
    pub(in crate::workspace) fn note_found_reply(
        &self,
        item: &Item,
        state: &Entity<TextViewState>,
    ) {
        let find = (self.popouts.get(&item.thread_id)).and_then(|popout| popout.find.as_ref());
        if let Some(find) = find
            && find.finder.occurrence_in(&item.id).is_some()
        {
            *find.reply.borrow_mut() = Some(state.downgrade());
        }
    }

    /// `row` of a window's transcript, which `scroll` moves, brought into view
    /// once it holds the match gone to.
    pub(in crate::workspace) fn found_row(
        &self,
        item: &Item,
        row: AnyElement,
        scroll: &ScrollHandle,
    ) -> AnyElement {
        let find = (self.popouts.get(&item.thread_id)).and_then(|popout| popout.find.as_ref());
        let selected = find.and_then(|find| Some((find, find.finder.occurrence_in(&item.id)?)));
        let Some((find, occurrence)) = selected.filter(|(find, _)| find.jump.get()) else {
            return row;
        };
        let (jump, scroll) = (find.jump.clone(), scroll.clone());
        let reply =
            (find.reply.borrow().clone()).filter(|_| item.kind == ItemKind::AssistantMessage);
        let (layouts, query) = (find.finder.layouts.clone(), find.finder.query.clone());
        let id = item.id.clone();
        div()
            .relative()
            .w_full()
            .child(row)
            // After the row in the same frame, so its layouts stand.
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let line = line_in_reply(reply.as_ref(), &query, occurrence, cx)
                            .or_else(|| {
                                let layouts = layouts.borrow();
                                let layout = layouts.get(&(id, 0))?;
                                let range = find_ranges(&layout.text(), &query)
                                    .into_iter()
                                    .nth(occurrence)?;
                                let at = layout.position_for_index(range.start)?;
                                Some(Bounds::new(at, size(px(1.), layout.line_height())))
                            })
                            .unwrap_or(bounds);
                        scroll_to_line(&scroll, line, window);
                        jump.set(false);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .into_any_element()
    }
}

impl Workspace {
    /// `row` of a window's transcript, brought into view once it is the
    /// message a quote's link asked for.
    // shortcut: to the message, not to the quoted words in it.
    pub(in crate::workspace) fn quoted_row(
        &self,
        item: &Item,
        row: AnyElement,
        scroll: &ScrollHandle,
    ) -> AnyElement {
        let Some(popout) = self.popouts.get(&item.thread_id) else {
            return row;
        };
        if popout.quoted.borrow().as_ref() != Some(&item.id) {
            return row;
        }
        let (quoted, scroll) = (popout.quoted.clone(), scroll.clone());
        div()
            .relative()
            .w_full()
            .child(row)
            .child(
                canvas(
                    move |bounds, window, _| {
                        scroll_to_line(&scroll, bounds, window);
                        quoted.borrow_mut().take();
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .into_any_element()
    }
}

/// Where the match `occurrence` of `query` stands in a drawn reply.
fn line_in_reply(
    state: Option<&WeakEntity<TextViewState>>,
    query: &str,
    occurrence: usize,
    cx: &App,
) -> Option<Bounds<Pixels>> {
    let state = state?.upgrade()?;
    let state = state.read(cx);
    let rendered = state.rendered_text();
    let ranges = find_ranges(rendered.as_str(), query);
    find_ranges(rendered.source(), query)
        .into_iter()
        .find_map(|at| {
            let found = rendered.range_for_source(at.clone())?;
            (ranges.partition_point(|range| range.start < found.start) == occurrence)
                .then(|| state.bounds_for_source_offset(at.start, CaretAffinity::Downstream))?
        })
}

/// Scrolls so that `line` is in view, if it is not.
fn scroll_to_line(scroll: &ScrollHandle, line: Bounds<Pixels>, window: &mut Window) {
    let view = scroll.bounds();
    if line.top() >= view.top() && line.bottom() <= view.bottom() {
        return;
    }
    let margin = (view.size.height / 2.).min(REVEAL_MARGIN);
    let at = scroll.offset();
    let y = (at.y - (line.top() - view.top() - margin))
        .max(-scroll.max_offset().y)
        .min(px(0.));
    scroll.set_offset(gpui_kit::point(at.x, y));
    window.refresh();
}

#[cfg(test)]
mod tests {
    use super::super::super::shortcuts::tests::memory_window;
    use super::*;
    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt as _;

    fn item(thread: &ThreadId, kind: ItemKind, text: &str) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: thread.clone(),
            kind,
            text: text.into(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            created_at: 1,
        }
    }

    #[gpui_kit::test]
    fn the_windows_find_searches_its_own_transcript(cx: &mut TestAppContext) {
        let (ws, main, ids, _dirs) = memory_window(cx, &["One", "Two"]);
        cx.update(crate::workspace::init);
        let one = ids[0].clone();
        cx.update_window(main, |_, window, app| {
            ws.update(app, |ws, cx| {
                ws.settings.thread_popout_windows = true;
                ws.open_thread(&one, window, cx);
                ws.pop_out(&one, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(main, |_, window, app| {
            ws.update(app, |ws, cx| ws.open_thread(&ids[1], window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let window = (cx.windows().into_iter())
            .find(|window| *window != main)
            .unwrap();
        // Far above the end, where the window starts.
        ws.update(cx, |ws, cx| {
            let mut items = vec![
                item(&one, ItemKind::UserMessage, "a needle, and a needle"),
                item(&one, ItemKind::AssistantMessage, "the **needle** is here"),
            ];
            items.extend((0..40).map(|n| {
                let text = format!("filler {n}\n\nmore filler");
                item(&one, ItemKind::AssistantMessage, &text)
            }));
            let pane = &mut ws.popouts.get_mut(&one).unwrap().pane;
            pane.items = items;
            pane.scroll_to_bottom();
            cx.notify();
        });
        let draw = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| window.render_frame(app))
                .unwrap();
            cx.run_until_parked();
        };
        let at = |cx: &mut TestAppContext| {
            ws.read_with(cx, |ws, _| ws.popouts[&one].pane.scroll.offset().y)
        };
        draw(cx);
        let bottom = at(cx);
        cx.update_window(window, |_, window, app| window.press("secondary-f", app))
            .unwrap();
        draw(cx);
        draw(cx);
        ws.read_with(cx, |ws, _| {
            let scroll = &ws.popouts[&one].pane.scroll;
            let end = -scroll.max_offset().y;
            assert!(end < bottom && scroll.offset().y == end, "{end:?}");
        });
        ws.update(cx, |ws, cx| ws.popped_find_typed(&one, "needle", cx));
        draw(cx);
        draw(cx);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            // Nothing the transcript shows is under the bar.
            let bar = window.find("find-bar").bounds();
            let transcript = ws.read(app).popouts[&one].pane.scroll.bounds();
            assert!(transcript.top() >= bar.bottom(), "{transcript:?} {bar:?}");
        })
        .unwrap();
        ws.read_with(cx, |ws, _| {
            let finder = ws.finder_of(&one).unwrap();
            assert_eq!(finder.index.borrow().total(), 3);
            // The main window's own find is not touched.
            assert!(ws.thread_find.is_none() && ws.finder_of(&ids[1]).is_none());
        });
        assert!(at(cx) > bottom, "{:?} {bottom:?}", at(cx));
        cx.update_window(window, |_, window, app| window.press("escape", app))
            .unwrap();
        draw(cx);
        ws.read_with(cx, |ws, _| assert!(ws.finder_of(&one).is_none()));
    }
}
