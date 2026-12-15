//! F08. A single worker owns an isolated database and rolls back a failed write.
use rusqlite::Connection;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

fn mode(path: &Path, expected: u32) {
    let meta = fs::symlink_metadata(path).unwrap();
    assert_eq!(meta.mode() & 0o777, expected);
    assert!(!meta.is_symlink());
    assert_eq!(
        meta.uid(),
        fs::metadata(std::env::var("HOME").unwrap()).unwrap().uid()
    );
}
fn main() {
    std::thread::spawn(|| {
        let root = std::path::PathBuf::from(std::env::var("XDG_STATE_HOME").unwrap()).join("f08");
        fs::create_dir(&root).unwrap();
        mode(&root, 0o700);
        let db = root.join("probe.sqlite3");
        let mut c = Connection::open(&db).unwrap();
        c.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA synchronous=EXTRA;
            PRAGMA secure_delete=ON; PRAGMA user_version=1;
            CREATE TABLE probe(n INTEGER UNIQUE); INSERT INTO probe VALUES(1);",
        )
        .unwrap();
        for (name, value) in [
            ("synchronous", 3),
            ("secure_delete", 1),
            ("user_version", 1),
        ] {
            let actual: i32 = c.pragma_query_value(None, name, |r| r.get(0)).unwrap();
            assert_eq!(actual, value);
        }
        let journal: String = c
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(journal, "delete");
        mode(&db, 0o600);
        let tx = c.transaction().unwrap();
        tx.execute("DELETE FROM probe", []).unwrap();
        mode(&root.join("probe.sqlite3-journal"), 0o600);
        tx.execute("INSERT INTO probe VALUES(2)", []).unwrap();
        assert!(
            tx.execute("INSERT INTO probe VALUES(2)", [])
                .unwrap_err()
                .sqlite_error_code()
                == Some(rusqlite::ErrorCode::ConstraintViolation)
        );
        tx.rollback().unwrap();
        drop(c);
        let c = Connection::open(db).unwrap();
        assert_eq!(
            c.query_row("SELECT n FROM probe", [], |r| r.get::<_, i32>(0))
                .unwrap(),
            1
        );
        assert!(!root.join("probe.sqlite3-journal").exists());
        println!("system sqlite {}", rusqlite::version());
    })
    .join()
    .unwrap();
}
