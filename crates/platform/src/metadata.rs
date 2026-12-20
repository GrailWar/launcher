use anyhow::{Context, Result, ensure};
use gwp::{file_hash, link};
use rusqlite::{Connection, OptionalExtension, params};
use std::{path::Path, time::UNIX_EPOCH};

pub struct Metadata(Connection);
impl Metadata {
    pub fn open(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root)?;
        let db = root.join("installation.sqlite");
        ensure!(
            !db.symlink_metadata().is_ok_and(|m| link(&m)),
            "linked database"
        );
        let c = Connection::open(db)?;
        c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=5000;
            CREATE TABLE IF NOT EXISTS verified(path TEXT PRIMARY KEY, bytes INTEGER NOT NULL, stamp TEXT NOT NULL, sha TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS generations(channel TEXT PRIMARY KEY, generation INTEGER NOT NULL);")?;
        Ok(Self(c))
    }
    pub fn floor(&self, channel: &str) -> Result<u64> {
        Ok(self
            .0
            .query_row(
                "SELECT generation FROM generations WHERE channel=?1",
                [channel],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }
    pub fn record(&self, channel: &str, generation: u64) -> Result<()> {
        self.0.execute("INSERT INTO generations VALUES(?1,?2) ON CONFLICT(channel) DO UPDATE SET generation=max(generation,excluded.generation)",params![channel,generation])?;
        Ok(())
    }
    pub fn transaction<T>(&mut self, job: impl FnOnce(&Metadata) -> Result<T>) -> Result<T> {
        self.0.execute_batch("BEGIN IMMEDIATE")?;
        match job(self) {
            Ok(v) => {
                self.0.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.0.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }
    pub fn verify(&self, path: &Path, length: u64, expected: &str, full: bool) -> Result<bool> {
        let meta = match path.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            meta.is_file() && !link(&meta),
            "Недопустимая ссылка в управляемом каталоге."
        );
        if meta.len() != length {
            return Ok(false);
        }
        let stamp = format!(
            "{}:{}",
            meta.modified()?.duration_since(UNIX_EPOCH)?.as_nanos(),
            meta.created()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |t| t.as_nanos())
        );
        let name = path.to_str().context("invalid file name")?;
        if !full
            && self
                .0
                .prepare_cached(
                    "SELECT 1 FROM verified WHERE path=?1 AND bytes=?2 AND stamp=?3 AND sha=?4",
                )?
                .query_row(params![name, length, stamp, expected], |_| Ok(()))
                .optional()?
                .is_some()
        {
            return Ok(true);
        }
        if file_hash(path)? != expected {
            return Ok(false);
        }
        ensure!(
            meta.modified()? == path.metadata()?.modified()?,
            "Файл изменился во время проверки."
        );
        self.0.execute(
            "INSERT OR REPLACE INTO verified VALUES(?1,?2,?3,?4)",
            params![name, length, stamp, expected],
        )?;
        Ok(true)
    }
    pub fn remember(&self, path: &Path, hash: &str) -> Result<()> {
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file() && !link(&meta), "unsafe cache file");
        let stamp = format!(
            "{}:{}",
            meta.modified()?.duration_since(UNIX_EPOCH)?.as_nanos(),
            meta.created()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |t| t.as_nanos())
        );
        self.0.execute(
            "INSERT OR REPLACE INTO verified VALUES(?1,?2,?3,?4)",
            params![path.to_string_lossy(), meta.len(), stamp, hash],
        )?;
        Ok(())
    }
}
