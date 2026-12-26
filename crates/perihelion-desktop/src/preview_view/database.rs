//! SQLite databases: the tables with their row counts, then rows a page at a
//! time. A file can make SQLite compute without end or take all memory while
//! it only loads its schema, so each question is answered by a process of its
//! own ([`reader`]), which is ended at a deadline.

use std::fs::File;
use std::io::{Read, Seek as _};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, base::TestSupportExt as _, div,
    prelude::FluentBuilder as _, px,
};
use serde::de::DeserializeOwned;

use super::rich_data::{self, CELL_W, NUMBER_W};
use super::{Content, Palette, PreviewView, centered};
use crate::motion::Button;
use crate::workspace::scrolls_sideways;

mod reader;

pub(super) use reader::MAGIC;
pub use reader::run;
use reader::{Listing, PAGE, Rows, SUBCOMMAND, TOO_SLOW, UNREADABLE};

/// How long one question may take before its process is ended.
const DEADLINE: Duration = Duration::from_secs(5);
/// No more of an answer is read: a full page of the longest cells fits well below it.
const ANSWER_CAP: u64 = 16 * 1024 * 1024;
const NO_READER: &str = "Could not start the database reader.";
const CHANGED: &str = "This database changed. Open it again.";

#[derive(Clone, Debug)]
pub(super) struct Database {
    /// The open file, given to each reader. Locked so that one reads it at a time.
    file: Arc<Mutex<File>>,
    /// How many pages were asked for. Only the newest is read once it is its turn.
    asked: Arc<AtomicU64>,
    /// Each table with its row count, unknown when counting took too long.
    pub tables: Vec<(String, Option<u64>)>,
    /// The table and page on show.
    pub table: usize,
    pub page: u64,
    pub rows: Result<Rows, &'static str>,
    /// Its newest writes are in a log beside the file, which is not read.
    logged: bool,
}

pub(super) fn load(file: File) -> Result<Database, String> {
    let file = Arc::new(Mutex::new(file));
    let Listing { tables, logged } = question(&file, &["tables"], || true)??;
    let mut database = Database {
        file,
        asked: Arc::default(),
        tables,
        table: 0,
        page: 0,
        rows: Ok(Rows::default()),
        logged,
    };
    database.rows = database.read(database.ask(), 0, 0);
    Ok(database)
}

/// Asks a reader of `file`, which gives its own answer or why it has none. `wanted` is looked
/// at once other questions are done.
fn question<T: DeserializeOwned>(
    file: &Mutex<File>,
    question: &[&str],
    wanted: impl Fn() -> bool,
) -> Result<Result<T, String>, &'static str> {
    let mut file = file.lock().unwrap_or_else(PoisonError::into_inner);
    if !wanted() {
        return Err(TOO_SLOW);
    }
    file.rewind().map_err(|_| UNREADABLE)?;
    let input = file.try_clone().map_err(|_| UNREADABLE)?;
    let answer = answer(reader_command(question).ok_or(NO_READER)?, input, DEADLINE)?;
    // The answer is one JSON object; a test binary says a few words before it.
    let start = answer.iter().position(|byte| *byte == b'{');
    start
        .and_then(|start| {
            serde_json::Deserializer::from_slice(&answer[start..])
                .into_iter()
                .next()
        })
        .and_then(Result::ok)
        .ok_or(UNREADABLE)
}

/// This program again, as the reader.
#[cfg(not(test))]
fn reader_command(question: &[&str]) -> Option<Command> {
    let mut command = Command::new(std::env::current_exe().ok()?);
    command.arg(SUBCOMMAND).args(question);
    Some(command)
}

/// The test binary again, as the reader: the same code in a process of its own.
#[cfg(test)]
fn reader_command(question: &[&str]) -> Option<Command> {
    let mut command = Command::new(std::env::current_exe().ok()?);
    command
        .args(["preview_view::database::reader::tests::as_the_reader"])
        .args(["--exact", "--nocapture", "--quiet"])
        .env(
            "PERIHELION_TEST_DATABASE_READER",
            format!("{SUBCOMMAND} {}", question.join(" ")),
        );
    Some(command)
}

/// Runs `command` on `input` and reads its answer. It and what it started are ended at
/// `deadline`, and no more than [`ANSWER_CAP`] of it is read.
fn answer(mut command: Command, input: File, deadline: Duration) -> Result<Vec<u8>, &'static str> {
    command
        .stdin(Stdio::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|_| NO_READER)?;
    let pipe = child.stdout.take();
    let (done, ended) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = pipe.map(|pipe| pipe.take(ANSWER_CAP + 1).read_to_end(&mut bytes));
        let _ = done.send(matches!(read, Some(Ok(_))).then_some(bytes));
    });
    let answer = ended.recv_timeout(deadline);
    #[cfg(unix)]
    if let Some(group) = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
    match answer {
        Ok(Some(bytes)) if bytes.len() as u64 <= ANSWER_CAP => Ok(bytes),
        Ok(_) => Err(UNREADABLE),
        Err(_) => Err(TOO_SLOW),
    }
}

