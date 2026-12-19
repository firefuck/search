//! Daftar kunci TinyFish, berapa pun jumlahnya, dalam urutan fallback.
//!
//! Dua sumber kunci:
//! - `env`: ditulis di `[[upstream.keys]]` gateway.toml, nilainya dari variabel
//!   lingkungan (.env). Nilai kunci tidak pernah disimpan di basis data.
//! - `manual`: ditambahkan lewat dashboard atau `search-gateway upstream add`. Nilai
//!   kuncinya disimpan di basis data gateway, jadi file itu harus dijaga seperti `.env`
//!   (gateway membuatnya hanya bisa dibaca pemiliknya).
//!
//! Urutan, status aktif/nonaktif dan daftar kunci disimpan di basis data untuk kedua
//! sumber, jadi bisa diubah dari dashboard tanpa menyentuh config.

use anyhow::{anyhow, bail, Result};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::store::{now, Store};

#[derive(Debug, Clone, Serialize)]
pub struct UpstreamKeyRow {
    pub name: String,
    /// "env" atau "manual".
    pub source: String,
    pub env_var: Option<String>,
    #[serde(skip)]
    pub secret: Option<String>,
    pub hint: String,
    pub position: i64,
    pub enabled: bool,
    pub created_at: i64,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 40 && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

impl Store {
    pub(crate) fn init_upstream_keys(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS upstream_keys (
                 name TEXT PRIMARY KEY,
                 source TEXT NOT NULL,
                 env_var TEXT,
                 secret TEXT,
                 hint TEXT NOT NULL DEFAULT '',
                 position INTEGER NOT NULL,
                 enabled INTEGER NOT NULL DEFAULT 1,
                 created_at INTEGER NOT NULL
             );",
        )
    }

    /// Samakan kunci `env` di basis data dengan `[[upstream.keys]]` di config. Kunci baru
    /// ditaruh di belakang urutan; kunci yang sudah ada tetap di posisinya; kunci `env`
    /// yang sudah tidak ada di config dihapus dari daftar.
    pub fn sync_env_keys(&self, keys: &[(String, String, Option<String>)]) -> Result<()> {
        let conn = self.conn();
        for (name, env_var, secret) in keys {
            let existing: Option<String> = conn
                .query_row("SELECT source FROM upstream_keys WHERE name = ?1", [name], |r| r.get(0))
                .optional()?;
            let hint = secret.as_deref().map(crate::upstream::key_hint).unwrap_or_default();
            match existing.as_deref() {
                None => {
                    let pos: i64 =
                        conn.query_row("SELECT COALESCE(MAX(position) + 1, 0) FROM upstream_keys", [], |r| r.get(0))?;
                    conn.execute(
                        "INSERT INTO upstream_keys (name, source, env_var, hint, position, enabled, created_at)
                         VALUES (?1, 'env', ?2, ?3, ?4, 1, ?5)",
                        params![name, env_var, hint, pos, now()],
                    )?;
                }
                Some("env") => {
                    conn.execute(
                        "UPDATE upstream_keys SET env_var = ?1, hint = ?2 WHERE name = ?3",
                        params![env_var, hint, name],
                    )?;
                }
                Some(_) => tracing::warn!(kunci = %name, "nama kunci di config sama dengan kunci manual; kunci config dilewati"),
            }
        }
        let names: Vec<&str> = keys.iter().map(|(n, _, _)| n.as_str()).collect();
        let stale: Vec<String> = {
            let mut st = conn.prepare("SELECT name FROM upstream_keys WHERE source = 'env'")?;
            let rows = st.query_map([], |r| r.get::<_, String>(0))?;
            rows.filter_map(|r| r.ok()).filter(|n| !names.contains(&n.as_str())).collect()
        };
        for n in stale {
            conn.execute("DELETE FROM upstream_keys WHERE name = ?1", [n])?;
        }
        renumber(&conn)?;
        Ok(())
    }

