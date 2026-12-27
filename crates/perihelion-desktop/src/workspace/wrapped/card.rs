//! The card to share, after T3 Code's `shareCard.ts` (MIT), drawn as SVG and
//! rendered to PNG with the fonts of this computer. It names public models only:
//! no projects, computers, chats or money.

use std::fmt::Write as _;
use std::sync::{Arc, LazyLock};

use gpui_kit::component::Theme;
use gpui_kit::{Hsla, Rgba};
use perihelion_engine::{
    Family, WrappedDate as Date, WrappedReport, grouped, hour_label, short_day,
};
use resvg::{tiny_skia, usvg};

use crate::theme::Palette;

const W: f32 = 1600.;
const H: f32 = 900.;
const EDGE: f32 = 16.;
const GAP: f32 = 14.;
const PAD: f32 = 34.;
const FONT: &str = "Inter, Helvetica Neue, Helvetica, Arial, DejaVu Sans, sans-serif";

/// The colours of the card, from the theme in use.
#[derive(Clone)]
pub(super) struct Colors {
    pub background: Hsla,
    pub tile: Hsla,
    pub ink: Hsla,
    pub dim: Hsla,
    pub accent: Hsla,
    pub families: [Hsla; 10],
}

pub(super) fn family_colors(theme: &Theme, palette: &Palette) -> [Hsla; 10] {
    [
        palette.warning,
        theme.foreground.opacity(0.85),
        palette.info,
        palette.added,
        palette.removed,
        palette.accent,
        palette.warning.opacity(0.55),
        palette.info.opacity(0.55),
        palette.added.opacity(0.55),
        theme.muted_foreground,
    ]
}

pub(super) fn family_color(family: Option<Family>, colors: &[Hsla; 10], or: Hsla) -> Hsla {
    family.map_or(or, |family| {
        let at = Family::ALL.iter().position(|f| *f == family);
        colors[at.unwrap_or(9)]
    })
}

impl Colors {
    pub(super) fn of(theme: &Theme, palette: &Palette) -> Self {
        Self {
            background: theme.background,
            tile: palette.surface,
            ink: theme.foreground,
            dim: theme.muted_foreground,
            accent: palette.accent,
            families: family_colors(theme, palette),
        }
    }
}

fn paint(color: Hsla) -> String {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    format!(
        "fill=\"#{:02x}{:02x}{:02x}\" fill-opacity=\"{:.3}\"",
        byte(c.r),
        byte(c.g),
        byte(c.b),
        c.a.clamp(0., 1.)
    )
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

struct Svg(String);

impl Svg {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: Hsla) {
        let _ = write!(
            self.0,
            "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"{r}\" {}/>",
            w.max(0.),
            h.max(0.),
            paint(fill)
        );
    }

    /// Text of at most `size`, made smaller to stay within `room`.
    fn text(&mut self, at: (f32, f32), text: &str, size: f32, room: f32, fill: Hsla, end: bool) {
        let (x, y) = at;
        // Digits and letters of these fonts are at most about this wide, in ems.
        let size = size.min(room / (text.chars().count().max(1) as f32 * 0.6));
        let anchor = if end { "end" } else { "start" };
        let _ = write!(
            self.0,
            "<text x=\"{x:.1}\" y=\"{y:.1}\" font-family=\"{FONT}\" font-weight=\"700\" \
             font-size=\"{size:.1}\" text-anchor=\"{anchor}\" {}>{}</text>",
            paint(fill),
            escaped(text)
        );
    }

    /// A tile with a big number and the words for it.
    fn stat(&mut self, c: &Colors, frame: [f32; 4], value: &str, unit: &str) {
        let [x, y, w, h] = frame;
        self.rect(x, y, w, h, 20., c.tile);
        let room = w - PAD * 2.;
        let size = (h * 0.5).min(104.);
        let base = y + h / 2. + size * 0.2;
        self.text((x + PAD, base), value, size, room, c.ink, false);
        self.text((x + PAD, base + 44.), unit, 28., room, c.dim, false);
    }
}

fn counted<'a>(n: usize, one: &'a str, other: &'a str) -> &'a str {
    if n == 1 { one } else { other }
}

fn month_or_day(day: Date, months: bool) -> String {
    match months {
        true => day.strftime("%b").to_string(),
        false => short_day(day),
    }
}

