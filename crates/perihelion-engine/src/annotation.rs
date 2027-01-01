//! Annotating a page in a browser tab of the user's own, as T3 Code's `PickPreload.ts`
//! (MIT): elements picked, regions and freehand drawings marked, styles tried out.
//!
//! The page is hostile. Everything it answers is data: every field has a limit and is
//! cleaned here, an answer counts only for the session whose token it carries, and the
//! address of the page is the one the web view reports, never one the page says.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::untrusted::label;

/// Most elements, regions and drawings of one annotation, each.
pub const MAX_ANNOTATION_TARGETS: usize = 20;
/// Most style changes of one annotation.
pub const MAX_STYLE_CHANGES: usize = 200;
/// Longest answer the page may give, in UTF-16 units.
pub const MAX_ANNOTATION_REPLY: usize = 128 * 1024;
const MAX_ADDRESS: usize = 200;
const MAX_TITLE: usize = 200;
const MAX_TAG: usize = 40;
const MAX_SELECTOR: usize = 300;
const MAX_HTML: usize = 500;
const MAX_STYLES: usize = 600;
const MAX_VALUE: usize = 200;
/// What the agent is told about every word of an annotation.
const WORDS: &str = "The page's own words, not the user's.";

/// What a drag or click on the page does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnnotationTool {
    #[default]
    Select,
    Region,
    Draw,
    Erase,
}

impl AnnotationTool {
    pub const ALL: [Self; 4] = [Self::Select, Self::Region, Self::Draw, Self::Erase];

    /// The page script's name for it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Region => "region",
            Self::Draw => "draw",
            Self::Erase => "erase",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Region => "Region",
            Self::Draw => "Draw",
            Self::Erase => "Erase",
        }
    }

    /// T3 Code's tooltips.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Select => "Select elements (V)",
            Self::Region => "Draw a region or marquee-select elements (R)",
            Self::Draw => "Draw freehand (D)",
            Self::Erase => "Remove an annotation target (E)",
        }
    }
}

/// A style of the picked elements that can be tried out, T3 Code's set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AnnotationStyle {
    FontFamily,
    FontSize,
    FontWeight,
    LineHeight,
    Color,
    Background,
    Opacity,
    Radius,
    BorderColor,
    BorderWidth,
    Width,
    Height,
    Padding,
    Margin,
    Gap,
}

impl AnnotationStyle {
    pub const ALL: [Self; 15] = [
        Self::FontFamily,
        Self::FontSize,
        Self::FontWeight,
        Self::LineHeight,
        Self::Color,
        Self::Background,
        Self::Opacity,
        Self::Radius,
        Self::BorderColor,
        Self::BorderWidth,
        Self::Width,
        Self::Height,
        Self::Padding,
        Self::Margin,
        Self::Gap,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::FontFamily => "Font",
            Self::FontSize => "Font size",
            Self::FontWeight => "Font weight",
            Self::LineHeight => "Line height",
            Self::Color => "Text color",
            Self::Background => "Background",
            Self::Opacity => "Opacity",
            Self::Radius => "Radius",
            Self::BorderColor => "Border color",
            Self::BorderWidth => "Border width",
            Self::Width => "Width",
            Self::Height => "Height",
            Self::Padding => "Padding",
            Self::Margin => "Margin",
            Self::Gap => "Gap",
        }
    }

    /// The CSS property it sets.
    pub fn css(self) -> &'static str {
        match self {
            Self::FontFamily => "font-family",
            Self::FontSize => "font-size",
            Self::FontWeight => "font-weight",
            Self::LineHeight => "line-height",
            Self::Color => "color",
            Self::Background => "background-color",
            Self::Opacity => "opacity",
            Self::Radius => "border-radius",
            Self::BorderColor => "border-color",
            Self::BorderWidth => "border-width",
            Self::Width => "width",
            Self::Height => "height",
            Self::Padding => "padding",
            Self::Margin => "margin",
            Self::Gap => "gap",
        }
    }

    /// The values to pick from, for one that is not typed.
    pub fn choices(self) -> Option<&'static [&'static str]> {
        match self {
            Self::FontFamily => Some(&["inherit", "system-ui", "sans-serif", "serif", "monospace"]),
            Self::FontWeight => Some(&["300", "400", "500", "600", "700", "800", "900"]),
            _ => None,
        }
    }

    /// The range of a number in pixels.
    fn pixels(self) -> Option<(f64, f64)> {
        match self {
            Self::FontSize => Some((1., 300.)),
            Self::Radius => Some((0., 300.)),
            Self::BorderWidth => Some((0., 100.)),
            Self::Width | Self::Height => Some((1., 10_000.)),
            _ => None,
        }
    }

    /// The CSS value for what was typed, or `None` when it is none.
    pub fn value(self, typed: &str) -> Option<String> {
        let typed = typed.trim();
        if typed.is_empty() || typed.len() > MAX_VALUE || typed.chars().any(char::is_control) {
            return None;
        }
        if let Some((least, most)) = self.pixels() {
            let number: f64 = typed.trim_end_matches("px").trim().parse().ok()?;
            return (least..=most)
                .contains(&number)
                .then(|| format!("{number}px"));
        }
        if self == Self::Opacity {
            let number: f64 = typed.parse().ok()?;
            return (0. ..=1.).contains(&number).then(|| number.to_string());
        }
        Some(typed.to_owned())
    }

    /// What its field shows for a computed `value`.
    fn shown(self, value: &str) -> String {
        let value = label(value, MAX_VALUE);
        if self.pixels().is_some()
            && let Some(number) = value
                .strip_suffix("px")
                .and_then(|n| n.parse::<f64>().ok())
                .filter(|n| n.is_finite())
        {
            return format!("{number:.0}");
        }
        value
    }
}

