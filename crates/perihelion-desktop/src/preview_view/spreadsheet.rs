//! Excel and OpenDocument workbooks as grids of the values they show. Formulas
//! are not run: their saved results are read. No styles or charts.

use std::collections::HashSet;

use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, StyledExt as _, button::ButtonVariants as _,
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, ClipboardItem, Context, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, base::TestSupportExt as _, div,
    prelude::FluentBuilder as _, px, uniform_list,
};

use super::package::{INVALID, Node, Package, Source, is_limit, walk};
use super::rich_data::{self, CELL_W, FIELD_CHARS, NUMBER_W, TABLE_ROWS, Table};
use super::{Content, Palette, PreviewView, centered};
use crate::motion::Button;
use crate::workspace::scrolls_sideways;

const COLUMNS: usize = 64;
const SHEETS: usize = 64;
/// Cells kept for the grids of one workbook, empty ones included.
const CELLS: usize = 2_500_000;
/// Bytes of the strings a workbook shares between its cells, and of all its text.
const SHARED_BYTES: usize = 32 * 1024 * 1024;
const TEXT_BYTES: usize = 64 * 1024 * 1024;
/// T3 Code's limit on one copy.
const COPY_CELLS: usize = 200_000;

#[derive(Clone, Debug)]
pub(super) struct Book {
    pub sheets: Vec<Sheet>,
}

#[derive(Clone, Debug)]
pub(super) struct Sheet {
    pub name: String,
    pub table: Table,
    /// A limit of the whole workbook came before all of this sheet was read.
    pub cut: bool,
}

/// A cell, by row and column from zero.
pub(super) type At = (usize, usize);

/// What is left of the limits of one workbook.
struct Budget {
    cells: usize,
    bytes: usize,
    /// One was refused: nothing more is made.
    spent: bool,
}

impl Budget {
    fn new() -> Self {
        Self {
            cells: CELLS,
            bytes: TEXT_BYTES,
            spent: false,
        }
    }

    /// `text` as it is kept. Its copies are shared, so it is charged once.
    fn keep(&mut self, text: &str, limited: &mut bool) -> SharedString {
        let kept = clean(text, limited);
        if kept.len() > self.bytes {
            (*limited, self.spent) = (true, true);
            return SharedString::default();
        }
        self.bytes -= kept.len();
        kept.into()
    }
}

pub(super) fn load(mut file: impl Source, ods: bool) -> Result<Book, String> {
    let mut package = Package::open(&mut file)?.spreadsheet();
    let mut budget = Budget::new();
    let sheets = if ods {
        open_document(&package.required("content.xml")?, &mut budget)?
    } else {
        open_xml(&mut package, &mut budget)?
    };
    Ok(Book { sheets })
}

/// What a cell holds, as it is kept: line breaks and tabs stay for copying.
fn clean(text: &str, limited: &mut bool) -> String {
    let mut out = String::new();
    for (length, ch) in text.chars().enumerate() {
        if length == FIELD_CHARS {
            out.push('…');
            *limited = true;
            break;
        }
        out.push(match ch {
            '\n' | '\t' => ch,
            _ => rich_data::printable(ch),
        });
    }
    out
}

/// Puts `text` into the grid, within its limits.
fn put(table: &mut Table, (row, column): At, text: &SharedString, budget: &mut Budget) {
    if text.is_empty() {
        return;
    }
    if row >= TABLE_ROWS || column >= COLUMNS {
        table.limited = true;
        return;
    }
    let cost = (row + 1).saturating_sub(table.rows.len())
        + (column + 1).saturating_sub(table.rows.get(row).map_or(0, Vec::len));
    if cost > budget.cells {
        (table.limited, budget.spent) = (true, true);
        return;
    }
    budget.cells -= cost;
    if table.rows.len() <= row {
        table.rows.resize(row + 1, Vec::new());
    }
    let cells = &mut table.rows[row];
    if cells.len() <= column {
        cells.resize(column + 1, SharedString::default());
    }
    cells[column] = text.clone();
    table.columns = table.columns.max(column + 1);
}

fn empty_table() -> Table {
    Table {
        rows: Vec::new(),
        columns: 0,
        limited: false,
    }
}

/// The row and column, from zero, of a reference such as `AB12`.
fn reference(text: &str) -> Option<At> {
    let split = text.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = text.split_at(split);
    let mut column = 0usize;
    for letter in letters.chars() {
        if !letter.is_ascii_uppercase() || column > COLUMNS * 1000 {
            return None;
        }
        column = column * 26 + (letter as usize - 'A' as usize + 1);
    }
    let row: usize = digits.parse().ok()?;
    Some((row.checked_sub(1)?, column.checked_sub(1)?))
}

/// `A`, `B`, … `AA`.
fn column_name(mut column: usize) -> String {
    let mut name = Vec::new();
    loop {
        name.push(b'A' + (column % 26) as u8);
        match (column / 26).checked_sub(1) {
            Some(next) => column = next,
            None => break,
        }
    }
    name.reverse();
    String::from_utf8(name).unwrap_or_default()
}

