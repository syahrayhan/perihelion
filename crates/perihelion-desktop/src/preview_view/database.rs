//! SQLite databases: the tables with their row counts, then rows a page at a
//! time. The file is read into memory and opened from there, read-only, so
//! nothing is written beside it, and its views, triggers and virtual tables
//! never run.

use std::io::Read;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, base::TestSupportExt as _, div,
    prelude::FluentBuilder as _, px,
};
use rusqlite::{Connection, config::DbConfig, limits::Limit, types::ValueRef};

use super::rich_data::{self, CELL_W, NUMBER_W, printable};
use super::{Content, Palette, PreviewView, centered};
use crate::motion::Button;
use crate::workspace::scrolls_sideways;

/// What a SQLite file starts with.
pub(super) const MAGIC: &[u8] = b"SQLite format 3\0";
/// T3 Code's limits.
const FILE_CAP: u64 = 50 * 1024 * 1024;
const TABLES: usize = 100;
const COLUMNS: usize = 50;
const PAGE: u64 = 50;
/// How long reading one page, or counting every table, may take.
const TIME: Duration = Duration::from_secs(3);
const TOO_SLOW: &str = "This database took too long to read.";
const UNREADABLE: &str = "Could not read this database.";

type Deadline = Arc<Mutex<Instant>>;

#[derive(Clone, Debug)]
pub(super) struct Database {
    connection: Arc<Mutex<Connection>>,
    deadline: Deadline,
    /// Each table with its row count, unknown when counting took too long.
    pub tables: Vec<(String, Option<u64>)>,
    /// The table and page on show.
    pub table: usize,
    pub page: u64,
    pub rows: Result<Rows, &'static str>,
    /// Its newest writes are in a log beside the file, which is not read.
    logged: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Rows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

pub(super) fn load(file: impl Read) -> Result<Database, String> {
    let mut bytes = Vec::new();
    file.take(FILE_CAP + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > FILE_CAP {
        return Err("This file is too large to preview.".into());
    }
    // A database in write-ahead mode cannot be opened from memory as it is.
    let logged = bytes.get(18..20) == Some(&[2, 2]);
    if logged {
        bytes[18..20].copy_from_slice(&[1, 1]);
    }
    let deadline: Deadline = Arc::new(Mutex::new(Instant::now() + TIME));
    let connection = open(&bytes, &deadline).map_err(|_| UNREADABLE)?;
    let names = tables(&connection).map_err(|_| UNREADABLE)?;
    if names.len() > TABLES {
        return Err("Database previews are limited to 100 tables.".into());
    }
    let tables = names
        .into_iter()
        .map(|name| {
            // Once the time is up, the rest go uncounted.
            let count = connection
                .query_row(
                    &format!("SELECT count(*) FROM {}", quote(&name)),
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .ok()
                .and_then(|count| u64::try_from(count).ok());
            (name, count)
        })
        .collect();
    let mut database = Database {
        connection: Arc::new(Mutex::new(connection)),
        deadline,
        tables,
        table: 0,
        page: 0,
        rows: Ok(Rows::default()),
        logged,
    };
    database.rows = database.read(0, 0);
    Ok(database)
}

fn open(bytes: &[u8], deadline: &Deadline) -> rusqlite::Result<Connection> {
    let mut connection = Connection::open_in_memory()?;
    // Before the file's schema is read.
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)?;
    connection.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    // No value larger than the largest file, whatever a computed column says.
    connection.set_limit(Limit::SQLITE_LIMIT_LENGTH, FILE_CAP as i32)?;
    let until = deadline.clone();
    connection.progress_handler(
        1000,
        Some(move || Instant::now() > *until.lock().unwrap_or_else(PoisonError::into_inner)),
    )?;
    connection.deserialize_read_exact("main", bytes, bytes.len(), true)?;
    connection.execute_batch("PRAGMA query_only = ON")?;
    Ok(connection)
}

/// The ordinary tables, by SQLite's own account of what each is.
fn tables(connection: &Connection) -> rusqlite::Result<Vec<String>> {
    connection
        .prepare(
            "SELECT name FROM pragma_table_list
             WHERE schema = 'main' AND type IN ('table', 'shadow')
               AND substr(name, 1, 7) != 'sqlite_'
             ORDER BY name LIMIT 101",
        )?
        .query_map([], |row| row.get(0))?
        .collect()
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn shown(text: &[u8]) -> String {
    String::from_utf8_lossy(text)
        .chars()
        .map(|ch| match ch {
            '\n' | '\r' => '↵',
            '\t' => '⇥',
            _ => printable(ch),
        })
        .collect()
}

impl Database {
    /// Page `page` of the table at `table`.
    pub(super) fn read(&self, table: usize, page: u64) -> Result<Rows, &'static str> {
        let Some((name, _)) = self.tables.get(table) else {
            return Ok(Rows::default());
        };
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *self.deadline.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now() + TIME;
        rows(&connection, name, page).map_err(|error| match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::OperationInterrupted) => TOO_SLOW,
            _ => UNREADABLE,
        })
    }
}

