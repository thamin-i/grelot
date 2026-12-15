use super::{Limits, Record, files};
use grelot_core::{Recovered, Row, Urgency};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};
use std::{collections::BTreeSet, path::Path, time::Duration};

pub(super) const TABLE: &str = "CREATE TABLE pending (row_id INTEGER PRIMARY KEY, app TEXT NOT NULL, summary TEXT NOT NULL, body TEXT NOT NULL, original_timestamp INTEGER NOT NULL, urgency INTEGER NOT NULL, category TEXT)";
const PAGE: i64 = 32;

fn bad() -> rusqlite::Error {
    rusqlite::Error::InvalidQuery
}
fn integer(value: u64) -> rusqlite::Result<i64> {
    i64::try_from(value).map_err(|_| bad())
}

fn unsigned(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    u64::try_from(row.get::<_, i64>(index)?).map_err(|_| bad())
}

fn checked<T>(value: std::io::Result<T>) -> rusqlite::Result<T> {
    value.map_err(|_| bad())
}

pub(super) struct Store {
    pub connection: Connection,
    next: Row,
}

impl Store {
    pub fn open(path: &Path, create: bool) -> rusqlite::Result<Option<Self>> {
        if !checked(files::prepare(path, create))? {
            return Ok(None);
        }
        let mut db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_millis(750))?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;")?;
        let version: u32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let schema = db
            .prepare("SELECT sql FROM sqlite_schema LIMIT 2")?
            .query_map([], |r| r.get::<_, Option<String>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let integrity: String = db.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        if integrity != "ok"
            || !matches!((version, schema.as_slice()), (0, []) | (1, [Some(_)]))
            || (version == 1 && schema[0].as_deref() != Some(TABLE))
        {
            return Err(bad());
        }
        let journal: String = db.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
        db.execute_batch("PRAGMA synchronous=EXTRA; PRAGMA secure_delete=ON;")?;
        if journal != "delete"
            || db.pragma_query_value(None, "synchronous", |r| r.get::<_, u32>(0))? != 3
            || db.pragma_query_value(None, "secure_delete", |r| r.get::<_, u32>(0))? != 1
        {
            return Err(bad());
        }
        if version == 0 {
            if !create {
                return Ok(None);
            }
            Self::migrate(&mut db)?;
        }
        let next = db
            .query_row("SELECT COALESCE(MAX(row_id), 0) FROM pending", [], |r| {
                unsigned(r, 0)
            })?
            .checked_add(1)
            .ok_or_else(bad)?;
        checked(files::check_sidecars(path))?;
        Ok(Some(Self {
            connection: db,
            next,
        }))
    }

    pub(super) fn migrate(db: &mut Connection) -> rusqlite::Result<()> {
        let tx = db.transaction()?;
        tx.execute(TABLE, [])?;
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()
    }

    pub fn reserve_row(&mut self, row: Option<Row>) -> rusqlite::Result<Row> {
        if let Some(row) = row {
            return Ok(row);
        }
        let row = self.next;
        integer(row)?;
        self.next += 1;
        Ok(row)
    }

    pub fn save(&mut self, id: Row, record: Record) -> rusqlite::Result<()> {
        let tx = self.connection.transaction()?;
        tx.execute(
            "INSERT INTO pending (row_id, app, summary, body, original_timestamp, urgency, category)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(row_id) DO UPDATE SET app=excluded.app, summary=excluded.summary,
             body=excluded.body, original_timestamp=excluded.original_timestamp,
             urgency=excluded.urgency, category=excluded.category",
            params![integer(id)?, record.app, record.summary, record.body, integer(record.timestamp)?, record.urgency as u8, record.category],
        )?;
        tx.commit()
    }

    pub fn delete(&mut self, row: Row) -> rusqlite::Result<()> {
        let tx = self.connection.transaction()?;
        tx.execute("DELETE FROM pending WHERE row_id=?1", [integer(row)?])?;
        tx.commit()
    }

