//! PowerPoint and OpenDocument presentations as one block per slide: its title,
//! text, pictures and notes. The slides are not drawn: a Quick Look view runs
//! its own web engine on the file, which the preview can neither limit nor keep
//! off the network, and its thumbnail shows one slide.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, RenderImage,
    Styled as _, base::TestSupportExt as _, div, img, prelude::FluentBuilder as _, px,
};

use super::Palette;
use super::package::{Node, Package, Source, walk};

/// T3 Code's limit.
const SLIDES: usize = 500;
/// Lines of one slide and of the whole deck, and the characters of a line.
const SLIDE_LINES: usize = 100;
const DECK_LINES: usize = 5_000;
const LINE_CHARS: usize = 512;
/// Different pictures of the whole deck, how often a slide and the deck name one, and the longest
/// edge one is kept at.
/// Distinct pictures of a deck, and the memory they take once decoded (T3 Code's
/// limit on a file's media).
const PICTURES: usize = 500;
const DECODED: usize = 128 * 1024 * 1024;
const SLIDE_REFERENCES: usize = 60;
const DECK_REFERENCES: usize = 1_000;
const PICTURE_EDGE: u32 = 800;
/// The width a picture is shown at, at most.
const SHOWN_WIDTH: f32 = 360.;
const NO_SLIDES: &str = "Preview limited to presentations with 1 to 500 slides.";

#[derive(Clone, Debug)]
pub(super) struct Deck {
    pub slides: Vec<Slide>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Slide {
    pub title: Vec<String>,
    pub text: Vec<String>,
    pub notes: Vec<String>,
    pub hidden: bool,
    /// The pictures as their parts of the file, then as read. A name is shared by all who use it.
    parts: Vec<Arc<str>>,
    pub pictures: Vec<Arc<RenderImage>>,
    /// Some lines or pictures are left out.
    pub cut: bool,
}

/// Where the paragraph being read belongs.
#[derive(Clone, Copy, PartialEq)]
enum Into {
    Title,
    Text,
    Notes,
}

/// The lines of the deck as they are read, and what is left of its limits.
struct Lines {
    line: String,
    left: usize,
    pictures: usize,
}

impl Lines {
    /// Whether `slide` may name one more picture.
    fn admit(&mut self, slide: &mut Slide) -> bool {
        if self.pictures == 0 || slide.parts.len() == SLIDE_REFERENCES {
            slide.cut = true;
            return false;
        }
        self.pictures -= 1;
        true
    }

    fn push(&mut self, part: &str) {
        if self.line.len() <= LINE_CHARS * 4 {
            self.line.push_str(part);
        }
    }

