//! The labels and assignees of an issue, and picking them, on a host and on a
//! tracker alike.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState},
    popover::Popover,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_git::{IssueChoices, Person};

use super::{Load, PrView};
use crate::motion::Button;

/// The hosts list this many at most.
const LISTED: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Labels,
    Assignees,
}

impl Field {
    fn title(self) -> &'static str {
        match self {
            Self::Labels => "Change labels",
            Self::Assignees => "Change assignees",
        }
    }

    fn row(self) -> &'static str {
        match self {
            Self::Labels => "Labels",
            Self::Assignees => "Assignees",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Labels => "issue-labels",
            Self::Assignees => "issue-assignees",
        }
    }
}

/// The open picker.
pub(super) struct IssuePicker {
    field: Field,
    /// The issue it was opened on.
    of: SharedString,
    load: Load<Vec<Person>>,
    query: Entity<InputState>,
    _subscription: Subscription,
    _task: Task<()>,
}

type Choices = Arc<dyn Fn() -> Result<IssueChoices, String> + Send + Sync>;
type Apply = Rc<dyn Fn(&mut PrView, Vec<String>, &mut Context<PrView>)>;

/// One issue's labels or assignees, and how to change them.
#[derive(Clone)]
pub(super) struct IssueField {
    pub field: Field,
    /// Tells this issue from any other.
    pub of: SharedString,
    pub held: Vec<Person>,
    /// False without the access the change needs.
    pub allowed: bool,
    /// The issue takes one assignee only.
    pub single: bool,
    pub busy: bool,
    /// Reads what there is to pick. Blocking.
    pub choices: Choices,
    /// Sends the ids of the whole new set.
    pub apply: Apply,
}

/// A label, or a person whose id is their login.
pub(super) fn named(name: &str) -> Person {
    Person {
        id: name.to_owned(),
        name: name.to_owned(),
    }
}

/// The ids of `held` with `id` added or taken out.
fn toggled(held: &[Person], id: &str, single: bool) -> Vec<String> {
    let mut next: Vec<String> = (held.iter().map(|each| &each.id))
        .filter(|each| *each != id)
        .cloned()
        .collect();
    if next.len() == held.len() {
        if single {
            next.clear();
        }
        next.push(id.to_owned());
    }
    next
}

/// `person`'s name, with the end of their id when another of `all` has it too.
pub(super) fn told_apart(all: &[Person], person: &Person) -> String {
    if all.iter().filter(|each| each.name == person.name).count() < 2 {
        return person.name.clone();
    }
    let skip = person.id.chars().count().saturating_sub(6);
    let end: String = person.id.chars().skip(skip).collect();
    format!("{} ({end})", person.name)
}