    pub fn delete_through(&mut self, row: Row) -> rusqlite::Result<()> {
        let tx = self.connection.transaction()?;
        tx.execute("DELETE FROM pending WHERE row_id<=?1", [integer(row)?])?;
        tx.commit()
    }

    pub fn purge(&mut self) -> rusqlite::Result<u64> {
        let tx = self.connection.transaction()?;
        let deleted = tx.execute("DELETE FROM pending", [])? as u64;
        tx.commit()?;
        Ok(deleted)
    }

    pub fn retain(
        &mut self,
        limits: Limits,
        now: u64,
        live: &BTreeSet<Row>,
    ) -> rusqlite::Result<Vec<Row>> {
        let tx = self.connection.transaction()?;
        let mut removed = Vec::new();
        let age = limits.hours.saturating_mul(3600);
        if limits.hours != 0 && now >= age {
            collect(
                &tx,
                "SELECT row_id FROM pending WHERE original_timestamp<=?1 LIMIT 256",
                [integer(now - age)?],
                &mut removed,
            )?;
        }
        Self::delete_rows(&tx, &removed)?;
        if removed.len() < 256 && limits.count != 0 {
            let count = tx.query_row("SELECT count(*) FROM pending", [], |r| unsigned(r, 0))?;
            let excess = count.saturating_sub(limits.count).min(256) as usize;
            if excess > 0 {
                let mut old = Vec::new();
                let mut current = Vec::new();
                let mut query =
                    tx.prepare("SELECT row_id FROM pending ORDER BY original_timestamp, row_id")?;
                let mut rows = query.query([])?;
                while old.len() < excess {
                    let Some(row) = rows.next()? else { break };
                    let row = unsigned(row, 0)?;
                    if live.contains(&row) {
                        if current.len() < excess {
                            current.push(row);
                        }
                    } else {
                        old.push(row);
                    }
                }
                old.extend(current.into_iter().take(excess - old.len()));
                drop(rows);
                drop(query);
                Self::delete_rows(&tx, &old)?;
                removed.extend(old);
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    fn delete_rows(tx: &Transaction<'_>, rows: &[Row]) -> rusqlite::Result<()> {
        if !rows.is_empty() {
            let mut delete = tx.prepare("DELETE FROM pending WHERE row_id=?1")?;
            for row in rows {
                delete.execute([integer(*row)?])?;
            }
        }
        Ok(())
    }

    pub fn high_watermark(&self) -> Row {
        self.next - 1
    }

    pub fn page(&self, after: Row, through: Row) -> rusqlite::Result<Vec<Recovered>> {
        let mut query = self.connection.prepare(
            "SELECT row_id, app, summary, body, original_timestamp, urgency, category
             FROM pending WHERE row_id>?1 AND row_id<=?2 ORDER BY row_id LIMIT ?3",
        )?;
        query
            .query_map(params![integer(after)?, integer(through)?, PAGE], |r| {
                let urgency = match r.get::<_, u8>(5)? {
                    0 => Urgency::Low,
                    1 => Urgency::Normal,
                    2 => Urgency::Critical,
                    _ => return Err(bad()),
                };
                Ok(Recovered {
                    row: unsigned(r, 0)?,
                    app_name: r.get(1)?,
                    summary: r.get(2)?,
                    plain_body: r.get(3)?,
                    original_timestamp: unsigned(r, 4)?,
                    urgency,
                    category: r.get(6)?,
                })
            })?
            .collect()
    }

    pub fn contains(&self, row: Row) -> rusqlite::Result<bool> {
        self.connection
            .query_row(
                "SELECT row_id FROM pending WHERE row_id=?1",
                [integer(row)?],
                |_| Ok(()),
            )
            .optional()
            .map(|value| value.is_some())
    }
}

fn collect(
    tx: &Transaction<'_>,
    sql: &str,
    values: [i64; 1],
    out: &mut Vec<Row>,
) -> rusqlite::Result<()> {
    let mut statement = tx.prepare(sql)?;
    for row in statement.query_map(values, |r| unsigned(r, 0))? {
        out.push(row?);
    }
    Ok(())
}
