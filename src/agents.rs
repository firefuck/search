//! Kunci gateway per agen, izin tool, limit request dan log panggilan.
//!
//! Kunci agen hanya disimpan sebagai hash SHA-256; nilai aslinya tampil sekali saat dibuat.

use anyhow::{anyhow, bail, Result};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::store::{now, Store};

pub const KEY_PREFIX: &str = "sgw_";

#[derive(Debug, Clone, Serialize)]
pub struct Agent {
    pub id: i64,
    pub name: String,
    pub prefix: String,
    /// `None` = semua tool boleh.
    pub allowed_tools: Option<Vec<String>>,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Window {
    Minute,
    Hour,
    Day,
    Month,
}

impl Window {
    pub fn parse(s: &str) -> Result<Window> {
        Ok(match s {
            "menit" | "minute" => Window::Minute,
            "jam" | "hour" => Window::Hour,
            "hari" | "day" => Window::Day,
            "bulan" | "month" => Window::Month,
            _ => bail!("jendela '{s}' tidak dikenal; pakai menit, jam, hari atau bulan"),
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Window::Minute => "menit",
            Window::Hour => "jam",
            Window::Day => "hari",
            Window::Month => "bulan",
        }
    }

    /// Panjang jendela bergulir dalam detik. "Bulan" = 30 hari.
    pub fn secs(self) -> i64 {
        match self {
            Window::Minute => 60,
            Window::Hour => 3600,
            Window::Day => 86_400,
            Window::Month => 30 * 86_400,
        }
    }

    pub const ALL: [Window; 4] = [Window::Minute, Window::Hour, Window::Day, Window::Month];
}

#[derive(Debug, Clone, Serialize)]
pub struct Limit {
    pub id: i64,
    pub agent: String,
    /// `*`, `group:<kelompok>`, atau nama tool.
    pub scope: String,
    pub window: Window,
    pub max_requests: Option<i64>,
    pub max_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CallRow {
    pub id: i64,
    pub ts: i64,
    pub agent: String,
    pub tool: String,
    pub upstream_key: Option<String>,
    pub status: String,
    pub duration_ms: Option<i64>,
    pub note: Option<String>,
    pub cost_usd: f64,
    pub cost_final: bool,
}

pub fn hash_key(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

pub fn generate_key() -> String {
    format!("{KEY_PREFIX}{}", hex::encode(rand::random::<[u8; 20]>()))
}

/// Cocokkan pola izin/limit dengan tool: `*`, `group:<kelompok>`, atau nama persis.
pub fn scope_matches(scope: &str, tool: &str) -> bool {
    scope == "*"
        || scope == tool
        || scope.strip_prefix("group:").is_some_and(|g| g == crate::tools::group(tool))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

impl Store {
    /// Buat kunci agen baru. Mengembalikan kunci asli, yang tidak bisa dibaca lagi nanti.
    pub fn create_agent(&self, name: &str, allowed_tools: Option<Vec<String>>) -> Result<String> {
        if !valid_name(name) {
            bail!("nama agen hanya boleh huruf, angka, '-', '_' dan '.'");
        }
        let key = generate_key();
        let tools = allowed_tools.map(|t| serde_json::to_string(&t)).transpose()?;
        self.conn()
            .execute(
                "INSERT INTO agent_keys (name, key_hash, prefix, allowed_tools, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![name, hash_key(&key), &key[..KEY_PREFIX.len() + 6], tools, now()],
            )
            .map_err(|e| match e {
                rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation => {
                    anyhow!("agen '{name}' sudah ada")
                }
                e => e.into(),
            })?;
        Ok(key)
    }

    /// Ganti kunci agen tanpa mengubah limit dan lognya.
    pub fn rotate_agent(&self, name: &str) -> Result<String> {
        let key = generate_key();
        let n = self.conn().execute(
            "UPDATE agent_keys SET key_hash = ?1, prefix = ?2, revoked_at = NULL WHERE name = ?3",
            params![hash_key(&key), &key[..KEY_PREFIX.len() + 6], name],
        )?;
        if n == 0 {
            bail!("agen '{name}' tidak ada");
        }
        Ok(key)
    }

    pub fn revoke_agent(&self, name: &str) -> Result<()> {
        let n = self.conn().execute(
            "UPDATE agent_keys SET revoked_at = ?1 WHERE name = ?2 AND revoked_at IS NULL",
            params![now(), name],
        )?;
        if n == 0 {
            bail!("agen '{name}' tidak ada atau sudah dicabut");
        }
        Ok(())
    }

    pub fn set_agent_tools(&self, name: &str, allowed_tools: Option<Vec<String>>) -> Result<()> {
        let tools = allowed_tools.map(|t| serde_json::to_string(&t)).transpose()?;
        let n = self.conn().execute("UPDATE agent_keys SET allowed_tools = ?1 WHERE name = ?2", params![tools, name])?;
        if n == 0 {
            bail!("agen '{name}' tidak ada");
        }
        Ok(())
    }

    fn row_to_agent(r: &rusqlite::Row) -> rusqlite::Result<Agent> {
        let tools: Option<String> = r.get(3)?;
        Ok(Agent {
            id: r.get(0)?,
            name: r.get(1)?,
            prefix: r.get(2)?,
            allowed_tools: tools.and_then(|t| serde_json::from_str(&t).ok()),
            created_at: r.get(4)?,
            revoked_at: r.get(5)?,
        })
    }

    /// Agen aktif pemilik kunci ini.
    pub fn agent_by_key(&self, key: &str) -> Result<Option<Agent>> {
        if !key.starts_with(KEY_PREFIX) {
            return Ok(None);
        }
        Ok(self
            .conn()
            .query_row(
                "SELECT id, name, prefix, allowed_tools, created_at, revoked_at FROM agent_keys
                 WHERE key_hash = ?1 AND revoked_at IS NULL",
                [hash_key(key)],
                Self::row_to_agent,
            )
            .optional()?)
    }

    pub fn agent_by_name(&self, name: &str) -> Result<Option<Agent>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id, name, prefix, allowed_tools, created_at, revoked_at FROM agent_keys WHERE name = ?1",
                [name],
                Self::row_to_agent,
            )
            .optional()?)
    }

