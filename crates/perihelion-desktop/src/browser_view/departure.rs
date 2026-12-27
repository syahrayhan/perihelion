//! Leaving a page for another one. WebKit asks a page itself only for a load on its own site
//! (see `before_leave`), so for any other one the page is asked here, before the load.

use std::time::Duration;

use async_channel::{Receiver, bounded};
use gpui_kit::{AsyncApp, Context, Task, WeakEntity};
use wry::WebViewExtMacOS as _;

use super::asks::Answer;
use super::{BrowserEvent, BrowserView, before_leave, is_web, navigation};

/// How long a page has to say whether it objects; then it is left.
const ANSWER_LIMIT: Duration = Duration::from_millis(500);

/// Where the app takes the page.
pub(super) enum Move {
    Load(String),
    Back,
    Forward,
}

impl BrowserView {
    /// Takes the page to `to`, for the user or, when not `by_user`, for the page itself: a
    /// page with unsaved changes then stays without a question, as in T3 Code.
    pub(super) fn depart(&mut self, to: Move, by_user: bool, cx: &mut Context<Self>) {
        // Nothing else moves the page while the user decides about it: the answer is for
        // the move that asked.
        if self.asks.asking_to_leave() {
            return self.stayed_here(cx);
        }
        let Some(page) = self.page.clone() else {
            return;
        };
        if self.asks.refuses(by_user) {
            return;
        }
        // The newest move is the only one.
        self._departure = Task::ready(());
        let webview = page.read(cx).raw().webview();
        let target = match &to {
            Move::Load(url) => Some(url.clone()),
            // SAFETY: on the main thread; the list's own items and their addresses.
            Move::Back | Move::Forward => unsafe {
                let list = webview.backForwardList();
                let item = match to {
                    Move::Back => list.backItem(),
                    _ => list.forwardItem(),
                };
                item.and_then(|item| item.URL().absoluteString())
                    .map(|url| url.to_string())
            },
        };
        let from = navigation::committed_url(&webview).filter(|from| is_web(from));
        let elsewhere = self.agent.is_none()
            && from
                .zip(target)
                .is_some_and(|(from, to)| !before_leave::same_host(&from, &to));
        if !elsewhere {
            if by_user {
                self.asks.leaving();
            }
            return self.go(to, cx);
        }
        if by_user {
            self.asks.checking();
        }
        let (reply, objects) = bounded(1);
        before_leave::ask(&webview, move |objects| {
            let _ = reply.try_send(objects);
        });
        self._departure = cx.spawn(async move |this, cx| {
            if may_leave(&this, objects, by_user, cx).await {
                let _ = this.update(cx, |this, cx| {
                    this.asks.agree();
                    this.go(to, cx);
                });
            }
        });
    }

    fn go(&mut self, to: Move, cx: &mut Context<Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        let result = match to {
            Move::Load(url) => return page.update(cx, |page, _| page.load_url(&url)),
            Move::Back => page.read(cx).raw().go_back(),
            Move::Forward => page.read(cx).raw().go_forward(),
        };
        if let Err(error) = result {
            log::debug!("browser pane history: {error}");
        }
    }

    /// A load for another site the page started is held for its answer.
    pub(super) fn page_departs(&mut self, cx: &mut Context<Self>) {
        let Some((answer, by_user)) = self.asks.take_page() else {
            return;
        };
        // The user may have moved since it was held. The dropped answer says no.
        if self.asks.refuses(by_user) {
            return;
        }
        let Some(page) = self.page.clone() else {
            return;
        };
        let (reply, objects) = bounded(1);
        before_leave::ask(&page.read(cx).raw().webview(), move |objects| {
            let _ = reply.try_send(objects);
        });
        // Replaced or dropped, the answer is no.
        self._departure = cx.spawn(async move |this, cx| {
            let leave = may_leave(&this, objects, by_user, cx).await;
            if leave {
                let _ = this.update(cx, |this, _| this.asks.agree());
            }
            answer.give(leave);
        });
    }
}