/// The card as SVG.
pub(super) fn svg(report: &WrappedReport, c: &Colors) -> String {
    let mut o = Svg(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{W}\" height=\"{H}\" \
         viewBox=\"0 0 {W} {H}\">"
    ));
    o.rect(0., 0., W, H, 0., c.background);

    // The name along the top, so a stranger knows what the numbers are about.
    let logo = include_str!("../../../assets/logo-source.svg").replacen(
        "<svg",
        &format!(
            "<svg x=\"{}\" y=\"{}\" width=\"52\" height=\"52\"",
            EDGE + 4.,
            EDGE + 6.
        ),
        1,
    );
    o.0.push_str(&logo);
    o.text(
        (EDGE + 68., EDGE + 46.),
        "Perihelion",
        44.,
        500.,
        c.ink,
        false,
    );
    o.text(
        (W - EDGE - 8., EDGE + 46.),
        "Wrapped 2026",
        34.,
        500.,
        c.dim,
        true,
    );

    // The main model, and the year by family.
    let band = 72.;
    let (hx, hy, hw, hh) = (EDGE, EDGE + band, 790., H - EDGE * 2. - band);
    o.rect(hx, hy, hw, hh, 20., c.tile);
    let room = hw - PAD * 2.;
    let top = report.main_model.as_ref().and_then(|m| m.ranking.first());
    let (lead, name, under) = match top {
        Some((model, days)) => (
            "My main model",
            model.name.clone(),
            Some(format!(
                "for {} {}",
                grouped(*days),
                counted(*days, "day", "days")
            )),
        ),
        None => (
            counted(report.prompts, "prompt", "prompts"),
            grouped(report.prompts),
            None,
        ),
    };
    let color = top.map_or(c.ink, |(model, _)| {
        family_color(Some(model.family), &c.families, c.ink)
    });
    o.text((hx + PAD, hy + PAD + 24.), lead, 30., room, c.dim, false);
    o.text((hx + PAD, hy + 210.), &name, 136., room, color, false);
    if let Some(under) = &under {
        o.text((hx + PAD, hy + 262.), under, 34., room, c.ink, false);
    }
    let (chart_top, chart_bottom) = (hy + 320., hy + hh - PAD - 40.);
    let months = report.unit == perihelion_engine::Unit::Month;
    if let Some(periods) = &report.families {
        let mut x = hx + PAD;
        for family in Family::ALL {
            let shown = periods.iter().any(|p| {
                p.1.as_ref()
                    .is_some_and(|s| s.get(&family).copied().unwrap_or(0.) >= 0.01)
            });
            if !shown || family == Family::Other {
                continue;
            }
            let width = 40. + family.name().len() as f32 * 14.;
            if x + width > hx + PAD + room {
                break;
            }
            let fill = family_color(Some(family), &c.families, c.accent);
            o.rect(x, chart_top, 22., 22., 6., fill);
            o.text(
                (x + 32., chart_top + 20.),
                family.name(),
                24.,
                width,
                c.ink,
                false,
            );
            x += width + 26.;
        }
        let from = chart_top + 44.;
        let step = (room + 8.) / periods.len().max(1) as f32;
        let every = (76. / step).ceil().max(1.) as usize;
        for (at, (start, shares)) in periods.iter().enumerate() {
            let x = hx + PAD + at as f32 * step;
            let mut y = chart_bottom;
            for (family, share) in shares.iter().flatten() {
                let height = *share as f32 * (chart_bottom - from);
                y -= height;
                let fill = family_color(Some(*family), &c.families, c.accent);
                o.rect(x, y + 2., step - 8., (height - 4.).max(1.), 7., fill);
            }
            if at % every == 0 {
                let label = month_or_day(*start, months);
                o.text((x, chart_bottom + 34.), &label, 22., 120., c.dim, false);
            }
        }
    } else {
        // Too short a history for a mix still has active days to show.
        let most = report.daily.iter().map(|d| d.1).max().unwrap_or(1).max(1);
        let step = (room + 6.) / report.daily.len().max(14) as f32;
        for (at, (_, prompts)) in report.daily.iter().enumerate() {
            let height = (*prompts as f32 / most as f32 * (chart_bottom - chart_top)).max(8.);
            let x = hx + PAD + at as f32 * step;
            let width = (step - 6.).max(2.);
            o.rect(x, chart_bottom - height, width, height, 6., c.accent);
        }
    }

    // The smaller tiles. A short history has no busiest hour yet.
    let (rx, ry) = (hx + hw + GAP, hy);
    let (rw, rh) = (W - EDGE - rx, hh);
    let rows = if report.hours.is_some() { 4 } else { 3 };
    let row_h = (rh - GAP * (rows - 1) as f32) / rows as f32;
    let row = |at: usize| ry + at as f32 * (row_h + GAP);
    let half = (rw - GAP) / 2.;
    let agents = report.peak.len().max(1);
    let wide = report.workday.as_ref().map_or(rw, |_| half);
    o.stat(
        c,
        [rx, row(0), wide, row_h],
        &grouped(agents),
        counted(agents, "agent at once", "agents at once"),
    );
    if let Some(day) = &report.workday {
        let hours = day.agent_hours.round() as usize;
        o.stat(
            c,
            [rx + half + GAP, row(0), half, row_h],
            &grouped(hours),
            "agent hours in one day",
        );
    }
    if let Some(hours) = &report.hours {
        o.rect(rx, row(1), rw, row_h, 20., c.tile);
        let words = rw * 0.32;
        let base = row(1) + row_h / 2. + 8.;
        let label = hour_label(hours.busiest);
        o.text((rx + PAD, base), &label, 72., words, c.ink, false);
        o.text(
            (rx + PAD, base + 42.),
            "my busiest hour",
            28.,
            words,
            c.dim,
            false,
        );
        let from = rx + PAD + words + 34.;
        let step = (rx + rw - PAD - from + 5.) / 24.;
        let tall = row_h - 52.;
        let most = hours.prompts.iter().copied().max().unwrap_or(1).max(1);
        for (hour, prompts) in hours.prompts.iter().enumerate() {
            let height = (*prompts as f32 / most as f32 * tall).max(5.);
            let fill = if hour == hours.busiest {
                c.accent
            } else {
                c.dim
            };
            let x = from + hour as f32 * step;
            o.rect(x, row(1) + 26. + tall - height, step - 5., height, 4., fill);
        }
    }
    let second = match &report.longest_thread {
        Some(thread) => Some((
            thread.prompts,
            counted(
                thread.prompts,
                "prompt in one thread",
                "prompts in one thread",
            ),
        )),
        None => (report.settled_threads > 0).then(|| {
            let n = report.settled_threads;
            (n, counted(n, "thread done", "threads done"))
        }),
    };
    // Without a main model the large tile already counts the prompts.
    let prompted = !(top.is_none() && second.is_some());
    let at = row(rows - 2);
    if prompted {
        let w = if second.is_some() { half } else { rw };
        let unit = counted(report.prompts, "prompt", "prompts");
        o.stat(c, [rx, at, w, row_h], &grouped(report.prompts), unit);
    }
    if let Some((value, unit)) = second {
        let (x, w) = if prompted {
            (rx + half + GAP, half)
        } else {
            (rx, rw)
        };
        o.stat(c, [x, at, w, row_h], &grouped(value), unit);
    }

    // A square for every day since the first prompt, stronger on busier ones.
    let y = row(rows - 1);
    o.rect(rx, y, rw, row_h, 20., c.tile);
    let words = rw * 0.26;
    let base = y + row_h / 2. + 8.;
    let active = report.daily.len();
    o.text((rx + PAD, base), &grouped(active), 72., words, c.ink, false);
    let unit = counted(active, "active day", "active days");
    o.text((rx + PAD, base + 42.), unit, 28., words, c.dim, false);
    if let (Some(first), Some(last)) = (report.daily.first(), report.daily.last()) {
        let days = |to: Date| first.0.until(to).map_or(0, |span| span.get_days());
        // The squares stand in weeks that start on Monday.
        let lead = i32::from(first.0.weekday().to_monday_zero_offset());
        let weeks = (days(last.0) + lead) / 7 + 1;
        let columns = weeks.max(18);
        let from = rx + PAD + words + 40.;
        let pitch = ((rx + rw - PAD - from) / columns as f32).min((row_h - 52.) / 7.);
        let left = rx + rw - PAD - pitch * columns as f32;
        let top = y + (row_h - pitch * 7.) / 2.;
        let mut sorted: Vec<usize> = report.daily.iter().map(|d| d.1).collect();
        sorted.sort_unstable();
        let mut by_day = std::collections::HashMap::new();
        for (day, prompts) in &report.daily {
            by_day.insert(days(*day) + lead, *prompts);
        }
        for at in 0..columns * 7 {
            let fill = match by_day.get(&at) {
                None => c.ink.opacity(0.08),
                Some(prompts) => {
                    let rank = sorted.partition_point(|n| n <= prompts);
                    let shade = (rank * 4).div_ceil(sorted.len()).clamp(1, 4);
                    c.accent.opacity(shade as f32 * 0.25)
                }
            };
            let x = left + (at / 7) as f32 * pitch;
            let cell = top + (at % 7) as f32 * pitch;
            o.rect(x, cell, pitch * 0.84, pitch * 0.84, pitch * 0.2, fill);
        }
    }
    o.0.push_str("</svg>");
    o.0
}

/// The card as a PNG. Blocking: call it off the UI thread.
pub(super) fn png(report: &WrappedReport, colors: &Colors) -> Result<Arc<Vec<u8>>, String> {
    static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        Arc::new(fonts)
    });
    let options = usvg::Options {
        fontdb: FONTS.clone(),
        ..Default::default()
    };
    let failed = |what: &str| format!("Couldn't draw the card: {what}");
    let tree =
        usvg::Tree::from_str(&svg(report, colors), &options).map_err(|e| failed(&e.to_string()))?;
    let mut picture =
        tiny_skia::Pixmap::new(W as u32, H as u32).ok_or_else(|| failed("no memory"))?;
    resvg::render(
        &tree,
        tiny_skia::Transform::identity(),
        &mut picture.as_mut(),
    );
    picture
        .encode_png()
        .map(Arc::new)
        .map_err(|e| failed(&e.to_string()))
}
