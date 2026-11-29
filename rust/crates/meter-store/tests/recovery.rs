//! `encounters.db` opens in WAL mode, keeps its rows, and a damaged file is deleted and created again; nothing is deleted
//! for other errors.

mod common;

use common::TempDir;
use meter_store::{paths, EncounterStore};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

fn database(directory: &Path) -> PathBuf {
    directory.join(paths::DATABASE_FILE)
}

fn count(path: &Path) -> i64 {
    Connection::open(path).unwrap().query_row("SELECT COUNT(*) FROM encounters", [], |row| row.get(0)).unwrap()
}

fn insert(path: &Path, id: &str) {
    Connection::open(path)
        .unwrap()
        .execute("INSERT INTO encounters (id, started_at, summary, snapshot) VALUES (?1, '2026-11-28T00:00:00+00:00', '{}', '{}')", [id])
        .unwrap();
}

#[test]
fn opens_in_wal_mode_and_keeps_its_rows() {
    let directory = TempDir::new("wal");
    drop(EncounterStore::open(directory.path(), false).unwrap());
    insert(&database(directory.path()), "a");
    let store = EncounterStore::open(directory.path(), false).unwrap();
    let mode: String = Connection::open(database(directory.path())).unwrap().query_row("PRAGMA journal_mode", [], |row| row.get(0)).unwrap();
    assert_eq!(mode, "wal");
    assert_eq!(count(&database(directory.path())), 1, "a healthy database keeps its rows");
    store.checkpoint().unwrap();
}

#[test]
fn a_file_that_is_not_a_database_is_created_again() {
    let directory = TempDir::new("garbage");
    let path = database(directory.path());
    std::fs::write(&path, b"not a database at all, just text that a crash or a bad copy left behind".repeat(80)).unwrap();
    std::fs::write(format!("{}-wal", path.display()), b"stale wal").unwrap();
    let store = EncounterStore::open(directory.path(), false).unwrap();
    assert_eq!(count(&path), 0);
    assert!(!PathBuf::from(format!("{}-wal", path.display())).exists() || std::fs::read(format!("{}-wal", path.display())).unwrap() != b"stale wal");
    drop(store);
    insert(&path, "after");
    assert_eq!(count(&path), 1, "the recreated database works");
}

#[test]
fn a_truncated_database_is_created_again() {
    let directory = TempDir::new("truncated");
    let path = database(directory.path());
    let store = EncounterStore::open(directory.path(), false).unwrap();
    for index in 0..200 {
        insert(&path, &format!("row-{index}"));
    }
    drop(store);
    // Keep the header and cut the pages off: SQLite then finds the file damaged.
    let bytes = std::fs::read(&path).unwrap();
    std::fs::write(&path, &bytes[..bytes.len().min(4096 + 100)]).unwrap();
    EncounterStore::open(directory.path(), false).unwrap();
    assert_eq!(count(&path), 0);
}

#[cfg(unix)]
#[test]
fn a_database_without_permission_is_not_deleted() {
    use std::os::unix::fs::PermissionsExt;
    let directory = TempDir::new("permission");
    let path = database(directory.path());
    drop(EncounterStore::open(directory.path(), false).unwrap());
    insert(&path, "kept");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    // As root the file stays readable and the open succeeds; the point is only that nothing is deleted.
    let _ = EncounterStore::open(directory.path(), false);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(count(&path), 1, "an error that is not damage deletes nothing");
}