impl Database {
    /// The number of a new question, which makes the ones before it unwanted.
    fn ask(&self) -> u64 {
        self.asked.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Page `page` of the table at `table`, for the question `asked`.
    fn read(&self, asked: u64, table: usize, page: u64) -> Result<Rows, &'static str> {
        let Some((name, _)) = self.tables.get(table) else {
            return Ok(Rows::default());
        };
        let (at, from) = (table.to_string(), page.to_string());
        let wanted = || self.asked.load(Ordering::SeqCst) == asked;
        match question::<(String, Rows)>(&self.file, &["rows", &at, &from], wanted)? {
            Ok((read, rows)) if read == *name => Ok(rows),
            Ok(_) => Err(CHANGED),
            Err(why) if why == TOO_SLOW => Err(TOO_SLOW),
            Err(_) => Err(UNREADABLE),
        }
    }
}

impl PreviewView {
    /// Shows page `page` of the table at `table`, read off the UI thread.
    fn show_rows(&mut self, table: usize, page: u64, cx: &mut Context<Self>) {
        let Content::Database(database) = &self.content else {
            return;
        };
        let database = database.clone();
        let revision = self.revision;
        let asked = database.ask();
        self._load_task = cx.spawn(async move |this, cx| {
            let rows = cx
                .background_spawn(async move { database.read(asked, table, page) })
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
pub(super) mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::io::Write as _;
    use std::time::Instant;

    /// A database made by `sql`, as its file's bytes.
    pub(in super::super) fn file(sql: &str) -> Vec<u8> {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("made.db");
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        std::fs::read(path).unwrap()
    }

    fn held(bytes: &[u8]) -> File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file
    }

    fn load_bytes(bytes: &[u8]) -> Result<Database, String> {
        load(held(bytes))
    }

    #[test]
    fn tables_are_listed_and_read_page_by_page() {
        let database = load_bytes(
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
        let first = database.read(database.ask(), 1, 0).unwrap();
        assert_eq!(first.columns, ["n", "note", "data", "double"]);
        assert_eq!(first.rows.len(), 50);
        assert_eq!(first.rows[0], ["1", "a↵1", "Blob, 3 bytes", "computed"]);
        assert_eq!(first.rows[1][2], "NULL");
        // A question that waited while a newer one came is not read.
        let running = database.file.lock().unwrap();
        let (old, waits) = (database.ask(), database.clone());
        let old = std::thread::spawn(move || waits.read(old, 1, 0));
        std::thread::sleep(Duration::from_millis(50));
        let new = database.ask();
        drop(running);
        assert_eq!(old.join().unwrap(), Err(TOO_SLOW));
        assert!(database.read(new, 1, 0).is_ok());
        let last = database.read(database.ask(), 1, 2).unwrap();
        assert_eq!(last.rows.len(), 20);
        assert_eq!(last.rows[0][0], "101");
    }

    #[test]
    fn damage_says_why() {
        let bytes = file(
            "CREATE TABLE t(n);
             WITH RECURSIVE c(x) AS (VALUES(1) UNION ALL SELECT x + 1 FROM c WHERE x < 20000)
             INSERT INTO t SELECT x FROM c;",
        );
        assert!(load_bytes(&bytes[..bytes.len() / 3]).is_err());
        assert!(load_bytes(b"SQLite format 3\0 and then nothing").is_err());
        // A header that claims far more pages than there are.
        let mut lying = bytes.clone();
        lying[28..32].copy_from_slice(&u32::MAX.to_be_bytes());
        let _ = load_bytes(&lying);
    }

    #[test]
    fn a_changed_database_is_not_shown_under_another_name() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("made.db");
        let change = |sql| Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        change("CREATE TABLE b(x); INSERT INTO b VALUES(1)");
        let database = load(File::open(&path).unwrap()).unwrap();
        change("CREATE TABLE a(x)");
        assert_eq!(database.read(database.ask(), 0, 0), Err(CHANGED));
    }

    /// A table b-tree whose pages point at one child over and over: counting it never ends.
    fn endless() -> Vec<u8> {
        const PAGE_SIZE: usize = 4096;
        let mut bytes = file("PRAGMA page_size = 4096; CREATE TABLE t(x)");
        assert_eq!(bytes.len(), 2 * PAGE_SIZE);
        bytes.truncate(PAGE_SIZE);
        for child in 3..=8u32 {
            let mut page = [0u8; PAGE_SIZE];
            page[0] = 5;
            page[3..5].copy_from_slice(&500u16.to_be_bytes());
            page[5..7].copy_from_slice(&4091u16.to_be_bytes());
            page[8..12].copy_from_slice(&child.to_be_bytes());
            for at in 0..500 {
                page[12 + at * 2..14 + at * 2].copy_from_slice(&4091u16.to_be_bytes());
            }
            page[4091..4095].copy_from_slice(&child.to_be_bytes());
            page[4095] = 1;
            bytes.extend(page);
        }
        let mut leaf = [0u8; PAGE_SIZE];
        leaf[0] = 13;
        leaf[4] = 1;
        leaf[5..7].copy_from_slice(&4092u16.to_be_bytes());
        leaf[8..10].copy_from_slice(&4092u16.to_be_bytes());
        leaf[4092..].copy_from_slice(&[2, 1, 2, 9]);
        bytes.extend(leaf);
        bytes[28..32].copy_from_slice(&8u32.to_be_bytes());
        bytes
    }

    /// SQLite computes while it loads the schema, where nothing inside it can stop it: here the
    /// column it reads from `sqlite_stat1` takes hours.
    #[test]
    fn a_schema_that_never_loads_ends_with_the_reader() {
        let bytes = file(
            "CREATE TABLE t(x); CREATE TABLE other(tbl);
             INSERT INTO other VALUES('t');
             PRAGMA writable_schema = ON;
             UPDATE sqlite_schema SET name = 'sqlite_stat1', tbl_name = 'sqlite_stat1',
               sql = 'CREATE TABLE sqlite_stat1(tbl,
                 idx AS (instr(zeroblob(20000000), CAST(zeroblob(10000000) || x''01'' AS BLOB))),
                 stat AS (''1''))'
             WHERE name = 'other';",
        );
        let begun = Instant::now();
        assert_eq!(load_bytes(&bytes).unwrap_err(), TOO_SLOW);
        assert!(begun.elapsed() < Duration::from_secs(20));
    }

    /// The samples of `sqlite_stat4` are kept once for every column of their index: these ask
    /// for more memory than the reader may take.
    #[test]
    fn a_schema_that_takes_all_memory_is_refused() {
        let columns: Vec<String> = (0..1990).map(|at| format!("c{at}")).collect();
        let columns = columns.join(",");
        let bytes = file(&format!(
            "CREATE TABLE t({columns}); CREATE INDEX i ON t({columns});
             CREATE TABLE other(tbl, idx, neq, nlt, ndlt, sample);
             WITH RECURSIVE c(x) AS (VALUES(1) UNION ALL SELECT x + 1 FROM c WHERE x < 12000)
             INSERT INTO other(tbl, idx) SELECT 't', 'i' FROM c;
             PRAGMA writable_schema = ON;
             UPDATE sqlite_schema SET name = 'sqlite_stat4', tbl_name = 'sqlite_stat4',
               sql = 'CREATE TABLE sqlite_stat4(tbl,idx,neq,nlt,ndlt,sample)'
             WHERE name = 'other';"
        ));
        assert!(bytes.len() < 1024 * 1024);
        assert_eq!(load_bytes(&bytes).unwrap_err(), UNREADABLE);
    }

    #[cfg(unix)]
    #[test]
    fn a_reader_that_hangs_talks_too_much_or_does_not_start_says_so() {
        let sh = |script: &str| {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]);
            command
        };
        let ask = |command, deadline| answer(command, held(b""), deadline);
        let begun = Instant::now();
        // What it started holds the pipe too, and is ended with it.
        assert_eq!(
            ask(sh("sleep 30 & sleep 30"), Duration::from_millis(300)),
            Err(TOO_SLOW)
        );
        assert!(begun.elapsed() < Duration::from_secs(10));
        assert_eq!(
            ask(sh("cat /dev/zero"), Duration::from_secs(20)),
            Err(UNREADABLE)
        );
        assert_eq!(
            ask(Command::new("/nowhere/perihelion"), DEADLINE),
            Err(NO_READER)
        );
    }

    #[test]
    fn generated_columns_of_the_file_are_never_run() {
        let begun = Instant::now();
        // LIKE goes a call deeper for every `%`, and `instr` here takes hours.
        // Written into the schema afterwards: inserting a row would run them.
        let database = load_bytes(&file(
            "CREATE TABLE t(x, kept AS (x * 2) STORED);
             INSERT INTO t(x) VALUES(21);
             CREATE VIEW v0 AS SELECT x FROM t;
             CREATE VIEW v1 AS SELECT x FROM v0, v0 AS a, v0 AS b;
             PRAGMA writable_schema = ON;
             UPDATE sqlite_schema SET sql = 'CREATE TABLE t(
                 x,
                 kept AS (x * 2) STORED,
                 deep AS (replace(hex(zeroblob(15000)), ''0'', ''a'')
                          LIKE replace(hex(zeroblob(12400)), ''00'', ''%a'')),
                 slow AS (instr(zeroblob(20000000), CAST(zeroblob(10000000) || x''01'' AS BLOB)))
             )' WHERE name = 't';",
        ))
        .unwrap();
        assert_eq!(database.tables, [("t".to_string(), Some(1))]);
        assert_eq!(
            database.rows.unwrap().rows,
            [["21", "42", "computed", "computed"]]
        );
        assert!(begun.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn a_count_that_never_ends_is_ended() {
        let begun = Instant::now();
        let database = load_bytes(&endless()).unwrap();
        assert_eq!(database.tables, [("t".to_string(), None)]);
        assert_eq!(database.rows.unwrap().rows.len(), 50);
        assert!(begun.elapsed() < Duration::from_secs(20));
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