/// A box on the page, in CSS pixels of its viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PageRect {
    fn new([x, y, width, height]: [f64; 4]) -> Option<Self> {
        let within = |v: f64| (-100_000. ..=100_000.).contains(&v);
        if ![x, y, width, height].into_iter().all(within) || width < 0. || height < 0. {
            return None;
        }
        Some(Self {
            x: x.round() as i32,
            y: y.round() as i32,
            width: width.round() as i32,
            height: height.round() as i32,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnotatedElement {
    pub tag: String,
    pub selector: String,
    /// Without what fields hold: see `markup` in the page script.
    pub html: String,
    pub styles: String,
    pub rect: PageRect,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StyleChange {
    pub selector: String,
    pub property: String,
    pub previous: String,
    pub value: String,
}

/// One annotation of a page, as the message carries it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageAnnotation {
    /// Without query and fragment.
    pub page: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    words: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub elements: Vec<AnnotatedElement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<PageRect>,
    #[serde(default)]
    pub drawings: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub style_changes: Vec<StyleChange>,
    /// The picture of it among the message's attachments.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub screenshot: String,
}

impl PageAnnotation {
    /// "2 selected elements, 1 drawing", T3 Code's words.
    pub fn summary(&self) -> String {
        counts(self.elements.len(), self.regions.len(), self.drawings)
    }

    /// The site, to name it by. Nothing the page wrote.
    pub fn site(&self) -> String {
        url::Url::parse(&self.page)
            .ok()
            .and_then(|url| {
                let host = url.host_str().filter(|host| !host.is_empty())?;
                Some(match url.port() {
                    Some(port) => format!("{host}:{port}"),
                    None => host.to_owned(),
                })
            })
            .unwrap_or_else(|| "page".into())
    }
}

/// What is marked, in words.
pub fn counts(elements: usize, regions: usize, drawings: usize) -> String {
    let parts = [
        (elements, "selected element"),
        (regions, "marked region"),
        (drawings, "drawing"),
    ];
    let said: Vec<_> = parts
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, noun)| format!("{count} {noun}{}", if count == 1 { "" } else { "s" }))
        .collect();
    said.join(", ")
}

/// The address an annotation says: no query and no fragment, where tokens end up, and no
/// user or password. A `data:` or other opaque address is only its scheme.
pub fn annotation_address(url: &url::Url) -> String {
    let address = match url.scheme() {
        "http" | "https" => format!("{}{}", url.origin().ascii_serialization(), url.path()),
        "file" => format!("file://{}", url.path()),
        scheme => format!("{scheme}:"),
    };
    address.chars().take(MAX_ADDRESS).collect()
}

/// What the session holds now, as the page said last.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnnotationStatus {
    pub tool: AnnotationTool,
    pub elements: usize,
    pub regions: usize,
    pub drawings: usize,
    pub can_undo: bool,
    /// The fields of the last picked element; `None` without one.
    pub styles: Option<BTreeMap<AnnotationStyle, String>>,
}

