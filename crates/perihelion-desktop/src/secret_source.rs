//! The source picker beside a field that takes a secret: a value typed in, or a
//! reference read from one of the 1Password accounts in Settings. Nothing shows
//! until there is an account.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::InputState;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, App, Entity, Global, IntoElement, ParentElement as _, Styled as _, div,
};
use perihelion_engine::{AppSettings, SecretProvider, split_secret_reference};

/// The accounts the pickers offer.
#[derive(Default)]
struct SecretSources(Vec<SecretProvider>);

impl Global for SecretSources {}

/// Has the pickers offer the accounts of `settings`. Call before drawing one.
pub(crate) fn offer(settings: &AppSettings, cx: &mut App) {
    let accounts: Vec<SecretProvider> = settings.secret_providers().cloned().collect();
    if cx.try_global::<SecretSources>().map(|sources| &sources.0) != Some(&accounts) {
        cx.set_global(SecretSources(accounts));
    }
}

/// What the field holds once `account` is picked; `None` picks a typed value.
/// A reference keeps what it names, and a value typed in is not one.
fn picked(value: &str, account: Option<&str>) -> String {
    let path = split_secret_reference(value).map(|(_, path)| path);
    match (account, path) {
        (Some(name), path) => format!("op://{name}@{}", path.unwrap_or_default()),
        (None, Some(_)) => String::new(),
        (None, None) => value.to_owned(),
    }
}

/// `control`, the drawn form of `input`, with the picker before it. A `masked`
/// field hides a typed value again when "Value" is picked.
pub(crate) fn with(
    input: &Entity<InputState>,
    control: impl IntoElement,
    masked: bool,
    cx: &App,
) -> AnyElement {
    let accounts = match cx.try_global::<SecretSources>() {
        Some(sources) if !sources.0.is_empty() => sources.0.clone(),
        _ => return control.into_any_element(),
    };
    let value = input.read(cx).value();
    let chosen = split_secret_reference(&value)
        .map(|(name, _)| name.unwrap_or(&accounts[0].name).to_owned());
    let label = chosen.clone().unwrap_or_else(|| "Value".to_owned());
    let input = input.clone();
    let picker = Button::new(("secret-source", input.entity_id()))
        .ghost()
        .small()
        .icon(IconName::KeyRound)
        .label(label.clone())
        .dropdown_caret(true)
        .accessibility_label(format!("Secret source: {label}"))
        .dropdown_menu(move |mut menu, _, _| {
            let names = accounts.iter().map(|account| Some(account.name.clone()));
            for name in std::iter::once(None).chain(names) {
                let input = input.clone();
                let item = name.clone().unwrap_or_else(|| "Value".to_owned());
                menu = menu.item(PopupMenuItem::new(item).checked(name == chosen).on_click(
                    move |_, window, cx| {
                        input.update(cx, |input, cx| {
                            let next = picked(&input.value(), name.as_deref());
                            input.set_masked(masked && name.is_none(), window, cx);
                            input.set_value(next, window, cx);
                            input.focus(window, cx);
                        });
                    },
                ));
            }
            menu
        });
    h_flex()
        .w_full()
        .gap_1()
        .items_end()
        .child(picker)
        .child(div().flex_1().min_w_0().child(control))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picking_a_source_keeps_the_path_of_a_reference_and_drops_a_typed_value() {
        for (value, account, expected) in [
            ("", Some("Work"), "op://Work@"),
            ("sk-typed", Some("Work"), "op://Work@"),
            ("op://v/item/f", Some("Home"), "op://Home@v/item/f"),
            ("op://Work@v/item/f", Some("Home"), "op://Home@v/item/f"),
            ("op://Work@v/item/f", None, ""),
            ("sk-typed", None, "sk-typed"),
        ] {
            assert_eq!(picked(value, account), expected, "{value} {account:?}");
        }
    }
}
