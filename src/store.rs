//! Penyimpanan SQLite gateway. Tahap 1: catatan ID sumber daya mana dibuat oleh kunci
//! TinyFish mana, supaya panggilan lanjutan lewat kunci yang sama.

use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let conn = Connection::open(path).with_context(|| format!("tidak bisa membuka {}", path.display()))?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Store> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Store> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;
             CREATE TABLE IF NOT EXISTS owners (
                 resource_id TEXT PRIMARY KEY,
                 upstream_key TEXT NOT NULL,
                 tool TEXT NOT NULL,
                 created_at INTEGER NOT NULL
             );",
        )?;
        Ok(Store { conn: Mutex::new(conn) })
    }

    pub(crate) fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Catat pemilik ID. ID yang sudah tercatat tidak diubah: pemilik pertama yang benar.
    pub fn record_owner(&self, resource_id: &str, upstream_key: &str, tool: &str) -> Result<()> {
        self.conn().execute(
            "INSERT OR IGNORE INTO owners (resource_id, upstream_key, tool, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![resource_id, upstream_key, tool, now()],
        )?;
        Ok(())
    }

    pub fn owner_of(&self, resource_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT upstream_key FROM owners WHERE resource_id = ?1", [resource_id], |r| r.get(0))
            .optional()?)
    }
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pemilik_pertama_tetap() {
        let s = Store::in_memory().unwrap();
        s.record_owner("run-1", "utama", "run_web_automation_async").unwrap();
        s.record_owner("run-1", "cadangan", "list_runs").unwrap();
        assert_eq!(s.owner_of("run-1").unwrap().as_deref(), Some("utama"));
        assert_eq!(s.owner_of("run-2").unwrap(), None);
    }
}