    pub fn list_agents(&self) -> Result<Vec<Agent>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, name, prefix, allowed_tools, created_at, revoked_at FROM agent_keys ORDER BY revoked_at IS NOT NULL, name",
        )?;
        let rows = st.query_map([], Self::row_to_agent)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Pasang atau ganti limit request. `max_requests = None` menghapus limit request.
    pub fn set_request_limit(&self, agent: &str, scope: &str, window: Window, max_requests: Option<i64>) -> Result<()> {
        self.set_limit_column(agent, scope, window, "max_requests", max_requests.map(rusqlite::types::Value::Integer))
    }

    /// Pasang atau ganti limit biaya (USD). `None` menghapus limit biaya.
    pub fn set_usd_limit(&self, agent: &str, scope: &str, window: Window, max_usd: Option<f64>) -> Result<()> {
        self.set_limit_column(agent, scope, window, "max_usd", max_usd.map(rusqlite::types::Value::Real))
    }

    fn set_limit_column(
        &self,
        agent: &str,
        scope: &str,
        window: Window,
        column: &str,
        value: Option<rusqlite::types::Value>,
    ) -> Result<()> {
        if !valid_scope(scope) {
            bail!("lingkup '{scope}' tidak valid; pakai *, group:<layanan>, atau nama tool");
        }
        let a = self.agent_by_name(agent)?.ok_or_else(|| anyhow!("agen '{agent}' tidak ada"))?;
        let conn = self.conn();
        conn.execute(
            &format!(
                "INSERT INTO limits (agent_id, scope, window, {column}) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (agent_id, scope, window) DO UPDATE SET {column} = excluded.{column}"
            ),
            params![a.id, scope, window.as_str(), value],
        )?;
        conn.execute("DELETE FROM limits WHERE max_requests IS NULL AND max_usd IS NULL AND agent_id = ?1", [a.id])?;
        Ok(())
    }