/// Whether the page may be left: it does not object, or it does and the user, asked when
/// the move is theirs, says so. A page that stays puts its address back.
async fn may_leave(
    this: &WeakEntity<BrowserView>,
    objects: Receiver<bool>,
    by_user: bool,
    cx: &mut AsyncApp,
) -> bool {
    let limit = cx.background_executor().timer(ANSWER_LIMIT);
    let objects =
        futures_lite::future::or(async { objects.recv().await.unwrap_or(false) }, async {
            limit.await;
            false
        })
        .await;
    if !objects {
        return true;
    }
    if by_user {
        let (reply, chosen) = bounded(1);
        let asked = this.update(cx, |this, cx| {
            let held = this.asks.hold_leave(Answer::new(move |leave| {
                let _ = reply.try_send(leave);
            }));
            if held {
                cx.emit(BrowserEvent::LeaveAsked);
            }
            held
        });
        if asked.unwrap_or(false) && chosen.recv().await.unwrap_or(false) {
            return true;
        }
    }
    let _ = this.update(cx, |this, cx| this.stayed_here(cx));
    false
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui_kit::TestAppContext;

    use super::super::PageMessage;
    use super::*;

    #[gpui_kit::test]
    fn a_page_is_left_when_it_does_not_object_or_the_user_says_so(cx: &mut TestAppContext) {
        cx.update(gpui_kit::component::init);
        let (view, cx) = cx.add_window_view(BrowserView::new);
        let cx: &mut TestAppContext = cx;
        let asked = Rc::new(RefCell::new(0));
        let count = asked.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, event: &BrowserEvent, _| {
                if matches!(event, BrowserEvent::LeaveAsked) {
                    *count.borrow_mut() += 1;
                }
            })
            .detach();
        });
        let run = |cx: &mut TestAppContext, says: Option<bool>, by_user: bool| {
            let (reply, objects) = bounded(1);
            if let Some(says) = says {
                reply.try_send(says).unwrap();
            }
            let left = Rc::new(RefCell::new(None));
            let (out, view) = (left.clone(), view.downgrade());
            cx.update(|cx| {
                cx.spawn(async move |cx| {
                    let leave = may_leave(&view, objects, by_user, cx).await;
                    *out.borrow_mut() = Some(leave);
                })
                .detach();
            });
            cx.run_until_parked();
            (left, reply)
        };

        assert_eq!(*run(cx, Some(false), true).0.borrow(), Some(true));
        assert_eq!(*run(cx, Some(true), false).0.borrow(), Some(false));
        assert_eq!(*asked.borrow(), 0, "the page's own move asks nothing");

        for leave in [true, false] {
            let (left, _reply) = run(cx, Some(true), true);
            assert_eq!(*left.borrow(), None, "waits for the user");
            view.update(cx, |view, cx| view.answer_leave(leave, cx));
            cx.run_until_parked();
            assert_eq!(*left.borrow(), Some(leave));
        }
        assert_eq!(*asked.borrow(), 2);

        // A page that never answers does not hold the move.
        let (left, _reply) = run(cx, None, true);
        assert_eq!(*left.borrow(), None);
        cx.executor().advance_clock(ANSWER_LIMIT);
        cx.run_until_parked();
        assert_eq!(*left.borrow(), Some(true));
    }

    #[gpui_kit::test]
    fn no_move_replaces_the_one_the_user_is_asked_about(cx: &mut TestAppContext) {
        cx.update(gpui_kit::component::init);
        let (view, cx) = cx.add_window_view(BrowserView::new);
        let given = Rc::new(RefCell::new(Vec::new()));
        let out = given.clone();
        view.update(cx, |view, cx| {
            let answer = Answer::new(move |leave| out.borrow_mut().push(leave));
            assert!(view.asks.hold_leave(answer));
            for by_user in [true, false] {
                view.loading = true;
                view.depart(Move::Load("https://b.invalid/".into()), by_user, cx);
                assert!(!view.loading, "the page stayed, and says so");
            }
            view.answer_leave(true, cx);
        });
        assert_eq!(*given.borrow(), [true], "\"Leave\" still leaves");
    }

    #[gpui_kit::test]
    fn a_stay_ends_the_users_move_but_the_pages_own_does_not(cx: &mut TestAppContext) {
        cx.update(gpui_kit::component::init);
        let (view, cx) = cx.add_window_view(BrowserView::new);
        view.update(cx, |view, cx| {
            view.asks.checking();
            view.stayed_here(cx);
            assert!(!view.asks.user_moving(), "the next jump is not held back");
            // A jump of the page's own that WebKit kept says nothing of the user's move.
            view.asks.checking();
            view.loading = true;
            view.on_message(PageMessage::Stayed, cx);
            assert!(view.asks.user_moving() && view.loading);
        });
    }
}