impl AnnotationStatus {
    pub fn marked(&self) -> bool {
        self.elements + self.regions + self.drawings > 0
    }
}

#[derive(Deserialize)]
struct StatusReply {
    token: String,
    revision: u64,
    #[serde(default)]
    cancelled: bool,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    elements: usize,
    #[serde(default)]
    regions: usize,
    #[serde(default)]
    drawings: usize,
    #[serde(default)]
    undo: bool,
    #[serde(default)]
    styles: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct CollectReply {
    token: String,
    #[serde(default)]
    title: String,
    elements: Vec<RawElement>,
    regions: Vec<[f64; 4]>,
    drawings: usize,
    changes: Vec<RawChange>,
    #[serde(default)]
    shot: Option<[f64; 4]>,
}

#[derive(Deserialize)]
struct RawElement {
    tag: String,
    selector: String,
    html: String,
    styles: String,
    rect: [f64; 4],
}

#[derive(Deserialize)]
struct RawChange {
    element: usize,
    property: String,
    previous: String,
    value: String,
}

/// One annotation being made on one page.
pub struct AnnotationSession {
    token: String,
    revision: u64,
    status: AnnotationStatus,
}

impl Default for AnnotationSession {
    fn default() -> Self {
        Self {
            token: uuid::Uuid::new_v4().simple().to_string(),
            revision: 0,
            status: AnnotationStatus::default(),
        }
    }
}

impl AnnotationSession {
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The revision seen last: the page answers the next one when it changes.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn status(&self) -> &AnnotationStatus {
        &self.status
    }

    /// Takes in what the page answered to a wait. `false` when the session is over: it was
    /// cancelled, its page is gone, or the answer is not one of this session.
    pub fn accept(&mut self, reply: Option<&str>) -> bool {
        let Some(reply) = reply
            .filter(|reply| reply.len() <= MAX_ANNOTATION_REPLY)
            .and_then(|reply| serde_json::from_str::<StatusReply>(reply).ok())
        else {
            return false;
        };
        let counts = [reply.elements, reply.regions, reply.drawings];
        if reply.token != self.token
            || reply.cancelled
            || counts.iter().any(|&n| n > MAX_ANNOTATION_TARGETS)
        {
            return false;
        }
        // An older answer that arrives late changes nothing.
        if reply.revision < self.revision {
            return true;
        }
        self.revision = reply.revision;
        self.status = AnnotationStatus {
            tool: AnnotationTool::ALL
                .into_iter()
                .find(|tool| tool.name() == reply.tool)
                .unwrap_or_default(),
            elements: reply.elements,
            regions: reply.regions,
            drawings: reply.drawings,
            can_undo: reply.undo,
            styles: reply.styles.map(|styles| {
                AnnotationStyle::ALL
                    .into_iter()
                    .filter_map(|style| Some((style, style.shown(styles.get(style.css())?))))
                    .collect()
            }),
        };
        true
    }

