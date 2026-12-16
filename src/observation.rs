//! Единственный фоновый писатель. IPC читает только последний подтверждённый снимок.
use crate::network::{self, Coverage, Table};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
static LAST: Mutex<Value> = Mutex::new(Value::Null);
const LIMIT: u64 = 1024 * 1024;
const V1: &str = "CREATE TABLE samples(
    id INTEGER PRIMARY KEY, observed_at INTEGER NOT NULL,
    tcp INTEGER CHECK(tcp BETWEEN 0 AND 1024),
    udp INTEGER CHECK(udp BETWEEN 0 AND 1024)
) STRICT; PRAGMA user_version=1;";

pub fn summary() -> Value {
    LAST.lock().unwrap().clone()
}

fn open(dir: &Path) -> Result<Connection> {
    // systemd с DynamicUser может дать ссылку на каталог внутри /var/lib/private.
    let dir = dir.canonicalize()?;
    let meta = fs::metadata(&dir)?;
    let uid = crate::effective_uid()?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err("Закрытый каталог недоступен".into());
    }
    let path = dir.join("observations.db");
    match OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    let f = fs::symlink_metadata(&path)?;
    if !f.is_file() || f.nlink() != 1 || f.uid() != uid || f.mode() & 0o077 != 0 || f.len() > LIMIT
    {
        return Err("Небезопасный файл".into());
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_millis(100))?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA cache_size=-256;
                      PRAGMA temp_store=MEMORY; PRAGMA mmap_size=0;",
    )?;
    let size: u32 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let pages = LIMIT / u64::from(size);
    let _: i64 = db.query_row(&format!("PRAGMA max_page_count={pages}"), [], |r| r.get(0))?;
    let check: String = db.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    if check != "ok" {
        return Err("Повреждённая база".into());
    }
    let tx = db.transaction()?;
    let version: u32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 0 {
        let objects: u32 = tx.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
        if objects != 0 {
            return Err("Неизвестная база".into());
        }
        tx.execute_batch(V1)?;
    }
    match version {
        0 | 1 => tx.execute_batch(
            "ALTER TABLE samples ADD COLUMN partial INTEGER NOT NULL
                  DEFAULT 1 CHECK(partial IN (0,1)); PRAGMA user_version=2;",
        )?,
        2 => (),
        _ => return Err("Неизвестная версия".into()),
    }
    tx.commit()?;
    Ok(db)
}

fn record(db: &mut Connection, now: u64, tables: [(Table, Coverage); 4]) -> Result<Value> {
    let mut totals = [None::<u32>; 2];
    let mut partial = false;
    for (table, coverage) in tables {
        match coverage {
            Coverage::Parsed(c) => {
                partial |= c.truncated || c.malformed != 0;
                if c.observed != 0 || c.malformed == 0 && !c.truncated {
                    *totals[usize::from(!table.is_tcp())].get_or_insert(0) +=
                        u32::try_from(c.observed)?;
                }
            }
            _ => partial = true,
        }
    }
    let [tcp, udp] = totals;
    if tcp.is_none() && udp.is_none() {
        return Ok(json!({"version":1,"status":"no_data"}));
    }
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO samples(observed_at,tcp,udp,partial) VALUES(?,?,?,?)",
        params![i64::try_from(now)?, tcp, udp, partial],
    )?;
    tx.execute(
        "DELETE FROM samples WHERE id <=
        (SELECT id FROM samples ORDER BY id DESC LIMIT 1 OFFSET 1440)",
        [],
    )?;
    let count: u32 = tx.query_row("SELECT count(*) FROM samples", [], |r| r.get(0))?;
    tx.commit()?;
    Ok(
        json!({"version":1,"status":if partial {"partial"} else {"ok"},
              "observed_at":now,"tcp":tcp,"udp":udp,"retained":count}),
    )
}

fn collect(dir: &Path) -> Result<Value> {
    let mut db = open(dir)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    record(&mut db, now, network::summary())
}

pub fn start() {
    let Some(dir) = std::env::var_os("STATE_DIRECTORY") else {
        *LAST.lock().unwrap() = json!({"version":1,"status":"disabled"});
        return;
    };
    *LAST.lock().unwrap() = json!({"version":1,"status":"pending"});
    let worker = std::thread::Builder::new()
        .name("observations".into())
        .spawn(move || loop {
            let result = collect(Path::new(&dir))
                .unwrap_or_else(|_| json!({"version":1,"status":"unavailable"}));
            *LAST.lock().unwrap() = result;
            std::thread::sleep(Duration::from_secs(60));
        });
    if worker.is_err() {
        *LAST.lock().unwrap() = json!({"version":1,"status":"unavailable"});
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::Counts;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lsec-{}-{name}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        dir
    }

    fn input() -> [(Table, Coverage); 4] {
        [
            (
                Table::Tcp4,
                Coverage::Parsed(Counts {
                    observed: 3,
                    ..Counts::default()
                }),
            ),
            (Table::Tcp6, Coverage::InvalidHeader),
            (Table::Udp4, Coverage::InvalidHeader),
            (Table::Udp6, Coverage::InvalidHeader),
        ]
    }

    #[test]
    fn migration_retains_history_and_marks_old_rows_partial() -> Result<()> {
        let dir = scratch("upgrade");
        let file = dir.join("observations.db");
        let db = Connection::open(&file)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        db.execute_batch(V1)?;
        db.execute_batch("INSERT INTO samples VALUES(1,10,1,2)")?;
        drop(db);
        let mut db = open(&dir)?;
        assert_eq!(
            db.query_row("SELECT partial FROM samples", [], |r| r.get::<_, i32>(0))?,
            1
        );
        assert_eq!(
            record(&mut db, 15, input())?,
            json!({"version":1,"observed_at":15,"status":"partial","retained":2,"tcp":3,"udp":null})
        );
        drop(db);
        let db = open(&dir)?;
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))?,
            2
        );
        db.execute_batch("PRAGMA user_version=99")?;
        drop(db);
        assert!(open(&dir).is_err());
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn rotation_and_failed_delete_are_atomic() -> Result<()> {
        let dir = scratch("rotate");
        let mut db = open(&dir)?;
        db.execute_batch("PRAGMA synchronous=OFF")?;
        for i in 1..=1441 {
            assert_eq!(record(&mut db, i, input())?["retained"], i.min(1440));
        }
        db.execute_batch(
            "CREATE TEMP TRIGGER fail BEFORE DELETE ON samples
            BEGIN SELECT RAISE(ABORT,'тест'); END;",
        )?;
        assert!(record(&mut db, 1442, input()).is_err());
        drop(db);
        let db = open(&dir)?;
        let stats: (i64, i64, i64) = db.query_row(
            "SELECT count(*),min(observed_at),max(observed_at) FROM samples",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(stats, (1440, 2, 1441));
        assert!(fs::metadata(dir.join("observations.db"))?.len() <= LIMIT);
        drop(db);
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn bad_files_are_not_replaced() -> Result<()> {
        let dir = scratch("invalid");
        assert!(open(&dir.join("missing")).is_err());
        let file = dir.join("observations.db");
        fs::write(&file, b"broken")?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        assert!(open(&dir).is_err());
        assert_eq!(fs::read(&file)?, b"broken");
        fs::remove_file(&file)?;
        std::os::unix::fs::symlink(dir.join("other"), &file)?;
        assert!(open(&dir).is_err());
        assert!(!dir.join("other").exists());
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
