//! The process that reads a database for [`super`]: `perihelion preview-database
//! tables` or `rows <table> <page>`, with the file on its standard input. It
//! opens the file in memory, read-only, so nothing is written beside it, its
//! views, triggers, virtual tables and generated columns never run, and SQLite
//! may only take so much memory. It opens nothing else of the app.

use std::ffi::OsString;
use std::io::{Read, Write as _};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use rusqlite::{Connection, config::DbConfig, limits::Limit, types::ValueRef};
use serde::{Deserialize, Serialize};

use super::super::rich_data::{printable, title};
use super::DEADLINE;

/// The argument that makes Perihelion's program be this reader.
pub(super) const SUBCOMMAND: &str = "preview-database";
const USAGE: &str = "usage: preview-database tables | rows <table> <page>, the file on stdin";
/// What a SQLite file starts with.
pub(in super::super) const MAGIC: &[u8] = b"SQLite format 3\0";
/// T3 Code's limits.
const FILE_CAP: u64 = 50 * 1024 * 1024;
const TABLES: usize = 100;
const COLUMNS: usize = 50;
pub(super) const PAGE: u64 = 50;
/// How long reading one page, or counting every table, may take.
const TIME: Duration = Duration::from_secs(3);
/// All the memory SQLite may hold, the copy of the file included.
const HEAP: i64 = 256 * 1024 * 1024;
pub(super) const TOO_SLOW: &str = "This database took too long to read.";
pub(super) const UNREADABLE: &str = "Could not read this database.";

#[derive(Serialize, Deserialize)]
pub(super) struct Listing {
    pub tables: Vec<(String, Option<u64>)>,
    pub logged: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(in super::super) struct Rows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

enum Question {
    Tables,
    Rows(usize, u64),
}

/// Perihelion's program as the database reader: answers and gives its exit code.
/// `None` when the arguments do not name the command.
pub fn run(args: &[OsString]) -> Option<i32> {
    let (command, rest) = args.split_first()?;
    if command != SUBCOMMAND {
        return None;
    }
    let number = |arg: &OsString| arg.to_str().and_then(|arg| arg.parse::<u32>().ok());
    let question = match rest {
        [what] if what == "tables" => Some(Question::Tables),
        [what, table, page] if what == "rows" => number(table)
            .zip(number(page))
            .map(|(table, page)| Question::Rows(table as usize, page.into())),
        _ => None,
    };
    let Some(question) = question else {
        eprintln!("{USAGE}");
        return Some(2);
    };
    // The app ends it at the deadline; this is for an app that is gone by then.
    std::thread::spawn(|| {
        std::thread::sleep(DEADLINE + Duration::from_secs(1));
        std::process::exit(1);
    });
    let mut bytes = Vec::new();
    let read = heap_limit()
        .and_then(|()| {
            std::io::stdin()
                .lock()
                .take(FILE_CAP + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| error.to_string())
        })
        .and_then(|_| {
            if bytes.len() as u64 > FILE_CAP {
                return Err("This file is too large to preview.".into());
            }
            Ok(())
        });
    let answer = match question {
        Question::Tables => serde_json::to_vec(&read.and_then(|()| listing(&mut bytes))),
        Question::Rows(table, page) => {
            serde_json::to_vec(&read.and_then(|()| page_of(&mut bytes, table, page)))
        }
    };
    let written = answer.map(|answer| std::io::stdout().lock().write_all(&answer));
    Some(i32::from(!matches!(written, Ok(Ok(())))))
}

/// Set for the whole process before anything is opened.
fn heap_limit() -> Result<(), String> {
    Connection::open_in_memory()
        .and_then(|connection| {
            connection.query_row(&format!("PRAGMA hard_heap_limit = {HEAP}"), [], |row| {
                row.get::<_, i64>(0)
            })
        })
        .ok()
        .filter(|set| *set == HEAP)
        .map(drop)
        .ok_or_else(|| UNREADABLE.into())
}

/// Opens the file in `bytes`, and says whether it has a write-ahead log.
fn opened(bytes: &mut [u8]) -> Result<(Connection, bool), String> {
    // A database in write-ahead mode cannot be opened from memory as it is.
    let logged = bytes.get(18..20) == Some(&[2, 2]);
    if logged {
        bytes[18..20].copy_from_slice(&[1, 1]);
    }
    Ok((open(bytes).map_err(|_| UNREADABLE)?, logged))
}

fn listing(bytes: &mut [u8]) -> Result<Listing, String> {
    let (connection, logged) = opened(bytes)?;
    let until = Instant::now() + TIME;
    let tables = watched(&connection, until, || {
        let names = tables(&connection)?;
        Ok::<_, rusqlite::Error>(
            names
                .into_iter()
                .map(|name| {
                    // Once the time is up, the rest go uncounted.
                    let count = (Instant::now() < until)
                        .then(|| {
                            connection.query_row(
                                &format!("SELECT count(*) FROM {}", quote(&name)),
                                [],
                                |row| row.get::<_, i64>(0),
                            )
                        })
                        .and_then(Result::ok)
                        .and_then(|count| u64::try_from(count).ok());
                    (title(&name), count)
                })
                .collect::<Vec<_>>(),
        )
    })
    .map_err(|_| UNREADABLE)?;
    if tables.len() > TABLES {
        return Err("Database previews are limited to 100 tables.".into());
    }
    Ok(Listing { tables, logged })
}

/// Page `page` of the table at `table`, with its name.
fn page_of(bytes: &mut [u8], table: usize, page: u64) -> Result<(String, Rows), String> {
    let (connection, _) = opened(bytes)?;
    let why = |error: rusqlite::Error| match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::OperationInterrupted) => TOO_SLOW,
        _ => UNREADABLE,
    };
    watched(&connection, Instant::now() + TIME, || {
        let name = tables(&connection)
            .map_err(why)?
            .into_iter()
            .nth(table)
            .ok_or(UNREADABLE)?;
        let rows = rows(&connection, &name, page).map_err(why)?;
        Ok((title(&name), rows))
    })
}