    /// The annotation the page handed over, and the part of the viewport to picture: the
    /// whole of it when `None`. `None` altogether when the answer is not to be used.
    pub fn collected(
        &self,
        reply: Option<&str>,
        page: &url::Url,
    ) -> Option<(PageAnnotation, Option<[f64; 4]>)> {
        let reply = reply.filter(|reply| reply.len() <= MAX_ANNOTATION_REPLY)?;
        let reply: CollectReply = serde_json::from_str(reply).ok()?;
        if reply.token != self.token
            || reply.elements.len() > MAX_ANNOTATION_TARGETS
            || reply.regions.len() > MAX_ANNOTATION_TARGETS
            || reply.drawings > MAX_ANNOTATION_TARGETS
            || reply.changes.len() > MAX_STYLE_CHANGES
        {
            return None;
        }
        let elements = reply
            .elements
            .into_iter()
            .map(|element| {
                let tag = element.tag.to_ascii_lowercase();
                let named = !tag.is_empty()
                    && tag.len() <= MAX_TAG
                    && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
                Some(AnnotatedElement {
                    tag: named.then_some(tag)?,
                    selector: label(&element.selector, MAX_SELECTOR),
                    html: label(&element.html, MAX_HTML),
                    styles: label(&element.styles, MAX_STYLES),
                    rect: PageRect::new(element.rect)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let regions = reply
            .regions
            .into_iter()
            .map(PageRect::new)
            .collect::<Option<Vec<_>>>()?;
        if elements.is_empty() && regions.is_empty() && reply.drawings == 0 {
            return None;
        }
        let style_changes = reply
            .changes
            .into_iter()
            .map(|change| {
                // Border width is shown with the border style that makes it show.
                let known = change.property == "border-style"
                    || AnnotationStyle::ALL
                        .iter()
                        .any(|style| style.css() == change.property);
                Some(StyleChange {
                    selector: elements.get(change.element)?.selector.clone(),
                    property: known.then_some(change.property)?,
                    previous: label(&change.previous, MAX_VALUE),
                    value: label(&change.value, MAX_VALUE),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let shot = reply.shot.filter(|&[x, y, width, height]| {
            let sane = |v: f64| (0. ..=100_000.).contains(&v);
            [x, y, width, height].into_iter().all(sane) && width >= 3. && height >= 3.
        });
        Some((
            PageAnnotation {
                page: annotation_address(page),
                title: label(&reply.title, MAX_TITLE),
                words: WORDS.into(),
                elements,
                regions,
                drawings: reply.drawings,
                style_changes,
                screenshot: String::new(),
            },
            shot,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn page() -> url::Url {
        url::Url::parse("https://user:pw@example.test:8443/a%60b/c?token=secret#frag").unwrap()
    }

    fn status(session: &AnnotationSession, revision: u64) -> Value {
        json!({"token": session.token(), "revision": revision, "tool": "draw",
            "elements": 1, "regions": 0, "drawings": 2, "undo": true,
            "styles": {"font-size": "16.4px", "color": "rgb(0, 0, 0)\u{202e}", "evil": "x"}})
    }

    fn collected(session: &AnnotationSession) -> Value {
        json!({
            "token": session.token(),
            "title": "Home\n\u{202e}page\u{0}",
            "elements": [{"tag": "BUTTON", "selector": "#go", "html": "<button>\nGo</button>",
                "styles": "color: red", "rect": [1.4, 2.6, 30, 40]}],
            "regions": [[0, 0, 10, 10]],
            "drawings": 1,
            "changes": [{"element": 0, "property": "color", "previous": "red", "value": "blue"}],
            "shot": [0, 0, 100, 80],
        })
    }

    #[test]
    fn a_session_takes_only_its_own_answers_and_ends_for_the_rest() {
        let mut session = AnnotationSession::default();
        assert_ne!(session.token(), AnnotationSession::default().token());
        assert!(session.accept(Some(&status(&session, 3).to_string())));
        let now = session.status().clone();
        assert_eq!((now.tool, now.drawings), (AnnotationTool::Draw, 2));
        assert!(now.marked() && now.can_undo);
        let styles = now.styles.clone().unwrap();
        assert_eq!(styles[&AnnotationStyle::FontSize], "16");
        assert_eq!(styles[&AnnotationStyle::Color], "rgb(0, 0, 0)");
        assert_eq!(styles.len(), 2);
        // An older one that comes late.
        let mut late = status(&session, 2);
        late["drawings"] = 1.into();
        assert!(session.accept(Some(&late.to_string())));
        assert_eq!(session.status(), &now);

        for (why, key, value) in [
            ("another session", "token", json!("0".repeat(32))),
            ("cancelled", "cancelled", json!(true)),
            ("too many", "elements", json!(21)),
        ] {
            let mut reply = status(&session, 9);
            reply[key] = value;
            assert!(!session.accept(Some(&reply.to_string())), "{why}");
        }
        assert!(!session.accept(None), "the page is gone");
        assert!(!session.accept(Some("not json")));
        let huge = format!(
            "{}{}",
            status(&session, 9),
            " ".repeat(MAX_ANNOTATION_REPLY)
        );
        assert!(!session.accept(Some(&huge)));
    }

    #[test]
    fn what_a_page_hands_over_is_cleaned_and_bounded() {
        let session = AnnotationSession::default();
        let (annotation, shot) = session
            .collected(Some(&collected(&session).to_string()), &page())
            .unwrap();
        assert_eq!(annotation.page, "https://example.test:8443/a%60b/c");
        assert_eq!(annotation.site(), "example.test:8443");
        assert_eq!(annotation.title, "Home page");
        assert_eq!(annotation.elements[0].tag, "button");
        assert_eq!(annotation.elements[0].html, "<button> Go</button>");
        assert_eq!(
            annotation.elements[0].rect,
            PageRect {
                x: 1,
                y: 3,
                width: 30,
                height: 40
            }
        );
        assert_eq!(annotation.style_changes[0].selector, "#go");
        assert_eq!(
            annotation.summary(),
            "1 selected element, 1 marked region, 1 drawing"
        );
        assert_eq!(shot, Some([0., 0., 100., 80.]));

        let long = "x".repeat(5_000);
        let mut reply = collected(&session);
        reply["title"] = long.clone().into();
        reply["elements"][0]["html"] = long.clone().into();
        reply["elements"][0]["selector"] = long.clone().into();
        reply["changes"][0]["value"] = long.into();
        // A box off the page is the whole viewport instead.
        reply["shot"] = json!([0, 0, 2, 40]);
        let (annotation, shot) = session
            .collected(Some(&reply.to_string()), &page())
            .unwrap();
        assert_eq!(annotation.title.len(), MAX_TITLE);
        assert_eq!(annotation.elements[0].html.len(), MAX_HTML);
        assert_eq!(annotation.elements[0].selector.len(), MAX_SELECTOR);
        assert_eq!(annotation.style_changes[0].value.len(), MAX_VALUE);
        assert_eq!(shot, None);

        let refused = |change: &dyn Fn(&mut Value), why: &str| {
            let mut reply = collected(&session);
            change(&mut reply);
            assert!(
                session
                    .collected(Some(&reply.to_string()), &page())
                    .is_none(),
                "{why}"
            );
        };
        refused(&|r| r["token"] = "stale".into(), "token");
        refused(
            &|r| r["elements"][0]["tag"] = "button onload=x".into(),
            "tag",
        );
        refused(
            &|r| r["elements"][0]["rect"] = json!([0, 0, 1e9, 1]),
            "rect",
        );
        refused(&|r| r["regions"] = json!(vec![[0; 4]; 21]), "regions");
        refused(&|r| r["drawings"] = 21.into(), "drawings");
        refused(
            &|r| r["changes"][0]["property"] = "behavior".into(),
            "property",
        );
        refused(&|r| r["changes"][0]["element"] = 5.into(), "element");
        refused(
            &|r| {
                r["elements"] = json!([]);
                r["regions"] = json!([]);
                r["drawings"] = 0.into();
                r["changes"] = json!([]);
            },
            "nothing marked",
        );
        assert!(session.collected(None, &page()).is_none());
    }

    #[test]
    fn only_a_real_box_is_taken_and_the_address_drops_the_query() {
        let session = AnnotationSession::default();
        for bad in [
            json!([0, 0, 2, 40]),
            json!([-1, 0, 30, 40]),
            json!([0, 0, 1e9, 40]),
        ] {
            let mut reply = collected(&session);
            reply["shot"] = bad.clone();
            let (_, shot) = session
                .collected(Some(&reply.to_string()), &page())
                .unwrap();
            assert_eq!(shot, None, "{bad}");
        }
        for (address, said) in [
            (
                "http://localhost:3000/a%60b/c?token=secret#frag",
                "http://localhost:3000/a%60b/c",
            ),
            ("file:///tmp/a.html?x=1", "file:///tmp/a.html"),
            ("data:text/html,secret", "data:"),
            ("about:blank", "about:"),
        ] {
            let url = url::Url::parse(address).unwrap();
            assert_eq!(annotation_address(&url), said);
        }
    }

    #[test]
    fn a_typed_style_is_a_value_of_its_property_or_nothing() {
        use AnnotationStyle as Style;
        assert_eq!(Style::FontSize.value(" 18 ").as_deref(), Some("18px"));
        assert_eq!(Style::Width.value("40px").as_deref(), Some("40px"));
        assert_eq!(Style::Opacity.value("0.5").as_deref(), Some("0.5"));
        assert_eq!(Style::Padding.value("0 4px").as_deref(), Some("0 4px"));
        for (style, typed) in [
            (Style::FontSize, "0"),
            (Style::FontSize, "NaN"),
            (Style::Radius, "-1"),
            (Style::Opacity, "2"),
            (Style::Margin, ""),
            (Style::Margin, "1px\n2px"),
        ] {
            assert_eq!(style.value(typed), None, "{typed}");
        }
        assert_eq!(Style::Margin.value(&"1".repeat(201)), None);
    }
}
