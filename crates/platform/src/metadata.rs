use anyhow::{Result, ensure};
use gwp::link;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

/// Persist only the anti-rollback floor. Older databases may also contain
/// a `verified` table; file timestamps cannot establish content integrity.
pub struct Metadata(Connection);
impl Metadata {
    pub fn open(root: &Path) -> Result<Self> {
        let meta = root.symlink_metadata()?;
        ensure!(meta.is_dir() && !link(&meta), "linked profile");
        let db = root.join("installation.sqlite");
        for suffix in ["", "-wal", "-shm", "-journal"] {
            gwp::safe_join(root, &format!("installation.sqlite{suffix}"), true)?;
        }
        let c = Connection::open(db)?;
        c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=5000;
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
}