fn open_xml(package: &mut Package, budget: &mut Budget) -> Result<Vec<Sheet>, String> {
    const WORKBOOK: &str = "xl/workbook.xml";
    let workbook = package.part(WORKBOOK)?.ok_or(INVALID)?;
    let mut listed = Vec::new();
    let mut from_1904 = false;
    walk(&workbook, |node| {
        let Node::Open(tag) = node else { return Ok(()) };
        match tag.name() {
            "workbookPr" => {
                from_1904 = matches!(tag.attr("date1904").as_deref(), Some("1" | "true"));
            }
            "sheet" => {
                let hidden = matches!(tag.attr("state").as_deref(), Some("hidden" | "veryHidden"));
                if !hidden && let Some(id) = tag.prefixed("id") {
                    let name = rich_data::title(&tag.attr("name").unwrap_or_default());
                    listed.push((name, id.into_owned()));
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    if listed.len() > SHEETS {
        return Err("This workbook has invalid or too many sheets.".into());
    }
    let relations = package.relations(WORKBOOK)?;
    let ending = |end: &str| {
        relations
            .iter()
            .find(|(_, part)| part.ends_with(end))
            .map(|(_, part)| part.clone())
    };
    let shared = match ending("sharedStrings.xml") {
        Some(part) => shared_strings(&package.required(&part)?)?,
        None => Vec::new(),
    };
    budget.bytes -= shared
        .iter()
        .flatten()
        .map(|(text, _)| text.len())
        .sum::<usize>();
    let formats = match ending("styles.xml") {
        Some(part) => cell_formats(&package.required(&part)?)?,
        None => Vec::new(),
    };
    let (mut sheets, mut stopped) = (Vec::new(), None);
    for (name, id) in listed {
        let part = relations
            .iter()
            .find(|(held, _)| *held == id)
            .map(|(_, part)| part.clone())
            .ok_or("This workbook has a missing worksheet.")?;
        // A limit keeps what was read so far, this sheet's first rows included.
        let mut table = empty_table();
        let read = package
            .required(&part)
            .and_then(|xml| worksheet(&xml, &shared, &formats, from_1904, budget, &mut table));
        let cut = match read {
            Ok(()) => budget.spent && table.limited,
            Err(why) if is_limit(&why) => {
                stopped = Some(why);
                true
            }
            Err(why) => return Err(why),
        };
        table.limited |= cut;
        sheets.push(Sheet { name, table, cut });
    }
    unless_nothing_was_read(sheets, stopped)
}

/// The sheets, or why the reading stopped when it stopped before any of them.
fn unless_nothing_was_read(
    sheets: Vec<Sheet>,
    stopped: Option<String>,
) -> Result<Vec<Sheet>, String> {
    match stopped {
        Some(why)
            if sheets
                .iter()
                .all(|sheet| sheet.cut && sheet.table.rows.is_empty()) =>
        {
            Err(why)
        }
        _ => Ok(sheets),
    }
}

/// A string cells point into, and whether it was cut.
type Shared = Option<(SharedString, bool)>;

/// The strings cells point into. Those past the byte limit are left empty.
fn shared_strings(xml: &[u8]) -> Result<Vec<Shared>, String> {
    let mut strings: Vec<Shared> = Vec::new();
    let mut bytes = SHARED_BYTES;
    let (mut current, mut text, mut phonetic) = (String::new(), false, false);
    walk(xml, |node| {
        match node {
            Node::Open(tag) => match tag.name() {
                "si" => current.clear(),
                "t" => text = !phonetic,
                "rPh" => phonetic = true,
                _ => {}
            },
            Node::Close(name) => match name {
                "si" => {
                    if strings.len() == CELLS {
                        return Err("This spreadsheet has too much text to preview.".into());
                    }
                    let mut cut = false;
                    let kept = clean(&current, &mut cut);
                    let fits = kept.len() <= bytes;
                    bytes = bytes.saturating_sub(kept.len());
                    strings.push(fits.then(|| (kept.into(), cut)));
                }
                "t" => text = false,
                "rPh" => phonetic = false,
                _ => {}
            },
            Node::Text(part) => {
                if text && current.len() <= FIELD_CHARS * 4 {
                    current.push_str(part);
                }
            }
        }
        Ok(())
    })?;
    Ok(strings)
}

/// The number format of each cell style, as its code.
fn cell_formats(xml: &[u8]) -> Result<Vec<String>, String> {
    let mut custom = std::collections::HashMap::new();
    let mut ids = Vec::new();
    let mut in_cells = false;
    walk(xml, |node| {
        match node {
            Node::Open(tag) => match tag.name() {
                "numFmt" if custom.len() < 1024 => {
                    if let (Some(id), Some(code)) = (tag.attr("numFmtId"), tag.attr("formatCode")) {
                        let code: String = code.chars().take(128).collect();
                        custom.insert(id.into_owned(), code);
                    }
                }
                "cellXfs" => in_cells = true,
                "xf" if in_cells && ids.len() < 65_536 => {
                    ids.push(tag.attr("numFmtId").unwrap_or_default().into_owned());
                }
                _ => {}
            },
            Node::Close("cellXfs") => in_cells = false,
            _ => {}
        }
        Ok(())
    })?;
    Ok(ids
        .into_iter()
        .map(|id| match custom.get(&id) {
            Some(code) => code.clone(),
            None => builtin_format(&id).to_string(),
        })
        .collect())
}

/// The formats Excel knows by number.
fn builtin_format(id: &str) -> &'static str {
    match id {
        "1" => "0",
        "2" => "0.00",
        "3" => "#,##0",
        "4" => "#,##0.00",
        "9" => "0%",
        "10" => "0.00%",
        "11" => "0.00E+00",
        "14" | "15" | "16" | "17" => "yyyy-mm-dd",
        "18" | "20" => "h:mm",
        "19" | "21" => "h:mm:ss",
        "22" => "yyyy-mm-dd h:mm",
        "37" | "38" => "#,##0",
        "39" | "40" => "#,##0.00",
        "45" | "47" => "mm:ss",
        "46" => "[h]:mm:ss",
        _ => "General",
    }
}

fn worksheet(
    xml: &[u8],
    shared: &[Shared],
    formats: &[String],
    from_1904: bool,
    budget: &mut Budget,
    table: &mut Table,
) -> Result<(), String> {
    // Where the next row and cell go when they do not say.
    let (mut row, mut column) = (0usize, 0usize);
    let mut next_row = 0usize;
    let (mut kind, mut style) = (String::new(), 0usize);
    let (mut value, mut reading) = (String::new(), false);
    walk(xml, |node| {
        match node {
            Node::Open(tag) => match tag.name() {
                "row" => {
                    row = tag
                        .attr("r")
                        .and_then(|r| r.parse::<usize>().ok()?.checked_sub(1))
                        .unwrap_or(next_row);
                    next_row = row.saturating_add(1);
                    column = 0;
                }
                "c" => {
                    if let Some((_, at)) = tag.attr("r").and_then(|r| reference(&r)) {
                        column = at;
                    }
                    kind = tag.attr("t").unwrap_or_default().into_owned();
                    style = tag.attr("s").and_then(|s| s.parse().ok()).unwrap_or(0);
                    value.clear();
                }
                // The value, or the text of a string written in the cell.
                "v" | "t" => reading = true,
                _ => {}
            },
            Node::Close(name) => match name {
                "v" | "t" => reading = false,
                "c" => {
                    if row >= TABLE_ROWS || column >= COLUMNS {
                        table.limited |= !value.is_empty();
                    } else if !budget.spent {
                        let text = match kind.as_str() {
                            // One that points nowhere, or at nothing, is an empty cell.
                            "s" => match value
                                .trim()
                                .parse()
                                .ok()
                                .and_then(|at: usize| shared.get(at))
                            {
                                Some(Some((text, cut))) => {
                                    table.limited |= *cut;
                                    text.clone()
                                }
                                Some(None) => "…".into(),
                                None => SharedString::default(),
                            },
                            "b" if !value.is_empty() => {
                                if value.trim() == "1" { "TRUE" } else { "FALSE" }.into()
                            }
                            "" | "n" => match value.trim().parse::<f64>() {
                                Ok(number) => {
                                    let code = formats.get(style).map_or("General", String::as_str);
                                    let shown = format_number(number, code, from_1904);
                                    budget.keep(&shown, &mut table.limited)
                                }
                                Err(_) => budget.keep(&value, &mut table.limited),
                            },
                            _ => budget.keep(&value, &mut table.limited),
                        };
                        put(table, (row, column), &text, budget);
                    } else {
                        table.limited = true;
                    }
                    column = column.saturating_add(1);
                    value.clear();
                }
                _ => {}
            },
            Node::Text(part) => {
                if reading && value.len() <= FIELD_CHARS * 4 {
                    value.push_str(part);
                }
            }
        }
        Ok(())
    })
}

/// A number the way its format shows it, as far as the common formats go.
fn format_number(number: f64, code: &str, from_1904: bool) -> String {
    if !number.is_finite() {
        return number.to_string();
    }
    // Only the section for positive numbers, without its quotes and brackets.
    let mut bare = String::new();
    let (mut quoted, mut bracket, mut literal) = (false, false, false);
    let mut elapsed = false;
    let mut symbol = String::new();
    let mut inside = String::new();
    for ch in code.chars() {
        if literal {
            literal = false;
        } else if quoted {
            quoted = ch != '"';
        } else if bracket {
            if ch == ']' {
                bracket = false;
                if let Some(currency) = inside.strip_prefix('$') {
                    symbol.push_str(currency.split('-').next().unwrap_or_default());
                }
                elapsed |= inside.eq_ignore_ascii_case("h");
                if elapsed {
                    bare.push('h');
                }
            } else {
                inside.push(ch);
            }
        } else {
            match ch {
                '"' => quoted = true,
                '\\' | '_' | '*' => literal = true,
                '[' => {
                    bracket = true;
                    inside.clear();
                }
                ';' => break,
                '$' | '€' | '£' | '¥' => symbol.push(ch),
                _ => bare.push(ch.to_ascii_lowercase()),
            }
        }
    }
    if bare.is_empty() || bare.contains("general") || bare == "@" {
        return general(number);
    }
    if bare.contains(['y', 'd', 'h', 's']) || bare.contains('m') {
        return date_time(number, &bare, elapsed, from_1904).unwrap_or_else(|| general(number));
    }
    if !bare.contains(['0', '#']) {
        return general(number);
    }
    let percent = bare.contains('%');
    let value = if percent { number * 100. } else { number };
    let decimals = bare
        .split_once('.')
        .map_or(0, |(_, after)| {
            after.chars().take_while(|c| matches!(c, '0' | '#')).count()
        })
        .min(10);
    if bare.contains("e+") {
        return format!("{value:.decimals$e}").replace('e', "E");
    }
    let mut shown = format!("{:.decimals$}", value.abs());
    if bare.contains("#,#") || bare.contains("0,0") || bare.contains("#,0") {
        let (whole, rest) = shown.split_at(shown.find('.').unwrap_or(shown.len()));
        let mut grouped = String::new();
        for (at, digit) in whole.chars().enumerate() {
            if at > 0 && (whole.len() - at) % 3 == 0 {
                grouped.push(',');
            }
            grouped.push(digit);
        }
        shown = grouped + rest;
    }
    let sign = if value < 0. && shown.bytes().any(|b| matches!(b, b'1'..=b'9')) {
        "-"
    } else {
        ""
    };
    let percent = if percent { "%" } else { "" };
    format!("{sign}{symbol}{shown}{percent}")
}

/// Excel's General: up to ten significant digits.
fn general(number: f64) -> String {
    if number == 0. {
        return "0".into();
    }
    let size = number.abs();
    if number.fract() == 0. && size < 1e11 {
        return format!("{number:.0}");
    }
    if !(1e-9..1e11).contains(&size) {
        let text = format!("{number:.5e}");
        let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
        return format!("{mantissa}E{exponent}");
    }
    let whole = size.log10().floor().max(0.) as usize + 1;
    let decimals = 10usize.saturating_sub(whole);
    let text = format!("{number:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').into()
    } else {
        text
    }
}

/// A serial day number as a date, a time or both, written the ISO way.
fn date_time(number: f64, code: &str, elapsed: bool, from_1904: bool) -> Option<String> {
    if !(0.0..3_000_000.).contains(&number) {
        return None;
    }
    let total = (number * 86_400.).round() as i64;
    let (mut days, seconds) = (total / 86_400, total % 86_400);
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let has_time = code.contains(['h', 's']);
    let has_date = code.contains(['y', 'd']) || (!has_time && code.contains('m'));
    let time = if elapsed {
        format!("{}:{minute:02}", total / 3600)
    } else if code.contains('h') {
        format!("{hour:02}:{minute:02}")
    } else {
        format!("{minute:02}")
    };
    let time = if code.contains('s') {
        format!("{time}:{second:02}")
    } else {
        time
    };
    if !has_date {
        return Some(time);
    }
    let epoch = if from_1904 {
        time::Date::from_calendar_date(1904, time::Month::January, 1)
    } else {
        // Excel counts a 29 February 1900 that never was.
        if days < 60 {
            days += 1;
        }
        time::Date::from_calendar_date(1899, time::Month::December, 30)
    };
    let date = epoch.ok()?.checked_add(time::Duration::days(days))?;
    let date = format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    );
    Some(if has_time {
        format!("{date} {time}")
    } else {
        date
    })
}

/// The text of an OpenDocument cell is the text as shown, so no formats are read.
fn open_document(xml: &[u8], budget: &mut Budget) -> Result<Vec<Sheet>, String> {
    let mut sheets: Vec<Sheet> = Vec::new();
    let mut hidden = HashSet::new();
    let mut style = String::new();
    let (mut current, mut shown): (Option<Sheet>, bool) = (None, true);
    // The row being read: its cells as (column, repeats, text).
    let mut cells: Vec<(usize, usize, SharedString)> = Vec::new();
    // Hidden tables count too.
    let mut tables = 0;
    let (mut row, mut row_repeats, mut column) = (0usize, 1usize, 0usize);
    let (mut repeats, mut text, mut paragraphs) = (1usize, String::new(), 0usize);
    let (mut reading, mut note) = (false, 0usize);
    let count = |value: Option<std::borrow::Cow<str>>| {
        value
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(1)
            .max(1)
    };
    let walked = walk(xml, |node| {
        match node {
            Node::Open(tag) => match tag.name() {
                "style" if tag.attr("family").as_deref() == Some("table") => {
                    style = tag.attr("name").unwrap_or_default().into_owned();
                }
                "table-properties" if tag.attr("display").as_deref() == Some("false") => {
                    hidden.insert(style.clone());
                }
                "table" => {
                    shown = !tag
                        .attr("style-name")
                        .is_some_and(|name| hidden.contains(&*name));
                    tables += 1;
                    if tables > SHEETS {
                        return Err(
                            "This workbook has no sheets or too many sheets to preview.".into()
                        );
                    }
                    // The rows of a hidden table are not read.
                    current = shown.then(|| Sheet {
                        name: rich_data::title(&tag.attr("name").unwrap_or_default()),
                        table: empty_table(),
                        cut: false,
                    });
                    row = 0;
                }
                "table-row" => {
                    row_repeats = count(tag.attr("number-rows-repeated"));
                    column = 0;
                    cells.clear();
                }
                "table-cell" | "covered-table-cell" => {
                    repeats = count(tag.attr("number-columns-repeated"));
                    text.clear();
                    paragraphs = 0;
                }
                "annotation" => note += 1,
                "p" | "h" if note == 0 => {
                    if paragraphs > 0 {
                        text.push('\n');
                    }
                    paragraphs += 1;
                    reading = true;
                }
                "s" if reading && note == 0 => {
                    let spaces = count(tag.attr("c")).min(FIELD_CHARS);
                    if text.len() <= FIELD_CHARS * 4 {
                        text.extend(std::iter::repeat_n(' ', spaces));
                    }
                }
                "tab" if reading && note == 0 => text.push('\t'),
                "line-break" if reading && note == 0 => text.push('\n'),
                _ => {}
            },
            Node::Close(name) => match name {
                "annotation" => note = note.saturating_sub(1),
                "p" | "h" if note == 0 => reading = false,
                "table-cell" | "covered-table-cell" => {
                    if let Some(sheet) = &mut current
                        && !text.is_empty()
                    {
                        if row >= TABLE_ROWS || column >= COLUMNS || budget.spent {
                            sheet.table.limited = true;
                        } else {
                            let kept = budget.keep(&text, &mut sheet.table.limited);
                            cells.push((column, repeats, kept));
                        }
                    }
                    column = column.saturating_add(repeats);
                }
                "table-row" => {
                    if let Some(sheet) = &mut current
                        && !cells.is_empty()
                    {
                        // A file may repeat a row a billion times: only what fits is made.
                        let end = row.saturating_add(row_repeats);
                        sheet.table.limited |= end > TABLE_ROWS;
                        for at in row..end.min(TABLE_ROWS) {
                            if budget.spent {
                                sheet.table.limited = true;
                                break;
                            }
                            for (column, repeats, text) in &cells {
                                let last = column.saturating_add(*repeats);
                                sheet.table.limited |= last > COLUMNS;
                                for column in *column..last.min(COLUMNS) {
                                    put(&mut sheet.table, (at, column), text, budget);
                                }
                            }
                        }
                    }
                    row = row.saturating_add(row_repeats);
                }
                "table" => {
                    sheets.extend(current.take());
                }
                _ => {}
            },
            Node::Text(part) => {
                if reading && note == 0 && text.len() <= FIELD_CHARS * 4 {
                    text.push_str(part);
                }
            }
        }
        Ok(())
    });
    let Err(why) = walked else { return Ok(sheets) };
    if !is_limit(&why) {
        return Err(why);
    }
    sheets.extend(current);
    if let Some(sheet) = sheets.last_mut() {
        (sheet.cut, sheet.table.limited) = (true, true);
    }
    unless_nothing_was_read(sheets, Some(why))
}

/// The cells of the rectangle between `a` and `b` as tab-separated lines,
/// without the empty rows and columns past what the sheet uses.
pub(super) fn copied(table: &Table, a: At, b: At) -> Result<String, &'static str> {
    let (top, left) = (a.0.min(b.0), a.1.min(b.1));
    let bottom =
        a.0.max(b.0)
            .min(table.rows.len().saturating_sub(1))
            .max(top);
    let right = a.1.max(b.1).min(table.columns.saturating_sub(1)).max(left);
    if (bottom - top + 1).saturating_mul(right - left + 1) > COPY_CELLS {
        return Err("Select fewer than 200,000 cells to copy.");
    }
    let cell = |row: usize, column: usize| {
        let text = table
            .rows
            .get(row)
            .and_then(|row| row.get(column))
            .map_or("", |text| &text[..]);
        if text.contains(['\t', '\n', '"']) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text.to_string()
        }
    };
    Ok((top..=bottom)
        .map(|row| {
            (left..=right)
                .map(|column| cell(row, column))
                .collect::<Vec<_>>()
                .join("\t")
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

impl PreviewView {
    /// The sheet on show of a workbook.
    fn open_sheet(&self) -> Option<&Sheet> {
        match &self.content {
            Content::Sheets(book) => book.sheets.get(self.sheet),
            _ => None,
        }
    }

    pub(super) fn copy_cells(&mut self, cx: &mut Context<Self>) {
        let (Some(sheet), Some((a, b))) = (self.open_sheet(), self.selection) else {
            return;
        };
        match copied(&sheet.table, a, b) {
            Ok(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            Err(why) => self.status = Some(why.into()),
        }
        cx.notify();
    }

    fn select_all_cells(&mut self, cx: &mut Context<Self>) {
        if let Some(sheet) = self.open_sheet()
            && !sheet.table.rows.is_empty()
        {
            let last = (sheet.table.rows.len() - 1, sheet.table.columns - 1);
            self.selection = Some(((0, 0), last));
            cx.notify();
        }
    }

    fn select_cell(&mut self, at: At, extend: bool, cx: &mut Context<Self>) {
        let from = match self.selection {
            Some((from, _)) if extend => from,
            _ => at,
        };
        if self.selection != Some((from, at)) {
            self.selection = Some((from, at));
            cx.notify();
        }
    }

    pub(super) fn render_sheets(
        &self,
        book: &Book,
        palette: Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(sheet) = book.sheets.get(self.sheet) else {
            return centered("This workbook has no visible sheets.", palette);
        };
        let border = cx.theme().border;
        let tabs = h_flex()
            .id("preview-sheet-tabs")
            .flex_none()
            .gap_1()
            .px_3()
            .py_1()
            .overflow_x_scroll()
            .on_scroll(scrolls_sideways)
            .children(book.sheets.iter().enumerate().map(|(ix, sheet)| {
                Button::new(("preview-sheet", ix))
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .selected(ix == self.sheet)
                    .label(sheet.name.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sheet = ix;
                        this.selection = None;
                        this.status = None;
                        cx.notify();
                    }))
            }));
        let columns = sheet.table.columns;
        let grid = if sheet.table.rows.is_empty() {
            let why = if sheet.cut {
                "This sheet was not read."
            } else {
                "This sheet is empty."
            };
            centered(why, palette)
        } else {
            let header = h_flex()
                .flex_none()
                .border_b_1()
                .border_color(border)
                .bg(palette.surface)
                .font_medium()
                .child(rich_data::number(String::new(), palette))
                .children((0..columns).map(|at| rich_data::cell(column_name(at), border)));
            let rows = uniform_list(
                "preview-sheet-rows",
                sheet.table.rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    this.sheet_rows(range, cx)
                }),
            )
            .flex_1()
            .min_h_0();
            let focus = self.focus.clone();
            div()
                .id("preview-table-scroll")
                .when_some(focus, |this, focus| this.track_focus(&focus))
                .flex_1()
                .min_h_0()
                .overflow_x_scroll()
                .on_scroll(scrolls_sideways)
                .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, _, cx| {
                    let keys = &event.keystroke;
                    if keys.modifiers.secondary(cx) && keys.key == "c" {
                        this.copy_cells(cx);
                        cx.stop_propagation();
                    } else if keys.modifiers.secondary(cx) && keys.key == "a" {
                        this.select_all_cells(cx);
                        cx.stop_propagation();
                    }
                }))
                // The Edit menu's own rows.
                .on_action(
                    cx.listener(|this, _: &gpui_kit::component::input::Copy, _, cx| {
                        this.copy_cells(cx)
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &gpui_kit::component::input::SelectAll, _, cx| {
                        this.select_all_cells(cx)
                    }),
                )
                .child(
                    v_flex()
                        .h_full()
                        .min_w(px(NUMBER_W + CELL_W * columns as f32))
                        .child(header)
                        .child(rows),
                )
                .into_any_element()
        };
        v_flex()
            .id("preview-sheets")
            .test_support()
            .size_full()
            .text_xs()
            .child(tabs)
            .when(sheet.cut, |this| {
                this.child(
                    div()
                        .flex_none()
                        .px_3()
                        .text_color(palette.warning)
                        .child("Cut: this workbook is larger than the preview reads."),
                )
            })
            .when(sheet.table.limited && !sheet.cut, |this| {
                this.child(rich_data::limited_note(palette))
            })
            .child(v_flex().flex_1().min_h_0().font_family(mono).child(grid))
            .into_any_element()
    }

    fn sheet_rows(
        &self,
        range: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui_kit::Div> {
        let Some(sheet) = self.open_sheet() else {
            return Vec::new();
        };
        let (palette, border) = (crate::theme::palette(cx), cx.theme().border);
        let chosen = self
            .selection
            .map(|(a, b)| (a.0.min(b.0)..=a.0.max(b.0), a.1.min(b.1)..=a.1.max(b.1)));
        let columns = sheet.table.columns;
        range
            .filter_map(|row| Some((row, sheet.table.rows.get(row)?)))
            .map(|(row, cells)| {
                h_flex()
                    .border_b_1()
                    .border_color(border)
                    .child(rich_data::number((row + 1).to_string(), palette))
                    .children((0..columns).map(|column| {
                        let text = cells.get(column).map_or("", |text| &text[..]);
                        let shown = text.replace('\n', "↵").replace('\t', "⇥");
                        let selected = chosen.as_ref().is_some_and(|(rows, columns)| {
                            rows.contains(&row) && columns.contains(&column)
                        });
                        let at = (row, column);
                        rich_data::cell(shown, border)
                            .id(("preview-cell", row * COLUMNS + column))
                            .aria_label(format!("{}{}: {text}", column_name(column), row + 1))
                            .test_support()
                            .when(selected, |cell| cell.bg(palette.inset))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                    this.select_cell(at, event.modifiers.shift, cx);
                                    if let Some(focus) = &this.focus {
                                        window.focus(focus, cx);
                                    }
                                }),
                            )
                            .on_mouse_move(cx.listener(
                                move |this, event: &MouseMoveEvent, _, cx| {
                                    if event.pressed_button == Some(MouseButton::Left) {
                                        this.select_cell(at, true, cx);
                                    }
                                },
                            ))
                    }))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::package::zipped;
    use super::*;
    use std::io::Cursor;

    pub(super) fn xlsx() -> Vec<u8> {
        zipped(&[
            (
                "xl/workbook.xml",
                br#"<workbook xmlns:r="r"><sheets><sheet name="Sales" sheetId="1" r:id="a"/><sheet name="Secret" sheetId="2" state="hidden" r:id="b"/><sheet name="Empty" sheetId="3" r:id="c"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                br#"<Relationships><Relationship Id="a" Target="worksheets/sheet1.xml"/><Relationship Id="b" Target="worksheets/sheet1.xml"/><Relationship Id="c" Target="/xl/worksheets/sheet3.xml"/><Relationship Id="s" Target="sharedStrings.xml"/><Relationship Id="t" Target="styles.xml"/></Relationships>"#,
            ),
            (
                "xl/sharedStrings.xml",
                br#"<sst><si><t>Name</t></si><si><r><t>A &amp; </t></r><r><t>B</t></r><rPh><t>no</t></rPh></si></sst>"#,
            ),
            (
                "xl/styles.xml",
                br##"<styleSheet><numFmts><numFmt numFmtId="164" formatCode="&quot;x&quot; [$&#8364;-407]#,##0.00"/></numFmts><cellStyleXfs><xf numFmtId="9"/></cellStyleXfs><cellXfs><xf numFmtId="0"/><xf numFmtId="14"/><xf numFmtId="10"/><xf numFmtId="164"/></cellXfs></styleSheet>"##,
            ),
            (
                "xl/worksheets/sheet1.xml",
                br#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1" t="s"><v>1</v></c></row><row r="3"><c r="A3" s="1"><v>45000</v></c><c r="B3" s="2"><v>0.125</v></c><c r="C3" s="3"><v>-1234567.5</v></c><c r="D3"><f>B3*2</f><v>0.30000000000000004</v></c><c r="E3" t="b"><v>1</v></c><c r="F3" t="inlineStr"><is><t>line
two</t></is></c></row></sheetData></worksheet>"#,
            ),
            ("xl/worksheets/sheet3.xml", b"<worksheet><sheetData/></worksheet>"),
        ])
    }

    #[test]
    fn an_excel_workbook_shows_its_values_as_formatted() {
        let book = load(Cursor::new(xlsx()), false).unwrap();
        let names: Vec<_> = book.sheets.iter().map(|sheet| &sheet.name[..]).collect();
        assert_eq!(names, ["Sales", "Empty"]);
        let table = &book.sheets[0].table;
        assert_eq!(table.columns, 6);
        assert_eq!(table.rows[0], ["Name", "", "A & B"]);
        assert!(table.rows[1].is_empty());
        assert_eq!(
            table.rows[2],
            [
                "2023-03-15",
                "12.50%",
                "-€1,234,567.50",
                "0.3",
                "TRUE",
                "line\ntwo"
            ]
        );
        assert!(!table.limited);
        assert!(book.sheets[1].table.rows.is_empty());
        assert_eq!(
            copied(table, (2, 5), (2, 4)).unwrap(),
            "TRUE\t\"line\ntwo\""
        );
        // What is past the used cells is not copied.
        assert_eq!(
            copied(table, (0, 2), (999, 2)).unwrap(),
            "A & B\n\n-€1,234,567.50"
        );
    }

    #[gpui_kit::test]
    fn chosen_cells_are_shown_and_copied(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{AppContext as _, test::TestWindowExt as _};
        cx.update(gpui_kit::init);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("book.xlsx");
        std::fs::write(&path, xlsx()).unwrap();
        let (root, file) = (folder.path().to_path_buf(), path.clone());
        let window = cx.add_window(|window, cx| PreviewView::new(root, Some(file), window, cx));
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            // A1.
            window.click(
                gpui_kit::ElementId::NamedInteger("preview-cell".into(), 0),
                cx,
            );
            window.render_frame(cx);
            window.press("cmd-c", cx);
        })
        .unwrap();
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("Name".to_string())
        );
        window
            .update(cx, |view, _, cx| {
                view.select_cell((0, 2), true, cx);
                view.copy_cells(cx);
            })
            .unwrap();
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("Name\t\tA & B".to_string())
        );
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(
                gpui_kit::ElementId::NamedInteger("preview-sheet".into(), 1),
                cx,
            );
            window.render_frame(cx);
            let first = gpui_kit::ElementId::NamedInteger("preview-cell".into(), 0);
            assert!(
                window.try_find(first).is_none(),
                "the empty sheet has no cells"
            );
        })
        .unwrap();
        window
            .update(cx, |view, _, _| {
                assert_eq!((view.sheet, view.selection), (1, None))
            })
            .unwrap();
    }

    #[test]
    fn numbers_follow_the_common_formats() {
        for (number, code, shown) in [
            (1234.5, "#,##0", "1,234"),
            (1235.5, "#,##0", "1,236"),
            (-0.001, "0.00", "0.00"),
            (0.5, "0%", "50%"),
            (12345.678, "0.00E+00", "1.23E4"),
            (3.0, "General", "3"),
            (1.5e14, "General", "1.5E14"),
            (1.0 / 3.0, "General", "0.333333333"),
            (45000.75, "yyyy-mm-dd h:mm", "2023-03-15 18:00"),
            (1.5, "[h]:mm:ss", "36:00:00"),
            (0.5, "h:mm", "12:00"),
            (1.0, "d-mmm-yy", "1900-01-01"),
            (-1.0, "yyyy-mm-dd", "-1"),
            (7.0, "@", "7"),
        ] {
            assert_eq!(format_number(number, code, false), shown, "{number} {code}");
        }
        assert_eq!(format_number(0.0, "yyyy-mm-dd", true), "1904-01-01");
        assert_eq!(column_name(0), "A");
        assert_eq!(column_name(27), "AB");
        assert_eq!(reference("AB12"), Some((11, 27)));
        assert_eq!(reference("12"), None);
    }

    #[test]
    fn an_open_document_workbook_shows_its_text_and_bounds_its_repeats() {
        let content = br#"<o:document-content xmlns:o="o" xmlns:table="t" xmlns:text="x" xmlns:style="s"><o:automatic-styles><style:style style:name="gone" style:family="table"><style:table-properties table:display="false"/></style:style></o:automatic-styles><o:body><o:spreadsheet><table:table table:name="One"><table:table-row><table:table-cell><text:p>a<text:s text:c="2"/>b</text:p><text:p>c</text:p><o:annotation><text:p>note</text:p></o:annotation></table:table-cell><table:table-cell table:number-columns-repeated="2"/><table:table-cell table:number-columns-repeated="2000000000"><text:p>r</text:p></table:table-cell></table:table-row><table:table-row table:number-rows-repeated="1048576"><table:table-cell/></table:table-row></table:table><table:table table:name="Two" table:style-name="gone"/><table:table table:name="Many"><table:table-row table:number-rows-repeated="4000000000"><table:table-cell><text:p>z</text:p></table:table-cell></table:table-row></table:table></o:spreadsheet></o:body></o:document-content>"#;
        let book = load(Cursor::new(zipped(&[("content.xml", content)])), true).unwrap();
        let names: Vec<_> = book.sheets.iter().map(|sheet| &sheet.name[..]).collect();
        assert_eq!(names, ["One", "Many"]);
        let one = &book.sheets[0].table;
        assert_eq!(one.rows.len(), 1);
        assert_eq!(one.rows[0][..4], ["a  b\nc", "", "", "r"]);
        assert_eq!((one.columns, one.limited), (COLUMNS, true));
        let many = &book.sheets[1].table;
        assert_eq!((many.rows.len(), many.limited), (TABLE_ROWS, true));
    }

    #[test]
    fn a_damaged_or_hostile_workbook_says_why() {
        let file = xlsx();
        assert!(load(Cursor::new(&file[..file.len() / 2]), false).is_err());
        assert!(load(Cursor::new(&b"not a zip"[..]), false).is_err());
        let bomb = br#"<!DOCTYPE a [<!ENTITY b "bbbbbbbbbb">]><o>&b;</o>"#;
        let ods = zipped(&[("content.xml", bomb)]);
        assert!(load(Cursor::new(ods), true).unwrap_err().contains("XML"));
        // A cell that points past the shared strings.
        let lying = zipped(&[
            (
                "xl/workbook.xml",
                br#"<w xmlns:r="r"><sheet name="s" r:id="a"/></w>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                br#"<R><Relationship Id="a" Target="s.xml"/></R>"#,
            ),
            (
                "xl/s.xml",
                br#"<w><row r="4000000000"><c r="ZZZZ1" t="s"><v>9</v></c></row></w>"#,
            ),
        ]);
        let book = load(Cursor::new(lying), false).unwrap();
        let table = &book.sheets[0].table;
        assert_eq!((table.rows.len(), table.limited), (0, true));
    }

    /// A workbook of one sheet with `cells` in its first row, and the shared string `hi`.
    fn one_sheet(cells: &str) -> Vec<u8> {
        let sheet = format!("<w><row>{cells}</row></w>");
        zipped(&[
            (
                "xl/workbook.xml",
                br#"<w xmlns:r="r"><sheet name="s" r:id="a"/></w>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                br#"<R><Relationship Id="a" Target="s.xml"/><Relationship Id="s" Target="sharedStrings.xml"/></R>"#,
            ),
            ("xl/sharedStrings.xml", b"<sst><si><t>hi</t></si></sst>"),
            ("xl/s.xml", sheet.as_bytes()),
        ])
    }

    /// A workbook whose sheets hold one number each, padded to `sizes` bytes.
    fn padded(sizes: &[usize]) -> Vec<u8> {
        let mut workbook = String::from(r#"<w xmlns:r="r">"#);
        let mut relations = String::from("<R>");
        let mut sheets = Vec::new();
        for (at, size) in sizes.iter().enumerate() {
            workbook += &format!(r#"<sheet name="{at}" r:id="{at}"/>"#);
            relations += &format!(r#"<Relationship Id="{at}" Target="{at}.xml"/>"#);
            let sheet = format!(
                r#"<w><row><c r="A1"><v>{at}</v></c></row>{}</w>"#,
                " ".repeat(*size)
            );
            sheets.push((format!("xl/{at}.xml"), sheet));
        }
        workbook += "</w>";
        relations += "</R>";
        let mut parts = vec![
            ("xl/workbook.xml", workbook.as_bytes()),
            ("xl/_rels/workbook.xml.rels", relations.as_bytes()),
        ];
        parts.extend(sheets.iter().map(|(name, xml)| (&name[..], xml.as_bytes())));
        zipped(&parts)
    }

    #[test]
    fn large_sheets_are_read_and_a_limit_keeps_what_was_read() {
        const MB: usize = 1024 * 1024;
        let read = |sizes: &[usize]| load(Cursor::new(padded(sizes)), false);
        // One part over 16 MB, and over 64 MB in all.
        let book = read(&[17 * MB, 14 * MB, 14 * MB, 14 * MB, 14 * MB]).unwrap();
        assert!(
            book.sheets
                .iter()
                .all(|sheet| !sheet.cut && sheet.table.rows.len() == 1)
        );
        // One sheet over the limit of a part: the others are kept.
        let book = read(&[10, 65 * MB, 10]).unwrap();
        let cut: Vec<_> = book.sheets.iter().map(|sheet| sheet.cut).collect();
        assert_eq!(cut, [false, true, false]);
        assert!(book.sheets[1].table.rows.is_empty() && book.sheets[1].table.limited);
        assert_eq!(book.sheets[2].table.rows[0], ["2"]);
        // Nothing to keep says why.
        assert!(read(&[65 * MB]).is_err());
    }

    #[test]
    fn an_odd_cell_is_empty_and_keeps_the_workbook() {
        let file = one_sheet(
            r#"<c r="A1" t="s"/><c r="B1" s="9" t="s"><v>9</v></c><c r="C1" t="s"><v>x</v></c><c r="D1" t="s"><v>0</v></c>"#,
        );
        let book = load(Cursor::new(file), false).unwrap();
        assert_eq!(book.sheets[0].table.rows[0], ["", "", "", "hi"]);
    }

    #[test]
    fn repeated_text_is_shared_and_the_text_of_a_workbook_has_a_budget() {
        let text = "é".repeat(FIELD_CHARS);
        let table = format!(
            r#"<table:table table:name="{}"><table:table-row table:number-rows-repeated="4000000000"><table:table-cell table:number-columns-repeated="64"><text:p>{text}</text:p></table:table-cell></table:table-row></table:table>"#,
            "n".repeat(100_000)
        );
        let content = format!(
            r#"<o xmlns:table="t" xmlns:text="x">{}</o>"#,
            table.repeat(64)
        );
        let begun = std::time::Instant::now();
        let book = load(
            Cursor::new(zipped(&[("content.xml", content.as_bytes())])),
            true,
        )
        .unwrap();
        assert!(begun.elapsed() < std::time::Duration::from_secs(20));
        let rows = &book.sheets[0].table.rows;
        assert_eq!(rows[0][0].as_ptr(), rows[4999][63].as_ptr());
        assert_eq!(book.sheets[0].name.chars().count(), 101);
        let last = &book.sheets[63].table;
        assert_eq!((last.rows.len(), last.limited), (0, true));

        let mut budget = Budget {
            bytes: 10,
            ..Budget::new()
        };
        let mut limited = false;
        assert_eq!(&budget.keep("four", &mut limited)[..], "four");
        assert_eq!(&budget.keep("more than left", &mut limited)[..], "");
        assert!(limited && budget.spent);
    }

    #[test]
    fn hidden_tables_are_not_read_and_are_counted() {
        let ods = |tables: usize| {
            let hidden = r#"<table:table table:style-name="gone"><table:table-row table:number-rows-repeated="4000000000"><table:table-cell table:number-columns-repeated="64"><text:p>x</text:p></table:table-cell></table:table-row></table:table>"#;
            let content = format!(
                r#"<o xmlns:table="t" xmlns:text="x" xmlns:style="s"><style:style style:name="gone" style:family="table"><style:table-properties table:display="false"/></style:style><table:table table:name="shown"/>{}</o>"#,
                hidden.repeat(tables)
            );
            load(
                Cursor::new(zipped(&[("content.xml", content.as_bytes())])),
                true,
            )
        };
        assert_eq!(ods(SHEETS - 1).unwrap().sheets.len(), 1);
        assert!(ods(SHEETS).unwrap_err().contains("too many sheets"));
    }
}