fn rows(connection: &Connection, table: &str, page: u64) -> rusqlite::Result<Rows> {
    let columns: Vec<String> = connection
        .prepare("SELECT name FROM pragma_table_xinfo(?1) WHERE hidden != 1 LIMIT 50")?
        .query_map([table], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let fields: Vec<String> = columns
        .iter()
        .map(|name| {
            let field = quote(name);
            format!(
                "CASE typeof({field}) WHEN 'blob' THEN length({field}) \
                 WHEN 'null' THEN NULL ELSE substr(CAST({field} AS TEXT), 1, 1024) END"
            )
        })
        .collect();
    let sql = format!(
        "SELECT {} FROM {} LIMIT {PAGE} OFFSET {}",
        fields.join(", "),
        quote(table),
        page.saturating_mul(PAGE)
    );
    let mut statement = connection.prepare(&sql)?;
    let rows = statement
        .query_map([], |row| {
            (0..columns.len().min(COLUMNS))
                .map(|at| {
                    Ok(match row.get_ref(at)? {
                        ValueRef::Null => "NULL".to_string(),
                        // Only a blob's length comes back as a number.
                        ValueRef::Integer(bytes) => format!("Blob, {bytes} bytes"),
                        ValueRef::Real(number) => number.to_string(),
                        ValueRef::Text(text) | ValueRef::Blob(text) => shown(text),
                    })
                })
                .collect()
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Rows {
        columns: columns.iter().map(|name| shown(name.as_bytes())).collect(),
        rows,
    })
}

impl PreviewView {
    /// Shows page `page` of the table at `table`, read off the UI thread.
    fn show_rows(&mut self, table: usize, page: u64, cx: &mut Context<Self>) {
        let Content::Database(database) = &self.content else {
            return;
        };
        let database = database.clone();
        let revision = self.revision;
        self._load_task = cx.spawn(async move |this, cx| {
            let rows = cx
                .background_spawn(async move { database.read(table, page) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision == revision
                    && let Content::Database(database) = &mut this.content
                {
                    (database.table, database.page, database.rows) = (table, page, rows);
                    cx.notify();
                }
            });
        });
    }

    pub(super) fn render_database(
        &self,
        database: &Database,
        palette: Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((_, count)) = database.tables.get(database.table) else {
            return centered("This database has no readable tables.", palette);
        };
        let (table, page, count) = (database.table, database.page, *count);
        let picker = h_flex()
            .id("preview-database-tables")
            .flex_none()
            .gap_1()
            .px_3()
            .py_1()
            .overflow_x_scroll()
            .on_scroll(scrolls_sideways)
            .children(
                database
                    .tables
                    .iter()
                    .enumerate()
                    .map(|(ix, (name, count))| {
                        let label = match count {
                            Some(count) => format!("{name} ({count} rows)"),
                            None => name.clone(),
                        };
                        Button::new(("preview-database-table", ix))
                            .ghost()
                            .xsmall()
                            .flex_none()
                            .selected(ix == table)
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| this.show_rows(ix, 0, cx)))
                    }),
            );
        let on_page = database.rows.as_ref().map_or(0, |rows| rows.rows.len()) as u64;
        let first = page * PAGE;
        let range = match count {
            Some(0) => "0 rows".to_string(),
            Some(count) => format!("{}–{} of {count}", first + 1, first + on_page),
            None => format!("From row {}", first + 1),
        };
        let more = count.map_or(on_page == PAGE, |count| first + PAGE < count);
        let pager = h_flex()
            .flex_none()
            .gap_2()
            .px_3()
            .py_1()
            .child(
                Button::new("preview-database-previous")
                    .ghost()
                    .xsmall()
                    .label("Previous rows")
                    .disabled(page == 0)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_rows(table, page.saturating_sub(1), cx)
                    })),
            )
            .child(div().child(range))
            .child(
                Button::new("preview-database-next")
                    .ghost()
                    .xsmall()
                    .label("Next rows")
                    .disabled(!more)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.show_rows(table, page + 1, cx)),
                    ),
            );
        let border = cx.theme().border;
        let grid = match &database.rows {
            Err(why) => centered(why, palette),
            Ok(rows) => {
                let width = NUMBER_W + CELL_W * rows.columns.len() as f32;
                let line = |number: String, cells: &[String]| {
                    h_flex()
                        .border_b_1()
                        .border_color(border)
                        .child(rich_data::number(number, palette))
                        .children(
                            cells
                                .iter()
                                .map(|text| rich_data::cell(text.clone(), border)),
                        )
                };
                v_flex()
                    .min_w(px(width))
                    .child(
                        line(String::new(), &rows.columns)
                            .bg(palette.surface)
                            .font_medium(),
                    )
                    .children(
                        rows.rows
                            .iter()
                            .enumerate()
                            .map(|(at, row)| line((first + at as u64 + 1).to_string(), row)),
                    )
                    .when(rows.rows.is_empty(), |this| {
                        this.child(div().p_3().child("This table is empty."))
                    })
                    .into_any_element()
            }
        };
        v_flex()
            .id("preview-database")
            .test_support()
            .size_full()
            .text_xs()
            .child(picker)
            .child(pager)
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .text_color(palette.text_secondary)
                    .child(
                        "Read-only. Up to 50 columns and 1,024 characters per cell. \
                         Blob contents are omitted.",
                    ),
            )
            .when(database.logged, |this| {
                this.child(
                    div()
                        .flex_none()
                        .px_3()
                        .text_color(palette.warning)
                        .child("Changes still in its write-ahead log are not shown."),
                )
            })
            .child(
                div()
                    .id("preview-database-rows")
                    .flex_1()
                    .min_h_0()
                    .font_family(mono)
                    .overflow_scroll()
                    .on_scroll(scrolls_sideways)
                    .child(grid),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database made by `sql`, as its file's bytes.
    fn file(sql: &str) -> Vec<u8> {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("made.db");
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        std::fs::read(path).unwrap()
    }

    #[test]
    fn tables_are_listed_and_read_page_by_page() {
        let database = load(
            &file(
                "CREATE TABLE b(n INTEGER, note TEXT, data BLOB, double AS (n * 2));
                 WITH RECURSIVE c(x) AS (VALUES(1) UNION ALL SELECT x + 1 FROM c WHERE x < 120)
                 INSERT INTO b(n, note, data) SELECT x, 'a' || char(10) || x, NULL FROM c;
                 UPDATE b SET data = x'000102' WHERE n = 1;
                 CREATE TABLE \"a \"\"quoted\"\"\"(x);
                 CREATE VIEW seen AS SELECT * FROM b;
                 CREATE VIRTUAL TABLE words USING fts5(word);",
            )[..],
        )
        .unwrap();
        let names: Vec<_> = database.tables.iter().map(|(name, _)| &name[..]).collect();
        assert!(names.starts_with(&["a \"quoted\"", "b"]), "{names:?}");
        assert!(
            !names.contains(&"seen") && !names.contains(&"words"),
            "{names:?}"
        );
        assert_eq!(database.tables[1].1, Some(120));
        assert_eq!(database.rows.as_ref().unwrap().rows.len(), 0);
        let first = database.read(1, 0).unwrap();
        assert_eq!(first.columns, ["n", "note", "data", "double"]);
        assert_eq!(first.rows.len(), 50);
        assert_eq!(first.rows[0], ["1", "a↵1", "Blob, 3 bytes", "2"]);
        assert_eq!(first.rows[1][2], "NULL");
        let last = database.read(1, 2).unwrap();
        assert_eq!(last.rows.len(), 20);
        assert_eq!(last.rows[0][0], "101");
    }

    #[test]
    fn a_long_query_is_ended_and_damage_says_why() {
        // Each row computes a value that takes a long time.
        let bytes = file(
            "CREATE TABLE t(n);
             WITH RECURSIVE c(x) AS (VALUES(1) UNION ALL SELECT x + 1 FROM c WHERE x < 20000)
             INSERT INTO t SELECT x FROM c;",
        );
        let database = load(&bytes[..]).unwrap();
        let until = database.deadline.clone();
        let connection = database.connection.lock().unwrap();
        *until.lock().unwrap() = Instant::now() - Duration::from_secs(1);
        let ended = connection.query_row("SELECT count(*) FROM t a, t b", [], |row| {
            row.get::<_, i64>(0)
        });
        assert_eq!(
            ended.unwrap_err().sqlite_error_code(),
            Some(rusqlite::ErrorCode::OperationInterrupted)
        );
        drop(connection);
        assert!(load(&bytes[..bytes.len() / 3]).is_err());
        assert!(load(&b"SQLite format 3\0 and then nothing"[..]).is_err());
        // A header that claims far more pages than there are.
        let mut lying = bytes.clone();
        lying[28..32].copy_from_slice(&u32::MAX.to_be_bytes());
        let _ = load(&lying[..]);
    }

    #[gpui_kit::test]
    fn a_db_file_that_is_no_database_stays_text(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{AppContext as _, test::TestWindowExt as _};
        cx.update(gpui_kit::init);
        let folder = tempfile::tempdir().unwrap();
        let (text, real) = (
            folder.path().join("notes.db"),
            folder.path().join("real.db"),
        );
        std::fs::write(&text, "just words").unwrap();
        std::fs::write(
            &real,
            file("CREATE TABLE a(x); CREATE TABLE b(x); INSERT INTO b VALUES(7)"),
        )
        .unwrap();
        let (root, first) = (folder.path().to_path_buf(), text.clone());
        let window = cx.add_window(|window, cx| PreviewView::new(root, Some(first), window, cx));
        cx.run_until_parked();
        window
            .update(cx, |view, _, cx| {
                assert!(matches!(view.content, Content::Code(_)));
                view.open_file(real.clone(), cx);
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("preview-database").visible());
            let second = gpui_kit::ElementId::NamedInteger("preview-database-table".into(), 1);
            window.click(second, cx);
        })
        .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |view, _, _| {
                let Content::Database(database) = &view.content else {
                    panic!("still the database");
                };
                assert_eq!(database.table, 1);
                assert_eq!(database.rows.as_ref().unwrap().rows, [["7"]]);
            })
            .unwrap();
        // Nothing was written beside the files.
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 2);
    }
}