    /// Ends the line, and puts it into `slide`.
    fn end(&mut self, slide: &mut Slide, into: Into) {
        let line = std::mem::take(&mut self.line);
        if line.trim().is_empty() {
            return;
        }
        let held = slide.title.len() + slide.text.len() + slide.notes.len();
        if self.left == 0 || held == SLIDE_LINES {
            slide.cut = true;
            return;
        }
        self.left -= 1;
        let mut kept: String = line
            .chars()
            .take(LINE_CHARS)
            .map(super::rich_data::printable)
            .collect();
        if line.chars().nth(LINE_CHARS).is_some() {
            kept.push('…');
        }
        match into {
            Into::Title => slide.title.push(kept),
            Into::Text => slide.text.push(kept),
            Into::Notes => slide.notes.push(kept),
        }
    }
}

pub(super) fn load(mut file: impl Source, odp: bool) -> Result<Deck, String> {
    let mut package = Package::open(&mut file)?;
    let mut lines = Lines {
        line: String::new(),
        left: DECK_LINES,
        pictures: DECK_REFERENCES,
    };
    let mut slides = if odp {
        open_document(&package.required("content.xml")?, &mut lines)?
    } else {
        open_xml(&mut package, &mut lines)?
    };
    if slides.is_empty() {
        return Err(NO_SLIDES.into());
    }
    pictures(&mut package, &mut slides, DECODED);
    Ok(Deck { slides })
}

/// Reads each slide's pictures, one decode for a picture many slides share. One
/// that cannot be read is left out.
fn pictures(package: &mut Package, slides: &mut [Slide], mut decoded: usize) {
    let mut read: HashMap<Arc<str>, Option<Arc<RenderImage>>> = HashMap::new();
    for slide in slides {
        for part in std::mem::take(&mut slide.parts) {
            let picture = match read.get(&part) {
                Some(picture) => picture.clone(),
                None if read.len() == PICTURES || decoded == 0 => None,
                None => {
                    let picture = package.part(&part).ok().flatten().and_then(|bytes| {
                        let format = image::guess_format(&bytes).ok()?;
                        crate::attachment_preview::picture_of(bytes, format, PICTURE_EDGE)
                            .ok()
                            .map(|picture| picture.frame)
                    });
                    // One that does not fit what is left is not kept.
                    let picture = picture.filter(|frame| {
                        let size = frame.as_bytes(0).map_or(0, <[u8]>::len);
                        let fits = size <= decoded;
                        decoded = if fits { decoded - size } else { 0 };
                        fits
                    });
                    read.insert(part, picture.clone());
                    picture
                }
            };
            match picture {
                Some(picture) => slide.pictures.push(picture),
                None => slide.cut = true,
            }
        }
    }
}

fn open_xml(package: &mut Package, lines: &mut Lines) -> Result<Vec<Slide>, String> {
    const DECK: &str = "ppt/presentation.xml";
    let deck = package.required(DECK)?;
    let mut ids = Vec::new();
    walk(&deck, |node| {
        if let Node::Open(tag) = node
            && tag.name() == "sldId"
            && let Some(id) = tag.prefixed("id")
        {
            if ids.len() == SLIDES {
                return Err(NO_SLIDES.into());
            }
            ids.push(id.into_owned());
        }
        Ok(())
    })?;
    let relations: HashMap<_, _> = package.relations(DECK)?.into_iter().collect();
    let mut slides = Vec::new();
    for id in ids {
        let part = relations.get(&id).ok_or(super::package::INVALID)?;
        let xml = package.required(part)?;
        let linked: HashMap<String, Arc<str>> = package
            .relations(part)?
            .into_iter()
            .map(|(id, part)| (id, part.into()))
            .collect();
        let mut slide = Slide::default();
        shapes(&xml, &linked, false, &mut slide, lines)?;
        if let Some(notes) = linked.values().find(|part| part.contains("notesSlide")) {
            let xml = package.required(notes)?;
            shapes(&xml, &HashMap::new(), true, &mut slide, lines)?;
        }
        slides.push(slide);
    }
    Ok(slides)
}

/// The text and pictures of one slide, or the text of its notes page.
fn shapes(
    xml: &[u8],
    linked: &HashMap<String, Arc<str>>,
    notes: bool,
    slide: &mut Slide,
    lines: &mut Lines,
) -> Result<(), String> {
    let mut placeholder = String::new();
    // Inside a copy of what another branch of the file says already.
    let (mut fallback, mut reading) = (0usize, false);
    walk(xml, |node| {
        match node {
            Node::Open(tag) => match tag.name() {
                "Fallback" => fallback += 1,
                _ if fallback > 0 => {}
                "sld" => {
                    slide.hidden = matches!(tag.attr("show").as_deref(), Some("0" | "false"));
                }
                "sp" => placeholder.clear(),
                "ph" => placeholder = tag.attr("type").unwrap_or_default().into_owned(),
                "t" => reading = true,
                "br" => lines.push(" "),
                "blip" if !notes => {
                    let part = tag.prefixed("embed").and_then(|id| linked.get(&*id));
                    if let Some(part) = part
                        && lines.admit(slide)
                    {
                        slide.parts.push(part.clone());
                    }
                }
                _ => {}
            },
            Node::Close(name) => match name {
                "Fallback" => fallback = fallback.saturating_sub(1),
                "t" => reading = false,
                "p" if fallback == 0 => {
                    // A notes page also repeats the slide's number and picture.
                    if notes && placeholder != "body" {
                        lines.line.clear();
                    } else if notes {
                        lines.end(slide, Into::Notes);
                    } else if matches!(placeholder.as_str(), "title" | "ctrTitle") {
                        lines.end(slide, Into::Title);
                    } else {
                        lines.end(slide, Into::Text);
                    }
                }
                "sp" => placeholder.clear(),
                _ => {}
            },
            Node::Text(part) => {
                if reading && fallback == 0 {
                    lines.push(part);
                }
            }
        }
        Ok(())
    })
}

fn open_document(xml: &[u8], lines: &mut Lines) -> Result<Vec<Slide>, String> {
    let mut slides: Vec<Slide> = Vec::new();
    let mut hidden = HashSet::new();
    let mut style = String::new();
    let mut slide: Option<Slide> = None;
    let (mut title, mut notes, mut reading) = (false, false, 0usize);
    let mut pictured = false;
    walk(xml, |node| {
        match node {
            Node::Open(tag) => match tag.name() {
                "style" => style = tag.attr("name").unwrap_or_default().into_owned(),
                "drawing-page-properties"
                    if tag.attr("visibility").as_deref() == Some("hidden") =>
                {
                    hidden.insert(style.clone());
                }
                "page" => {
                    slide = Some(Slide {
                        hidden: tag
                            .attr("style-name")
                            .is_some_and(|name| hidden.contains(&*name)),
                        ..Slide::default()
                    });
                }
                "notes" => notes = true,
                "frame" => {
                    title = tag.attr("class").as_deref() == Some("title");
                    pictured = false;
                }
                // A frame's later pictures are stand-ins for its first.
                "image" if !notes && !pictured => {
                    if let (Some(slide), Some(href)) = (&mut slide, tag.attr("href")) {
                        pictured = true;
                        // Only what the file itself carries: a web address is no part.
                        if lines.admit(slide) {
                            slide.parts.push(super::package::resolve("", &href).into());
                        }
                    }
                }
                "p" | "h" => reading += 1,
                "s" | "tab" | "line-break" if reading > 0 => lines.push(" "),
                _ => {}
            },
            Node::Close(name) => match name {
                "page" => {
                    if let Some(slide) = slide.take() {
                        if slides.len() == SLIDES {
                            return Err(NO_SLIDES.into());
                        }
                        slides.push(slide);
                    }
                }
                "notes" => notes = false,
                "frame" => title = false,
                "p" | "h" => {
                    reading = reading.saturating_sub(1);
                    let into = if notes {
                        Into::Notes
                    } else if title {
                        Into::Title
                    } else {
                        Into::Text
                    };
                    match &mut slide {
                        Some(slide) => lines.end(slide, into),
                        None => lines.line.clear(),
                    }
                }
                _ => {}
            },
            Node::Text(part) => {
                if reading > 0 {
                    lines.push(part);
                }
            }
        }
        Ok(())
    })?;
    Ok(slides)
}

pub(super) fn render(deck: &Deck, palette: Palette, cx: &App) -> AnyElement {
    let count = deck.slides.len();
    v_flex()
        .id("preview-slides")
        .test_support()
        .p_4()
        .gap_3()
        .children(deck.slides.iter().enumerate().map(|(ix, slide)| {
            v_flex()
                .id(("preview-slide", ix))
                .test_support()
                .min_w_0()
                .gap_2()
                .p_3()
                .rounded(cx.theme().radius)
                .bg(palette.surface)
                .child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(palette.text_secondary)
                        .child(format!("Slide {} of {count}", ix + 1))
                        .when(slide.hidden, |row| {
                            row.child(div().text_color(palette.warning).child("Hidden slide"))
                        }),
                )
                .children(
                    slide
                        .title
                        .iter()
                        .map(|line| div().text_sm().font_medium().child(line.clone())),
                )
                .children(
                    slide
                        .text
                        .iter()
                        .map(|line| div().text_sm().child(line.clone())),
                )
                .children(slide.pictures.iter().map(|picture| {
                    let size = picture.size(0);
                    let (w, h) = (size.width.0 as f32, size.height.0 as f32);
                    let shown = w.min(SHOWN_WIDTH);
                    img(picture.clone())
                        .w(px(shown))
                        .h(px(h * shown / w.max(1.)))
                        .max_w_full()
                }))
                .when(!slide.notes.is_empty(), |block| {
                    block.child(
                        v_flex()
                            .gap_1()
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(div().font_medium().child("Speaker notes"))
                            .children(slide.notes.iter().map(|line| div().child(line.clone()))),
                    )
                })
                .when(slide.cut, |block| {
                    block.child(
                        div()
                            .text_xs()
                            .text_color(palette.warning)
                            .child("Some of this slide is not shown."),
                    )
                })
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::super::package::zipped;
    use super::*;
    use std::io::Cursor;

    fn png() -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::RgbaImage::new(4, 2)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    fn pptx(slides: usize) -> Vec<u8> {
        let ids: String = (0..slides)
            .map(|n| format!(r#"<p:sldId id="{}" r:id="s"/>"#, 256 + n))
            .collect();
        let deck = format!(r#"<p:presentation xmlns:p="p" xmlns:r="r">{ids}</p:presentation>"#);
        let picture = png();
        zipped(&[
            ("ppt/presentation.xml", deck.as_bytes()),
            (
                "ppt/_rels/presentation.xml.rels",
                br#"<R><Relationship Id="s" Target="slides/slide1.xml"/></R>"#,
            ),
            (
                "ppt/slides/slide1.xml",
                br#"<p:sld show="0" xmlns:p="p" xmlns:a="a" xmlns:r="r" xmlns:mc="m"><p:sp><p:nvPr><p:ph type="ctrTitle"/></p:nvPr><a:p><a:r><a:t>Plan &amp; </a:t></a:r><a:r><a:t>results</a:t></a:r></a:p></p:sp><mc:AlternateContent><mc:Choice><p:sp><a:p><a:r><a:t>Once</a:t></a:r></a:p></p:sp></mc:Choice><mc:Fallback><p:sp><a:p><a:r><a:t>Twice</a:t></a:r></a:p></p:sp></mc:Fallback></mc:AlternateContent><p:pic><a:blip r:embed="i"/></p:pic><p:pic><a:blip r:link="web"/></p:pic></p:sld>"#,
            ),
            (
                "ppt/slides/_rels/slide1.xml.rels",
                br#"<R><Relationship Id="i" Target="../media/a.png"/><Relationship Id="web" Target="https://example.invalid/a.png" TargetMode="External"/><Relationship Id="n" Target="../notesSlides/notesSlide1.xml"/></R>"#,
            ),
            (
                "ppt/notesSlides/notesSlide1.xml",
                br#"<p:notes xmlns:p="p" xmlns:a="a"><p:sp><p:ph type="sldNum"/><a:p><a:r><a:t>1</a:t></a:r></a:p></p:sp><p:sp><p:ph type="body"/><a:p><a:r><a:t>Say hello</a:t></a:r></a:p></p:sp></p:notes>"#,
            ),
            ("ppt/media/a.png", &picture),
        ])
    }

    #[test]
    fn a_powerpoint_deck_is_read_slide_by_slide() {
        let deck = load(Cursor::new(pptx(2)), false).unwrap();
        assert_eq!(deck.slides.len(), 2);
        let slide = &deck.slides[0];
        assert_eq!(slide.title, ["Plan & results"]);
        assert_eq!(slide.text, ["Once"]);
        assert_eq!(slide.notes, ["Say hello"]);
        assert!(slide.hidden && !slide.cut);
        assert_eq!(slide.pictures.len(), 1);
        assert_eq!(slide.pictures[0].size(0).width.0, 4);
    }

    #[test]
    fn an_open_document_deck_is_read_slide_by_slide() {
        let content = br#"<o:document-content xmlns:o="o" xmlns:draw="d" xmlns:text="t" xmlns:style="s" xmlns:presentation="p" xmlns:xlink="x"><style:style style:name="off"><style:drawing-page-properties presentation:visibility="hidden"/></style:style><draw:page draw:name="a"><draw:frame presentation:class="title"><draw:text-box><text:p>Plan</text:p></draw:text-box></draw:frame><draw:frame><draw:image xlink:href="./Pictures/a.png"/><draw:image xlink:href="Pictures/b.png"/></draw:frame><draw:frame><draw:image xlink:href="https://example.invalid/a.png"/></draw:frame><presentation:notes><draw:frame><draw:text-box><text:p>Say hello</text:p></draw:text-box></draw:frame></presentation:notes></draw:page><draw:page draw:style-name="off"><draw:frame><draw:text-box><text:p>a<text:s/>b</text:p></draw:text-box></draw:frame></draw:page></o:document-content>"#;
        let picture = png();
        let file = zipped(&[("content.xml", content), ("Pictures/a.png", &picture)]);
        let deck = load(Cursor::new(file), true).unwrap();
        let first = &deck.slides[0];
        assert_eq!(first.title, ["Plan"]);
        assert_eq!(first.notes, ["Say hello"]);
        assert_eq!(
            (first.pictures.len(), first.hidden, first.cut),
            (1, false, true)
        );
        let second = &deck.slides[1];
        assert_eq!(second.text, ["a b"]);
        assert!(second.hidden);
    }

    #[test]
    fn a_slide_and_a_deck_name_only_so_many_pictures() {
        let deck = |slides: usize, references: usize| {
            let ids: String = (0..slides).map(|_| r#"<p:sldId r:id="s"/>"#).collect();
            let deck = format!(r#"<p:presentation xmlns:p="p" xmlns:r="r">{ids}</p:presentation>"#);
            let slide = format!(
                r#"<p:sld xmlns:p="p" xmlns:a="a" xmlns:r="r">{}</p:sld>"#,
                r#"<a:blip r:embed="i"/>"#.repeat(references)
            );
            let picture = png();
            let file = zipped(&[
                ("ppt/presentation.xml", deck.as_bytes()),
                (
                    "ppt/_rels/presentation.xml.rels",
                    br#"<R><Relationship Id="s" Target="slides/slide1.xml"/></R>"#,
                ),
                ("ppt/slides/slide1.xml", slide.as_bytes()),
                (
                    "ppt/slides/_rels/slide1.xml.rels",
                    br#"<R><Relationship Id="i" Target="../media/a.png"/></R>"#,
                ),
                ("ppt/media/a.png", &picture),
            ]);
            load(Cursor::new(file), false).unwrap()
        };
        let one = deck(1, 20_000);
        assert_eq!(
            (one.slides[0].pictures.len(), one.slides[0].cut),
            (SLIDE_REFERENCES, true)
        );
        let many = deck(40, SLIDE_REFERENCES);
        let shown: usize = many.slides.iter().map(|slide| slide.pictures.len()).sum();
        assert_eq!(shown, DECK_REFERENCES);
        assert!(!many.slides[0].cut && many.slides[39].cut);
    }

    #[test]
    fn a_deck_keeps_every_picture_that_fits_its_memory() {
        let picture = png();
        let relations: String = (0..80)
            .map(|n| format!(r#"<Relationship Id="i{n}" Target="../media/{n}.png"/>"#))
            .collect();
        let relations = format!("<R>{relations}</R>");
        // Each picture is 4 by 2, so 32 bytes decoded.
        let names: Vec<String> = (0..80).map(|n| format!("ppt/media/{n}.png")).collect();
        let slide = |at: usize| {
            format!(r#"<p:sld xmlns:a="a" xmlns:r="r"><a:blip r:embed="i{at}"/></p:sld>"#)
        };
        let slides: Vec<String> = (0..80).map(slide).collect();
        let slide_names: Vec<String> = (0..80).map(|n| format!("ppt/slides/{n}.xml")).collect();
        let slide_relations: Vec<String> = (0..80)
            .map(|n| format!("ppt/slides/_rels/{n}.xml.rels"))
            .collect();
        let ids: String = (0..80)
            .map(|n| format!(r#"<p:sldId r:id="s{n}"/>"#))
            .collect();
        let deck = format!(r#"<p:presentation xmlns:p="p" xmlns:r="r">{ids}</p:presentation>"#);
        let deck_relations: String = (0..80)
            .map(|n| format!(r#"<Relationship Id="s{n}" Target="slides/{n}.xml"/>"#))
            .collect();
        let deck_relations = format!("<R>{deck_relations}</R>");
        let mut parts = vec![
            ("ppt/presentation.xml", deck.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", deck_relations.as_bytes()),
        ];
        for n in 0..80 {
            parts.push((&slide_names[n], slides[n].as_bytes()));
            parts.push((&slide_relations[n], relations.as_bytes()));
            parts.push((&names[n], &picture));
        }
        let file = zipped(&parts);
        let deck = load(Cursor::new(&file), false).unwrap();
        assert!(
            deck.slides
                .iter()
                .all(|slide| slide.pictures.len() == 1 && !slide.cut)
        );
        // Room for three: the rest are cut.
        let mut input = Cursor::new(&file);
        let mut package = Package::open(&mut input).unwrap();
        let mut slides = deck.slides.clone();
        for (at, slide) in slides.iter_mut().enumerate() {
            slide.pictures.clear();
            slide.parts.push(format!("ppt/media/{at}.png").into());
        }
        pictures(&mut package, &mut slides, 3 * 32);
        let shown: usize = slides.iter().map(|slide| slide.pictures.len()).sum();
        assert_eq!(shown, 3);
        assert!(!slides[2].cut && slides[3].cut);
    }

    #[test]
    fn too_many_or_no_slides_and_damage_say_why() {
        assert_eq!(load(Cursor::new(pptx(501)), false).unwrap_err(), NO_SLIDES);
        assert_eq!(load(Cursor::new(pptx(0)), false).unwrap_err(), NO_SLIDES);
        let file = pptx(1);
        assert!(load(Cursor::new(&file[..file.len() - 40]), false).is_err());
        let bomb = br#"<!DOCTYPE a [<!ENTITY b "bbbbbbbbbb">]><o>&b;</o>"#;
        let odp = zipped(&[("content.xml", bomb)]);
        assert!(load(Cursor::new(odp), true).unwrap_err().contains("XML"));
    }
}
