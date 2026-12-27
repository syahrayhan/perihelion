//! The card over a pull request or issue link of a reply, shown once the
//! pointer rests on it. Any other link shows its address.

use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyView, App, AppContext as _, BorrowAppContext as _, Context, Entity, Global, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, WeakEntity, Window, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_core::ThreadId;
use perihelion_engine::{CardState, Engine, LinkCard};

use crate::pr_view::avatar;
use crate::review_view::relative_age;
use crate::theme;

/// How long an answer, or a failure, is shown again without asking.
const KEPT: Duration = Duration::from_secs(60);
/// The most links remembered.
const CARDS: usize = 32;

type Key = (ThreadId, SharedString);

enum Answer {
    /// The views that wait for it.
    Asking(Vec<WeakEntity<Hover>>),
    Had(Instant, Option<LinkCard>),
}

/// Oldest first.
#[derive(Default)]
struct Cards(Vec<(Key, Answer)>);

impl Global for Cards {}

pub(crate) struct Hover {
    url: SharedString,
    card: Option<LinkCard>,
}

/// Puts the card on the links of `view`, a reply of `chat`.
pub(super) fn with_cards(view: TextView, engine: &Engine, chat: &ThreadId) -> TextView {
    let (engine, chat) = (engine.clone(), chat.clone());
    view.link_tooltip(move |url, _, cx| AnyView::from(hover(&engine, &chat, url, cx)))
}

fn hover(engine: &Engine, chat: &ThreadId, url: &SharedString, cx: &mut App) -> Entity<Hover> {
    let view = cx.new(|_| Hover {
        url: url.clone(),
        card: None,
    });
    if !perihelion_engine::previews_link(url) {
        return view;
    }
    if !cx.has_global::<Cards>() {
        cx.set_global(Cards::default());
    }
    let key: Key = (chat.clone(), url.clone());
    let ask = cx.update_global::<Cards, _>(|cards, cx| {
        let at = cards.0.iter().position(|(known, _)| *known == key);
        match at.map(|at| &mut cards.0[at].1) {
            Some(Answer::Asking(waiting)) => {
                waiting.push(view.downgrade());
                return false;
            }
            Some(Answer::Had(when, card)) if when.elapsed() < KEPT => {
                let card = card.clone();
                view.update(cx, |view, _| view.card = card);
                return false;
            }
            _ => {}
        }
        if let Some(at) = at {
            cards.0.remove(at);
        }
        if cards.0.len() >= CARDS {
            cards.0.remove(0);
        }
        cards
            .0
            .push((key.clone(), Answer::Asking(vec![view.downgrade()])));
        true
    });
    if ask {
        let (engine, url) = (engine.clone(), url.clone());
        let chat = chat.clone();
        let asked = cx
            .background_executor()
            .spawn(async move { engine.link_card(&chat, &url).ok() });
        cx.spawn(async move |cx| {
            let card = asked.await;
            cx.update(|cx| answered(&key, card, cx));
        })
        .detach();
    }
    view
}

fn answered(key: &Key, card: Option<LinkCard>, cx: &mut App) {
    let waiting = cx.update_global::<Cards, _>(|cards, _| {
        let (_, answer) = cards.0.iter_mut().find(|(known, _)| known == key)?;
        match std::mem::replace(answer, Answer::Had(Instant::now(), card.clone())) {
            Answer::Asking(waiting) => Some(waiting),
            Answer::Had(..) => None,
        }
    });
    for view in waiting.into_iter().flatten() {
        let card = card.clone();
        let _ = view.update(cx, |view, cx| {
            view.card = card;
            cx.notify();
        });
    }
}

impl Render for Hover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let frame = v_flex()
            .m_2()
            .p_3()
            .gap_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .shadow_md();
        let Some(card) = &self.card else {
            return frame.text_xs().child(
                div()
                    .max_w(px(320.))
                    .overflow_hidden()
                    .child(self.url.clone()),
            );
        };
        let palette = theme::palette(cx);
        let (icon, color) = match (card.state, card.issue) {
            (CardState::Open, false) => (IconName::GitPullRequest, palette.added),
            (CardState::Draft, _) => (IconName::GitPullRequestDraft, muted),
            (CardState::Merged, _) => (IconName::GitMerge, cx.theme().magenta),
            (CardState::Closed, false) => (IconName::GitPullRequestClosed, palette.removed),
            (CardState::Open, true) => (IconName::CircleDot, palette.added),
            (CardState::Closed, true) => (IconName::CircleCheck, cx.theme().magenta),
        };
        let opened = card.opened_ms.map(|then| {
            let now = perihelion_core::now_ms().max(0) as u64;
            format!("· opened {}", relative_age(now, then))
        });
        frame
            .w(px(320.))
            .child(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .text_color(muted)
                    .child(div().min_w_0().truncate().child(card.scope.clone()))
                    .child(card.reference.clone())
                    .child("·")
                    .child(Icon::new(icon).with_size(px(12.)).text_color(color))
                    .child(card.state_label.clone()),
            )
            .child(div().text_sm().font_medium().child(card.title.clone()))
            .child(
                h_flex()
                    .mt_1()
                    .gap_1p5()
                    .text_xs()
                    .text_color(muted)
                    .child(avatar(&card.author, px(16.), None, cx))
                    .child(div().min_w_0().truncate().child(card.author.clone()))
                    .when_some(opened, |this, opened| this.child(opened)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn a_link_is_asked_about_once_and_the_answer_reaches_every_view(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let chat = ThreadId::generate();
        let url = SharedString::from("https://github.com/o/r/pull/1");
        let card = LinkCard {
            scope: "o/r".into(),
            reference: "#1".into(),
            issue: false,
            state: CardState::Open,
            state_label: "Open".into(),
            title: "Title".into(),
            author: "ada".into(),
            opened_ms: Some(0),
        };
        cx.update(|cx| {
            // Already being asked: a second look only waits.
            let first = cx.new(|_| Hover {
                url: url.clone(),
                card: None,
            });
            let key = (chat.clone(), url.clone());
            cx.set_global(Cards(vec![(
                key.clone(),
                Answer::Asking(vec![first.downgrade()]),
            )]));
            let second = hover(&engine, &chat, &url, cx);
            answered(&key, Some(card.clone()), cx);
            assert_eq!(first.read(cx).card.as_ref(), Some(&card));
            assert_eq!(second.read(cx).card.as_ref(), Some(&card));
            let third = hover(&engine, &chat, &url, cx);
            assert_eq!(third.read(cx).card.as_ref(), Some(&card), "kept");
            let other = hover(&engine, &chat, &"https://example.com".into(), cx);
            assert!(other.read(cx).card.is_none());
            assert_eq!(cx.global::<Cards>().0.len(), 1);
        });
    }
}