impl PrView {
    fn open_issue_picker(&mut self, of: &IssueField, window: &mut Window, cx: &mut Context<Self>) {
        let field = of.field;
        let placeholder = match field {
            Field::Labels => "Search labels",
            Field::Assignees => "Search people",
        };
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe(&query, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let (issue, read) = (of.of.clone(), of.choices.clone());
        let opened = issue.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { read() }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(picker) = &mut this.issue_picker
                    && picker.field == field
                    && picker.of == opened
                {
                    picker.load = match result {
                        Ok(found) => Load::Ready(match field {
                            Field::Labels => {
                                found.labels.iter().map(|label| named(label)).collect()
                            }
                            Field::Assignees => found.people,
                        }),
                        Err(error) => Load::Failed(error.into()),
                    };
                    cx.notify();
                }
            });
        });
        self.issue_picker = Some(IssuePicker {
            field,
            of: issue,
            load: Load::Loading,
            query,
            _subscription: subscription,
            _task: task,
        });
        cx.notify();
    }

    /// The row that names what the issue has, with the button that changes it.
    pub(super) fn render_issue_field(&self, of: IssueField, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let field = of.field;
        let open = self
            .issue_picker
            .as_ref()
            .is_some_and(|picker| picker.field == field && picker.of == of.of);
        let held: Vec<&str> = of.held.iter().map(|each| each.name.as_str()).collect();
        let names = match held.join(", ") {
            none if none.is_empty() => "None".to_owned(),
            names => names,
        };
        let trigger = Button::new(match field {
            Field::Labels => "issue-change-labels",
            Field::Assignees => "issue-change-assignees",
        })
        .ghost()
        .xsmall()
        .icon(IconName::Plus)
        .accessibility_label(field.title())
        .disabled(!of.allowed)
        .tooltip(if of.allowed {
            field.title()
        } else {
            match field {
                Field::Labels => "Changing labels needs triage access on this tracker.",
                Field::Assignees => "Changing assignees needs triage access on this tracker.",
            }
        });
        let owner = cx.entity();
        let content = of.clone();
        h_flex()
            .id(field.id())
            .gap_2()
            .items_start()
            .text_xs()
            .child(
                div()
                    .flex_none()
                    .w(px(72.))
                    .text_color(muted)
                    .child(field.row()),
            )
            .child(div().flex_1().min_w_0().child(names))
            .child(
                Popover::new(field.id())
                    .anchor(gpui_kit::Anchor::TopRight)
                    .open(open)
                    .on_open_change(cx.listener(move |this, open: &bool, window, cx| {
                        if *open && of.allowed {
                            this.open_issue_picker(&of, window, cx);
                        } else {
                            this.issue_picker = None;
                            cx.notify();
                        }
                    }))
                    .trigger(trigger)
                    .content(move |_, _, cx| {
                        owner.update(cx, |this, cx| this.issue_picker_list(&content, cx))
                    }),
            )
            .into_any_element()
    }

    fn issue_picker_list(&mut self, of: &IssueField, cx: &mut Context<Self>) -> AnyElement {
        let Some(picker) = &self.issue_picker else {
            return div().into_any_element();
        };
        if picker.field != of.field || picker.of != of.of {
            return div().into_any_element();
        }
        let muted = cx.theme().muted_foreground;
        let note = |text: &str| {
            div()
                .p_2()
                .text_xs()
                .text_color(muted)
                .child(text.to_string())
        };
        let panel = v_flex()
            .w(px(288.))
            .gap_1()
            .child(div().text_sm().font_medium().child(of.field.title()))
            .child(Input::new(&picker.query).small());
        let choices = match &picker.load {
            Load::Ready(choices) => choices,
            Load::Failed(error) => {
                let unread = match of.field {
                    Field::Labels => "The labels could not be read.",
                    Field::Assignees => "The people could not be read.",
                };
                return panel
                    .child(note(unread))
                    .child(note(error))
                    .into_any_element();
            }
            _ => {
                return panel
                    .child(h_flex().p_2().child(Spinner::new().xsmall()))
                    .into_any_element();
            }
        };
        let query = picker.query.read(cx).value().trim().to_lowercase();
        let matching: Vec<&Person> = choices
            .iter()
            .filter(|each| each.name.to_lowercase().contains(&query))
            .collect();
        let empty = match (of.field, choices.is_empty()) {
            (Field::Labels, true) => "This tracker has no labels.",
            (Field::Labels, false) => "No label matches that.",
            (Field::Assignees, true) => "Nobody can be assigned here.",
            (Field::Assignees, false) => "Nobody matches that.",
        };
        let more = choices.len() >= LISTED;
        let rows: Vec<AnyElement> = matching
            .iter()
            .enumerate()
            .map(|(ix, choice)| {
                let on = of.held.iter().any(|each| each.id == choice.id);
                let next = toggled(&of.held, &choice.id, of.single);
                let apply = of.apply.clone();
                let label: SharedString = told_apart(choices, choice).into();
                Button::new(("issue-pick", ix))
                    .ghost()
                    .xsmall()
                    .w_full()
                    .justify_start()
                    .accessibility_label(label.clone())
                    .disabled(of.busy)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .when(on, |this| this.child(Icon::new(IconName::Check).size_3())),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.issue_picker = None;
                        apply(this, next.clone(), cx);
                    }))
                    .into_any_element()
            })
            .collect();
        panel
            .child(
                v_flex()
                    .id("issue-picker-list")
                    .max_h(px(288.))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .when(matching.is_empty(), |this| this.child(note(empty)))
            .when(more, |this| {
                this.child(note(match of.field {
                    Field::Labels => "More labels exist than are listed here.",
                    Field::Assignees => "More people exist than are listed here.",
                }))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Person, named, toggled, told_apart};

    #[test]
    fn a_pick_adds_takes_out_or_replaces() {
        let held = [named("a"), named("b")];
        assert_eq!(toggled(&held, "c", false), ["a", "b", "c"]);
        assert_eq!(toggled(&held, "a", false), ["b"]);
        assert_eq!(toggled(&held[..1], "c", true), ["c"]);
        assert!(toggled(&held[..1], "a", true).is_empty());
    }

    #[test]
    fn people_of_one_name_are_told_apart_and_picked_by_id() {
        let sam = |id: &str| Person {
            id: id.into(),
            name: "Sam".into(),
        };
        let all = [sam("account-000001"), sam("account-000002"), named("Kim")];
        assert_eq!(told_apart(&all, &all[0]), "Sam (000001)");
        assert_eq!(told_apart(&all, &all[1]), "Sam (000002)");
        assert_eq!(told_apart(&all, &all[2]), "Kim");
        // The first Sam holds the issue: picking the second replaces, not clears.
        let next = toggled(&all[..1], &all[1].id, true);
        assert_eq!(next, ["account-000002"]);
    }
}
