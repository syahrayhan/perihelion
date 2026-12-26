//! What became of a sent message, over it: that it steered, or that it never
//! reached the agent. After T3 Code's delivery marker.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use perihelion_engine::{Steer, Unsent, delivery_of};

use super::*;

/// The marker's words and, for one that steered, its tooltip.
fn marked(
    steer: Option<Steer>,
    unsent: Option<Unsent>,
) -> Option<(Option<&'static str>, &'static str)> {
    let problem = match unsent {
        Some(Unsent::NotSent) => Some("Not sent"),
        // Only a steer is said to be cancelled, as in T3 Code.
        Some(Unsent::Cancelled) if steer.is_some() => Some("Cancelled"),
        _ => None,
    };
    let tooltip = match (unsent, steer) {
        (Some(Unsent::Cancelled), Some(_)) => "Stopped before this was sent",
        (Some(Unsent::NotSent), _) => "Not sent",
        (_, Some(Steer::Queued)) => "Originally queued, then promoted to steer the active turn",
        (_, Some(Steer::Composer)) => "Steered the active turn",
        _ => return None,
    };
    Some((problem, tooltip))
}

pub(super) fn delivery_marker(item: &Item, cx: &App) -> Option<AnyElement> {
    let (steer, unsent) = delivery_of(item);
    let (problem, tooltip) = marked(steer, unsent)?;
    let danger = cx.theme().danger;
    Some(
        h_flex()
            .id(SharedString::from(format!("delivery-{}", item.id)))
            .test_support()
            .mr_1()
            .gap_1()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .when(steer.is_some(), |this| {
                this.child(Icon::new(IconName::Redo).xsmall())
                    .child("Steer")
            })
            .when(steer.is_some() && problem.is_some(), |this| this.child("·"))
            .children(problem.map(|problem| div().text_color(danger).child(problem)))
            .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_says_only_what_is_known() {
        assert_eq!(marked(None, None), None);
        // A plain message the user stopped before it went says nothing.
        assert_eq!(marked(None, Some(Unsent::Cancelled)), None);
        assert_eq!(
            marked(None, Some(Unsent::NotSent)).unwrap().0,
            Some("Not sent")
        );
        assert_eq!(
            marked(Some(Steer::Composer), None),
            Some((None, "Steered the active turn"))
        );
        assert_eq!(
            marked(Some(Steer::Queued), Some(Unsent::Cancelled))
                .unwrap()
                .0,
            Some("Cancelled")
        );
    }
}
