//! `perihelion preview-database`, the built program as the database reader.
//! Every start of it has an empty home, which stays empty.

use std::io::{Seek as _, Write as _};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn run(home: &std::path::Path, args: &[&str], input: &[u8]) -> Output {
    let mut file = tempfile::tempfile().expect("temporary file");
    file.write_all(input).expect("write the database");
    file.rewind().expect("rewind");
    Command::new(env!("CARGO_BIN_EXE_perihelion"))
        .args(args)
        .env("HOME", home)
        .env_remove("PERIHELION_DATA_DIR")
        .env_remove("TEMPA_DATA_DIR")
        .current_dir(home)
        .stdin(Stdio::from(file))
        .output()
        .expect("start perihelion")
}

#[test]
fn every_form_of_the_command_stays_out_of_the_app() {
    let home = tempfile::tempdir().expect("temporary home");
    let folder = tempfile::tempdir().expect("temporary folder");
    let path = folder.path().join("made.db");
    rusqlite::Connection::open(&path)
        .and_then(|db| db.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(7)"))
        .expect("make a database");
    let bytes = std::fs::read(path).expect("read it");
    for wrong in [
        &["preview-database"][..],
        &["preview-database", "other"],
        &["preview-database", "tables", "1"],
        &["preview-database", "rows", "0"],
        &["preview-database", "rows", "0", "x"],
    ] {
        let out = run(home.path(), wrong, b"");
        assert_eq!(out.status.code(), Some(2), "{wrong:?}");
        assert!(String::from_utf8_lossy(&out.stderr).starts_with("usage:"));
        assert!(out.stdout.is_empty());
    }
    let out = run(home.path(), &["preview-database", "tables"], &bytes);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        r#"{"Ok":{"tables":[["t",1]],"logged":false}}"#
    );
    let out = run(home.path(), &["preview-database", "rows", "0", "0"], &bytes);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        r#"{"Ok":["t",{"columns":["x"],"rows":[["7"]]}]}"#
    );
    assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
}

/// With no app left to end it, a reader whose schema never loads ends itself.
#[test]
fn a_reader_left_alone_ends_itself() {
    let home = tempfile::tempdir().expect("temporary home");
    let folder = tempfile::tempdir().expect("temporary folder");
    let path = folder.path().join("made.db");
    rusqlite::Connection::open(&path)
        .and_then(|db| {
            db.execute_batch(
                "CREATE TABLE t(x); CREATE TABLE other(tbl); INSERT INTO other VALUES('t');
                 PRAGMA writable_schema = ON;
                 UPDATE sqlite_schema SET name = 'sqlite_stat1', tbl_name = 'sqlite_stat1',
                   sql = 'CREATE TABLE sqlite_stat1(tbl,
                     idx AS (instr(zeroblob(20000000), CAST(zeroblob(10000000) || x''01'' AS BLOB))),
                     stat AS (''1''))'
                 WHERE name = 'other';",
            )
        })
        .expect("make a database");
    let bytes = std::fs::read(path).expect("read it");
    let begun = Instant::now();
    let out = run(home.path(), &["preview-database", "tables"], &bytes);
    assert_eq!(out.status.code(), Some(1));
    assert!(begun.elapsed() < Duration::from_secs(20));
    assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
}