    pub fn list_upstream_keys(&self) -> Result<Vec<UpstreamKeyRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT name, source, env_var, secret, hint, position, enabled, created_at FROM upstream_keys ORDER BY position, name",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(UpstreamKeyRow {
                    name: r.get(0)?,
                    source: r.get(1)?,
                    env_var: r.get(2)?,
                    secret: r.get(3)?,
                    hint: r.get(4)?,
                    position: r.get(5)?,
                    enabled: r.get::<_, i64>(6)? != 0,
                    created_at: r.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Tambah kunci TinyFish manual di urutan paling belakang.
    pub fn add_manual_key(&self, name: &str, secret: &str) -> Result<()> {
        let secret = secret.trim();
        if !valid_name(name) {
            bail!("nama kunci hanya boleh huruf, angka, '-', '_' dan '.' (maks 40 karakter)");
        }
        if secret.len() < 8 || secret.chars().any(char::is_whitespace) {
            bail!("kunci TinyFish tidak valid: terlalu pendek atau berisi spasi");
        }
        let conn = self.conn();
        let dupe: Option<String> = conn
            .query_row("SELECT name FROM upstream_keys WHERE secret = ?1", [secret], |r| r.get(0))
            .optional()?;
        if let Some(d) = dupe {
            bail!("kunci ini sudah terdaftar dengan nama '{d}'");
        }
        let pos: i64 = conn.query_row("SELECT COALESCE(MAX(position) + 1, 0) FROM upstream_keys", [], |r| r.get(0))?;
        conn.execute(
            "INSERT INTO upstream_keys (name, source, secret, hint, position, enabled, created_at)
             VALUES (?1, 'manual', ?2, ?3, ?4, 1, ?5)",
            params![name, secret, crate::upstream::key_hint(secret), pos, now()],
        )
        .map_err(|e| match e {
            rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation => {
                anyhow!("nama kunci '{name}' sudah dipakai")
            }
            e => e.into(),
        })?;
        Ok(())
    }

    /// Hapus kunci manual. Kunci dari config dihapus dengan menghapusnya dari gateway.toml.
    pub fn remove_upstream_key(&self, name: &str) -> Result<()> {
        let conn = self.conn();
        let source: Option<String> =
            conn.query_row("SELECT source FROM upstream_keys WHERE name = ?1", [name], |r| r.get(0)).optional()?;
        match source.as_deref() {
            None => bail!("kunci '{name}' tidak ada"),
            Some("env") => bail!("kunci '{name}' berasal dari gateway.toml; hapus dari sana, atau nonaktifkan saja"),
            Some(_) => {
                conn.execute("DELETE FROM upstream_keys WHERE name = ?1", [name])?;
                renumber(&conn)?;
                Ok(())
            }
        }
    }

    pub fn set_upstream_enabled(&self, name: &str, enabled: bool) -> Result<()> {
        let n = self
            .conn()
            .execute("UPDATE upstream_keys SET enabled = ?1 WHERE name = ?2", params![enabled as i64, name])?;
        if n == 0 {
            bail!("kunci '{name}' tidak ada");
        }
        Ok(())
    }