    pub fn list_limits(&self, agent: Option<&str>) -> Result<Vec<Limit>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT l.id, a.name, l.scope, l.window, l.max_requests, l.max_usd FROM limits l JOIN agent_keys a ON a.id = l.agent_id
             WHERE (?1 IS NULL OR a.name = ?1) ORDER BY a.name, l.scope, l.window",
        )?;
        let rows = st
            .query_map([agent], |r| {
                let w: String = r.get(3)?;
                Ok(Limit {
                    id: r.get(0)?,
                    agent: r.get(1)?,
                    scope: r.get(2)?,
                    window: Window::parse(&w).unwrap_or(Window::Day),
                    max_requests: r.get(4)?,
                    max_usd: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Periksa limit request dan biaya lalu, kalau lolos, catat panggilan sebagai
    /// "berjalan" dengan perkiraan biayanya. Pemeriksaan dan pencatatan terjadi dalam
    /// satu kunci basis data, jadi dua panggilan serentak tidak bisa sama-sama lolos
    /// melewati batas.
    pub fn admit(&self, agent: &Agent, tool: &str, estimate_usd: f64) -> Result<Admission> {
        let conn = self.conn();
        let t = now();
        let limits: Vec<(String, String, Option<i64>, Option<f64>)> = {
            let mut st = conn.prepare("SELECT scope, window, max_requests, max_usd FROM limits WHERE agent_id = ?1")?;
            let rows = st.query_map([agent.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut rejection = None;
        for (scope, window, max_req, max_usd) in limits {
            if !scope_matches(&scope, tool) {
                continue;
            }
            let window = Window::parse(&window)?;
            let since = t - window.secs();
            let (count, oldest, spent): (i64, Option<i64>, f64) = conn.query_row(
                &format!(
                    "SELECT COUNT(*), MIN(ts), COALESCE(SUM(cost_usd), 0) FROM calls
                     WHERE agent = ?1 AND ts > ?2 AND status != 'ditolak' AND {}",
                    scope_sql(&scope)
                ),
                params![agent.name, since, scope_arg(&scope)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let retry = oldest.map(|o| (o + window.secs() - t).max(1)).unwrap_or(window.secs());
            if let Some(max) = max_req {
                if count >= max {
                    rejection = Some(format!(
                        "Limit tercapai: {max} request per {} untuk {} (agen {}). Coba lagi dalam {}.",
                        window.as_str(),
                        describe_scope(&scope),
                        agent.name,
                        human_secs(retry)
                    ));
                    break;
                }
            }
            // Limit biaya hanya menahan panggilan yang memang berbayar, supaya agen tetap
            // bisa mengecek run yang sudah berjalan walau anggarannya habis.
            if let Some(max) = max_usd {
                if estimate_usd > 0.0 && spent + estimate_usd > max + 1e-9 {
                    rejection = Some(format!(
                        "Limit biaya tercapai: ${max:.2} per {} untuk {} (agen {}). Terpakai sekitar ${spent:.2}, \
                         perkiraan panggilan ini ${estimate_usd:.2}.",
                        window.as_str(),
                        describe_scope(&scope),
                        agent.name
                    ));
                    break;
                }
            }
        }
        if let Some(reason) = rejection {
            drop(conn);
            self.log_rejected(&agent.name, tool, &reason)?;
            return Ok(Admission::Rejected(reason));
        }
        conn.execute(
            "INSERT INTO calls (ts, agent, tool, grp, status, cost_usd) VALUES (?1, ?2, ?3, ?4, 'berjalan', ?5)",
            params![t, agent.name, tool, crate::tools::group(tool), estimate_usd],
        )?;
        Ok(Admission::Admitted(conn.last_insert_rowid()))
    }

    /// Perkiraan biaya agen di jendela waktu.
    pub fn spend(&self, agent: &str, scope: &str, window: Window) -> Result<f64> {
        let since = now() - window.secs();
        Ok(self.conn().query_row(
            &format!(
                "SELECT COALESCE(SUM(cost_usd), 0) FROM calls WHERE agent = ?1 AND ts > ?2 AND status != 'ditolak' AND {}",
                scope_sql(scope)
            ),
            params![agent, since, scope_arg(scope)],
            |r| r.get(0),
        )?)
    }

    /// Ganti perkiraan biaya dengan biaya sebenarnya di baris panggilan yang membuat
    /// sumber daya ini (run, sesi browser, dataset).
    pub fn apply_actual(
        &self,
        pricing: &crate::pricing::Pricing,
        resource_id: &str,
        actual: &crate::pricing::Actual,
        is_final: bool,
    ) -> Result<bool> {
        let conn = self.conn();
        let rows: Vec<(i64, String, bool)> = {
            let mut st = conn.prepare("SELECT id, tool, cost_final FROM calls WHERE resource_id = ?1 AND status = 'ok' ORDER BY id")?;
            let rows = st.query_map([resource_id], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        // Baris pembuat = baris pertama yang tool-nya berharga variabel untuk jenis angka ini.
        let creator = rows.into_iter().find(|(_, tool, _)| {
            pricing.price_for(tool, None).is_some_and(|p| match actual {
                crate::pricing::Actual::Steps(_) => p.per_step > 0.0,
                crate::pricing::Actual::Minutes(_) => p.per_minute > 0.0,
                crate::pricing::Actual::Rows(_) => p.per_row > 0.0,
            })
        });
        let Some((id, tool, already_final)) = creator else { return Ok(false) };
        if already_final {
            return Ok(false);
        }
        let Some(cost) = pricing.actual(&tool, None, actual) else { return Ok(false) };
        conn.execute(
            "UPDATE calls SET cost_usd = ?1, cost_final = ?2 WHERE id = ?3",
            params![cost, is_final as i64, id],
        )?;
        Ok(true)
    }

    pub fn log_rejected(&self, agent: &str, tool: &str, reason: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO calls (ts, agent, tool, grp, status, note) VALUES (?1, ?2, ?3, ?4, 'ditolak', ?5)",
            params![now(), agent, tool, crate::tools::group(tool), reason],
        )?;
        Ok(())
    }

    pub fn finish_call(
        &self,
        call_id: i64,
        upstream_key: Option<&str>,
        ok: bool,
        duration_ms: i64,
        note: Option<&str>,
        resource_id: Option<&str>,
    ) -> Result<()> {
        self.conn().execute(
            "UPDATE calls SET upstream_key = ?1, status = ?2, duration_ms = ?3, note = ?4, resource_id = ?5 WHERE id = ?6",
            params![upstream_key, if ok { "ok" } else { "error" }, duration_ms, note, resource_id, call_id],
        )?;
        Ok(())
    }

    pub fn recent_calls(&self, agent: Option<&str>, limit: i64) -> Result<Vec<CallRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, ts, agent, tool, upstream_key, status, duration_ms, note, cost_usd, cost_final FROM calls
             WHERE (?1 IS NULL OR agent = ?1) ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = st
            .query_map(params![agent, limit], |r| {
                Ok(CallRow {
                    id: r.get(0)?,
                    ts: r.get(1)?,
                    agent: r.get(2)?,
                    tool: r.get(3)?,
                    upstream_key: r.get(4)?,
                    status: r.get(5)?,
                    duration_ms: r.get(6)?,
                    note: r.get(7)?,
                    cost_usd: r.get(8)?,
                    cost_final: r.get::<_, i64>(9)? != 0,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Jumlah panggilan agen di jendela waktu, untuk ringkasan pemakaian.
    pub fn count_calls(&self, agent: &str, scope: &str, window: Window) -> Result<i64> {
        let since = now() - window.secs();
        Ok(self.conn().query_row(
            &format!(
                "SELECT COUNT(*) FROM calls WHERE agent = ?1 AND ts > ?2 AND status != 'ditolak' AND {}",
                scope_sql(scope)
            ),
            params![agent, since, scope_arg(scope)],
            |r| r.get(0),
        )?)
    }
}

pub enum Admission {
    Admitted(i64),
    Rejected(String),
}

/// Potongan SQL untuk lingkup limit; parameter ketiga query diisi `scope_arg`.
pub(crate) fn scope_sql(scope: &str) -> &'static str {
    if scope == "*" {
        "(?3 IS NULL OR 1)"
    } else if scope.starts_with("group:") {
        "grp = ?3"
    } else {
        "tool = ?3"
    }
}

pub(crate) fn scope_arg(scope: &str) -> Option<String> {
    if scope == "*" {
        None
    } else {
        Some(scope.strip_prefix("group:").unwrap_or(scope).to_string())
    }
}

pub fn describe_scope(scope: &str) -> String {
    if scope == "*" {
        "semua tool".into()
    } else if let Some(g) = scope.strip_prefix("group:") {
        format!("layanan {g}")
    } else {
        format!("tool {scope}")
    }
}

pub fn human_secs(s: i64) -> String {
    if s < 120 {
        format!("{s} detik")
    } else if s < 7200 {
        format!("{} menit", (s + 59) / 60)
    } else if s < 2 * 86_400 {
        format!("{} jam", (s + 3599) / 3600)
    } else {
        format!("{} hari", (s + 86_399) / 86_400)
    }
}

fn valid_scope(scope: &str) -> bool {
    scope == "*"
        || scope.strip_prefix("group:").is_some_and(|g| !g.is_empty())
        || (!scope.is_empty() && scope.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// Apakah agen boleh memakai tool ini menurut daftar izinnya.
pub fn tool_allowed(agent: &Agent, tool: &str) -> bool {
    match &agent.allowed_tools {
        None => true,
        Some(patterns) => patterns.iter().any(|p| scope_matches(p, tool)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kunci_disimpan_sebagai_hash() {
        let s = Store::in_memory().unwrap();
        let key = s.create_agent("clite", None).unwrap();
        assert!(key.starts_with("sgw_") && key.len() == 44);
        let a = s.agent_by_key(&key).unwrap().unwrap();
        assert_eq!(a.name, "clite");
        let stored: String = s.conn().query_row("SELECT key_hash FROM agent_keys", [], |r| r.get(0)).unwrap();
        assert_ne!(stored, key);
        assert!(s.agent_by_key("sgw_salah").unwrap().is_none());
        assert!(s.create_agent("clite", None).is_err());
        assert!(s.create_agent("nama spasi", None).is_err());
    }

    #[test]
    fn cabut_dan_putar_kunci() {
        let s = Store::in_memory().unwrap();
        let key = s.create_agent("hermes", None).unwrap();
        s.revoke_agent("hermes").unwrap();
        assert!(s.agent_by_key(&key).unwrap().is_none());
        let baru = s.rotate_agent("hermes").unwrap();
        assert!(s.agent_by_key(&baru).unwrap().is_some());
        assert!(s.agent_by_key(&key).unwrap().is_none());
    }

    #[test]
    fn izin_tool() {
        let s = Store::in_memory().unwrap();
        s.create_agent("a", Some(vec!["search".into(), "group:research".into()])).unwrap();
        let a = s.agent_by_name("a").unwrap().unwrap();
        assert!(tool_allowed(&a, "search"));
        assert!(tool_allowed(&a, "get_deep_research"));
        assert!(!tool_allowed(&a, "run_web_automation"));
    }

    #[test]
    fn limit_request_per_tool_dan_total() {
        let s = Store::in_memory().unwrap();
        s.create_agent("a", None).unwrap();
        let a = s.agent_by_name("a").unwrap().unwrap();
        s.set_request_limit("a", "search", Window::Day, Some(2)).unwrap();
        s.set_request_limit("a", "*", Window::Minute, Some(4)).unwrap();
        assert!(matches!(s.admit(&a, "search", 0.0).unwrap(), Admission::Admitted(_)));
        assert!(matches!(s.admit(&a, "search", 0.0).unwrap(), Admission::Admitted(_)));
        match s.admit(&a, "search", 0.0).unwrap() {
            Admission::Rejected(r) => assert!(r.contains("2 request per hari untuk tool search"), "{r}"),
            _ => panic!("harus ditolak"),
        }
        // Penolakan tidak ikut dihitung.
        assert!(matches!(s.admit(&a, "fetch_content", 0.0).unwrap(), Admission::Admitted(_)));
        assert!(matches!(s.admit(&a, "get_run", 0.0).unwrap(), Admission::Admitted(_)));
        assert!(matches!(s.admit(&a, "get_run", 0.0).unwrap(), Admission::Rejected(_)));
        assert_eq!(s.count_calls("a", "*", Window::Day).unwrap(), 4);
    }

    #[test]
    fn limit_per_kelompok_dan_hapus() {
        let s = Store::in_memory().unwrap();
        s.create_agent("a", None).unwrap();
        let a = s.agent_by_name("a").unwrap().unwrap();
        s.set_request_limit("a", "group:research", Window::Day, Some(1)).unwrap();
        assert!(matches!(s.admit(&a, "run_deep_research_async", 0.0).unwrap(), Admission::Admitted(_)));
        assert!(matches!(s.admit(&a, "get_deep_research", 0.0).unwrap(), Admission::Rejected(_)));
        assert!(matches!(s.admit(&a, "search", 0.0).unwrap(), Admission::Admitted(_)));
        s.set_request_limit("a", "group:research", Window::Day, None).unwrap();
        assert!(s.list_limits(Some("a")).unwrap().is_empty());
        assert!(matches!(s.admit(&a, "get_deep_research", 0.0).unwrap(), Admission::Admitted(_)));
    }

    #[test]
    fn panggilan_lama_keluar_dari_jendela() {
        let s = Store::in_memory().unwrap();
        s.create_agent("a", None).unwrap();
        let a = s.agent_by_name("a").unwrap().unwrap();
        s.set_request_limit("a", "*", Window::Minute, Some(1)).unwrap();
        s.conn()
            .execute("INSERT INTO calls (ts, agent, tool, grp, status) VALUES (?1, 'a', 'search', 'search', 'ok')", [now() - 61])
            .unwrap();
        assert!(matches!(s.admit(&a, "search", 0.0).unwrap(), Admission::Admitted(_)));
    }

    #[test]
    fn limit_biaya_menahan_perkiraan() {
        let s = Store::in_memory().unwrap();
        s.create_agent("a", None).unwrap();
        let a = s.agent_by_name("a").unwrap().unwrap();
        s.set_usd_limit("a", "*", Window::Day, Some(1.0)).unwrap();
        assert!(matches!(s.admit(&a, "run_web_automation_async", 0.4).unwrap(), Admission::Admitted(_)));
        assert!(matches!(s.admit(&a, "run_web_automation_async", 0.4).unwrap(), Admission::Admitted(_)));
        match s.admit(&a, "run_web_automation_async", 0.4).unwrap() {
            Admission::Rejected(r) => assert!(r.contains("Limit biaya tercapai: $1.00 per hari") && r.contains("$0.80"), "{r}"),
            _ => panic!("harus ditolak"),
        }
        // Panggilan gratis tetap boleh walau anggaran habis.
        assert!(matches!(s.admit(&a, "get_run", 0.0).unwrap(), Admission::Admitted(_)));
        assert!((s.spend("a", "*", Window::Day).unwrap() - 0.8).abs() < 1e-9);
    }

    #[test]
    fn limit_request_dan_biaya_di_baris_yang_sama() {
        let s = Store::in_memory().unwrap();
        s.create_agent("a", None).unwrap();
        s.set_request_limit("a", "*", Window::Day, Some(10)).unwrap();
        s.set_usd_limit("a", "*", Window::Day, Some(2.0)).unwrap();
        let l = s.list_limits(Some("a")).unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].max_requests, l[0].max_usd), (Some(10), Some(2.0)));
        s.set_request_limit("a", "*", Window::Day, None).unwrap();
        assert_eq!(s.list_limits(Some("a")).unwrap()[0].max_usd, Some(2.0));
        s.set_usd_limit("a", "*", Window::Day, None).unwrap();
        assert!(s.list_limits(Some("a")).unwrap().is_empty());
        assert!(s.set_usd_limit("a", "group:", Window::Day, Some(1.0)).is_err());
    }

    #[test]
    fn koreksi_biaya_ke_baris_pembuat() {
        use crate::pricing::{Actual, Pricing};
        let p = Pricing::new(&Default::default());
        let s = Store::in_memory().unwrap();
        s.create_agent("a", None).unwrap();
        let a = s.agent_by_name("a").unwrap().unwrap();
        let Admission::Admitted(c1) = s.admit(&a, "run_web_automation_async", 0.4).unwrap() else { panic!() };
        s.finish_call(c1, Some("utama"), true, 5, None, Some("run-1")).unwrap();
        let Admission::Admitted(c2) = s.admit(&a, "get_run", 0.0).unwrap() else { panic!() };
        s.finish_call(c2, Some("utama"), true, 5, None, Some("run-1")).unwrap();
        assert!(s.apply_actual(&p, "run-1", &Actual::Steps(5.0), true).unwrap());
        let log = s.recent_calls(Some("a"), 10).unwrap();
        assert_eq!(log[1].cost_usd, 0.08);
        assert!(log[1].cost_final);
        assert_eq!(log[0].cost_usd, 0.0);
        // Sudah final: angka berikutnya tidak mengubahnya lagi.
        assert!(!s.apply_actual(&p, "run-1", &Actual::Steps(50.0), true).unwrap());
    }

    #[test]
    fn teks_waktu() {
        assert_eq!(human_secs(30), "30 detik");
        assert_eq!(human_secs(600), "10 menit");
        assert_eq!(human_secs(10_000), "3 jam");
        assert_eq!(human_secs(3 * 86_400), "3 hari");
    }
}
