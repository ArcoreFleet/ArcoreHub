//! DEC-04 spike. Run: `cargo run --manifest-path spikes/storage-sqlcipher/Cargo.toml`
//!
//! Checks, printing PASS/FAIL for each:
//! 1. Encrypted database round trip with a raw 256-bit key.
//! 2. Wrong key cannot read; file header is not plaintext SQLite.
//! 3. Extension loading is disabled.
//! 4. ATTACH is denied by an authorizer.
//! 5. Online backup to an encrypted copy, then restore and read.
//! 6. Key rotation with PRAGMA rekey.

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{Connection, params};
use std::path::Path;

const KEY_A: &str = "x'2DD29CA851E7B56E4697B0E1F08507293D761A05CE4D1B628663F411A8086D99'";
const KEY_B: &str = "x'8A2F1C3B4D5E6F708192A3B4C5D6E7F8091A2B3C4D5E6F708192A3B4C5D6E7F8'";

fn open(path: &Path, key: &str) -> rusqlite::Result<Connection> {
    let c = Connection::open(path)?;
    c.execute_batch(&format!("PRAGMA key = \"{key}\";"))?;
    Ok(c)
}

fn harden(c: &Connection) {
    // Deny ATTACH/DETACH and other cross-database or administrative escapes.
    c.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
        AuthAction::Pragma { pragma_name, .. }
            if !matches!(pragma_name, "user_version" | "foreign_keys") =>
        {
            Authorization::Deny
        }
        _ => Authorization::Allow,
    }));
}

fn check(name: &str, ok: bool, ok_count: &mut u32, total: &mut u32) {
    *total += 1;
    if ok {
        *ok_count += 1;
    }
    println!("{} {name}", if ok { "PASS" } else { "FAIL" });
}

fn main() -> rusqlite::Result<()> {
    let dir = std::env::temp_dir().join(format!("arcore-dec04-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let db = dir.join("notes.db");
    let backup = dir.join("notes.backup.db");
    let (mut ok, mut total) = (0, 0);

    let cipher: String = {
        let c = open(&db, KEY_A)?;
        c.query_row("PRAGMA cipher_version", [], |r| r.get(0))
            .unwrap_or_else(|_| "unknown".into())
    };
    println!("SQLCipher version: {cipher}");

    {
        let c = open(&db, KEY_A)?;
        c.execute_batch("CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL);")?;
        c.execute("INSERT INTO notes(body) VALUES (?1)", params!["secret note"])?;
    }
    let body: String = open(&db, KEY_A)?.query_row("SELECT body FROM notes", [], |r| r.get(0))?;
    check("1 encrypted round trip", body == "secret note", &mut ok, &mut total);

    let wrong = open(&db, KEY_B)?.query_row("SELECT count(*) FROM notes", [], |r| r.get::<_, i64>(0));
    let header = std::fs::read(&db).expect("read db");
    check(
        "2 wrong key fails and header is not plaintext",
        wrong.is_err() && !header.starts_with(b"SQLite format 3"),
        &mut ok,
        &mut total,
    );

    let c = open(&db, KEY_A)?;
    let ext = c.query_row("SELECT load_extension('nonexistent')", [], |r| r.get::<_, i64>(0));
    check("3 extension loading disabled", ext.is_err(), &mut ok, &mut total);

    harden(&c);
    let attach = c.execute_batch(&format!("ATTACH DATABASE '{}' AS other KEY ''", dir.join("x.db").display()));
    let rekey_via_sql = c.execute_batch("PRAGMA rekey = 'x';");
    check(
        "4 authorizer denies ATTACH and admin pragmas",
        attach.is_err() && rekey_via_sql.is_err(),
        &mut ok,
        &mut total,
    );
    c.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);

    {
        // SQLCipher: encrypted export to a new keyed database.
        c.execute_batch(&format!(
            "ATTACH DATABASE '{}' AS bak KEY \"{KEY_A}\"; SELECT sqlcipher_export('bak'); DETACH DATABASE bak;",
            backup.display()
        ))?;
    }
    drop(c);
    let restored: String = open(&backup, KEY_A)?.query_row("SELECT body FROM notes", [], |r| r.get(0))?;
    let bak_header = std::fs::read(&backup).expect("read backup");
    check(
        "5 encrypted backup/restore readable, backup not plaintext",
        restored == "secret note" && !bak_header.starts_with(b"SQLite format 3"),
        &mut ok,
        &mut total,
    );

    open(&db, KEY_A)?.execute_batch(&format!("PRAGMA rekey = \"{KEY_B}\";"))?;
    let old = open(&db, KEY_A)?.query_row("SELECT count(*) FROM notes", [], |r| r.get::<_, i64>(0));
    let new = open(&db, KEY_B)?.query_row("SELECT count(*) FROM notes", [], |r| r.get::<_, i64>(0));
    check("6 rekey rotates key", old.is_err() && new == Ok(1), &mut ok, &mut total);

    let _ = std::fs::remove_dir_all(&dir);
    println!("{ok}/{total} checks passed");
    if ok != total {
        std::process::exit(1);
    }
    Ok(())
}