    /// Pindahkan kunci ke posisi `to` (mulai dari 1) di urutan fallback.
    pub fn move_upstream_key(&self, name: &str, to: usize) -> Result<()> {
        let conn = self.conn();
        let mut names: Vec<String> = {
            let mut st = conn.prepare("SELECT name FROM upstream_keys ORDER BY position, name")?;
            let rows = st.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let from = names.iter().position(|n| n == name).ok_or_else(|| anyhow!("kunci '{name}' tidak ada"))?;
        let item = names.remove(from);
        let to = to.clamp(1, names.len() + 1) - 1;
        names.insert(to, item);
        for (i, n) in names.iter().enumerate() {
            conn.execute("UPDATE upstream_keys SET position = ?1 WHERE name = ?2", params![i as i64, n])?;
        }
        Ok(())
    }
}

fn renumber(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let names: Vec<String> = {
        let mut st = conn.prepare("SELECT name FROM upstream_keys ORDER BY position, name")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (i, n) in names.iter().enumerate() {
        conn.execute("UPDATE upstream_keys SET position = ?1 WHERE name = ?2", params![i as i64, n])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(s: &Store) -> Vec<String> {
        s.list_upstream_keys().unwrap().into_iter().map(|k| k.name).collect()
    }

    fn env(list: &[&str]) -> Vec<(String, String, Option<String>)> {
        list.iter().map(|n| (n.to_string(), format!("ENV_{n}"), Some(format!("sk-{n}-12345678")))).collect()
    }

    #[test]
    fn kunci_config_dan_manual_satu_urutan() {
        let s = Store::in_memory().unwrap();
        s.sync_env_keys(&env(&["utama", "cadangan1"])).unwrap();
        for i in 2..=6 {
            s.add_manual_key(&format!("akun{i}"), &format!("sk-tinyfish-manual-{i}")).unwrap();
        }
        assert_eq!(names(&s), ["utama", "cadangan1", "akun2", "akun3", "akun4", "akun5", "akun6"]);
        let k = &s.list_upstream_keys().unwrap()[2];
        assert_eq!(k.source, "manual");
        assert_eq!(k.hint, "…al-2");
        // Sinkron ulang tidak mengubah urutan yang sudah diatur.
        s.move_upstream_key("akun5", 1).unwrap();
        s.sync_env_keys(&env(&["utama", "cadangan1"])).unwrap();
        assert_eq!(names(&s)[0], "akun5");
    }

    #[test]
    fn kunci_config_yang_dihapus_ikut_hilang() {
        let s = Store::in_memory().unwrap();
        s.sync_env_keys(&env(&["a", "b", "c"])).unwrap();
        s.sync_env_keys(&env(&["a", "c", "d"])).unwrap();
        assert_eq!(names(&s), ["a", "c", "d"]);
    }

    #[test]
    fn hapus_hanya_kunci_manual() {
        let s = Store::in_memory().unwrap();
        s.sync_env_keys(&env(&["utama"])).unwrap();
        s.add_manual_key("tambahan", "sk-tinyfish-abcdefgh").unwrap();
        assert!(s.remove_upstream_key("utama").unwrap_err().to_string().contains("gateway.toml"));
        s.remove_upstream_key("tambahan").unwrap();
        assert_eq!(names(&s), ["utama"]);
    }

    #[test]
    fn validasi_kunci_manual() {
        let s = Store::in_memory().unwrap();
        assert!(s.add_manual_key("x", "pendek").is_err());
        assert!(s.add_manual_key("x", "ada spasi di sini").is_err());
        assert!(s.add_manual_key("nama spasi", "sk-tinyfish-abcdefgh").is_err());
        s.add_manual_key("x", "sk-tinyfish-abcdefgh").unwrap();
        assert!(s.add_manual_key("x", "sk-tinyfish-lainnya1").unwrap_err().to_string().contains("sudah dipakai"));
        assert!(s.add_manual_key("y", "sk-tinyfish-abcdefgh").unwrap_err().to_string().contains("sudah terdaftar"));
    }

    #[test]
    fn pindah_dan_nonaktif() {
        let s = Store::in_memory().unwrap();
        s.sync_env_keys(&env(&["a", "b", "c", "d"])).unwrap();
        s.move_upstream_key("d", 2).unwrap();
        assert_eq!(names(&s), ["a", "d", "b", "c"]);
        s.move_upstream_key("a", 99).unwrap();
        assert_eq!(names(&s), ["d", "b", "c", "a"]);
        s.set_upstream_enabled("b", false).unwrap();
        assert!(!s.list_upstream_keys().unwrap()[1].enabled);
        assert!(s.set_upstream_enabled("zz", false).is_err());
    }
}