fn open(bytes: &[u8]) -> rusqlite::Result<Connection> {
    let mut connection = Connection::open_in_memory()?;
    // Before the file's schema is read.
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)?;
    connection.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    // No value larger than the largest file.
    connection.set_limit(Limit::SQLITE_LIMIT_LENGTH, FILE_CAP as i32)?;
    // The file's schema is parsed: what SQLite reads by recursion is kept shallow. LIKE goes
    // down once for every `%`.
    connection.set_limit(Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, 100)?;
    connection.set_limit(Limit::SQLITE_LIMIT_EXPR_DEPTH, 200)?;
    connection.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 1_000_000)?;
    connection.set_limit(Limit::SQLITE_LIMIT_VDBE_OP, 100_000)?;
    connection.set_limit(Limit::SQLITE_LIMIT_TRIGGER_DEPTH, 1)?;
    let until = Instant::now() + TIME;
    connection.progress_handler(1000, Some(move || Instant::now() > until))?;
    connection.deserialize_read_exact("main", bytes, bytes.len(), true)?;
    connection.execute_batch("PRAGMA query_only = ON")?;
    Ok(connection)
}

/// Ends what runs on `connection` once it is `until`. The progress handler is not asked inside a
/// count, which a file can make endless.
fn watched<T>(connection: &Connection, until: Instant, run: impl FnOnce() -> T) -> T {
    let handle = connection.get_interrupt_handle();
    let (done, ended) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut wait = until.saturating_duration_since(Instant::now());
            while ended.recv_timeout(wait) == Err(RecvTimeoutError::Timeout) {
                handle.interrupt();
                wait = Duration::from_millis(50);
            }
        });
        let out = run();
        drop(done);
        out
    })
}

/// The ordinary tables, from the schema's own text: asking SQLite what each one is would prepare
/// every view of the file, and a virtual table starts `CREATE VIRTUAL`.
fn tables(connection: &Connection) -> rusqlite::Result<Vec<String>> {
    connection
        .prepare(
            "SELECT name FROM sqlite_schema
             WHERE type = 'table' AND substr(sql, 1, 13) = 'CREATE TABLE '
               AND substr(name, 1, 7) != 'sqlite_'
             ORDER BY name LIMIT 101",
        )?
        .query_map([], |row| row.get(0))?
        .collect()
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// SQLite counts a lead byte and every byte that continues it as one character, so its cut at
/// 1,024 characters leaves broken text at any length. Four bytes hold every real one.
fn shown(text: &[u8]) -> String {
    String::from_utf8_lossy(&text[..text.len().min(4 * 1024)])
        .chars()
        .take(1024)
        .map(|ch| match ch {
            '\n' | '\r' => '↵',
            '\t' => '⇥',
            _ => printable(ch),
        })
        .collect()
}

fn rows(connection: &Connection, table: &str, page: u64) -> rusqlite::Result<Rows> {
    let columns: Vec<(String, i64)> = connection
        .prepare("SELECT name, hidden FROM pragma_table_xinfo(?1) WHERE hidden != 1 LIMIT 50")?
        .query_map([table], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let fields: Vec<String> = columns
        .iter()
        .map(|(name, hidden)| {
            // A virtual generated column is not stored: reading it would run the file's own
            // expression. A stored one is read as any other.
            if *hidden == 2 {
                return "'computed'".to_string();
            }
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
        columns: columns.iter().map(|(name, _)| title(name)).collect(),
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview_view::database::tests::file;

    /// What [`super::super::reader_command`] starts under test.
    #[test]
    fn as_the_reader() {
        let Ok(args) = std::env::var("PERIHELION_TEST_DATABASE_READER") else {
            return;
        };
        let args: Vec<OsString> = args.split(' ').map(Into::into).collect();
        std::process::exit(run(&args).unwrap_or(2));
    }

    #[test]
    fn broken_text_is_cut_too() {
        let mut text = vec![0xc0];
        text.resize(1 << 20, 0x80);
        assert_eq!(shown(&text).chars().count(), 1024);
        assert_eq!(shown("😀".repeat(1024).as_bytes()).chars().count(), 1024);
    }

    #[test]
    fn a_long_query_is_ended() {
        let bytes = file(
            "CREATE TABLE t(n);
             WITH RECURSIVE c(x) AS (VALUES(1) UNION ALL SELECT x + 1 FROM c WHERE x < 20000)
             INSERT INTO t SELECT x FROM c;",
        );
        let connection = open(&bytes).unwrap();
        let begun = Instant::now();
        let ended = connection.query_row("SELECT count(*) FROM t a, t b", [], |row| {
            row.get::<_, i64>(0)
        });
        assert_eq!(
            ended.unwrap_err().sqlite_error_code(),
            Some(rusqlite::ErrorCode::OperationInterrupted)
        );
        assert!(begun.elapsed() < TIME * 3);
    }
}
