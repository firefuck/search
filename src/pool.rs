//! Kumpulan kunci TinyFish: urutan fallback, jeda setelah gagal, dan saldo terakhir.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::upstream::{UpstreamClient, UpstreamError};

/// Lingkup jeda: seluruh kunci, atau satu kelompok layanan saja (misalnya kuota gratis
/// search habis, tapi agent di kunci yang sama masih bisa dipakai).
const ALL: &str = "*";

pub struct KeyPool {
    clients: RwLock<Vec<Arc<UpstreamClient>>>,
    state: Mutex<PoolState>,
    cooldown: Duration,
    min_balance: f64,
    paid_groups: Vec<String>,
}

#[derive(Default)]
struct PoolState {
    /// (kunci, lingkup) -> sampai kapan diistirahatkan, beserta alasannya.
    cooldowns: HashMap<(String, String), (Instant, String)>,
    balances: HashMap<String, f64>,
}

/// Status satu kunci untuk ditampilkan ke admin.
#[derive(Debug, Clone, serde::Serialize)]
pub struct KeyStatus {
    pub name: String,
    pub balance_usd: Option<f64>,
    pub resting: Vec<RestInfo>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RestInfo {
    pub scope: String,
    pub seconds_left: u64,
    pub reason: String,
}

/// Apa yang dilakukan gateway setelah sebuah kunci gagal.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Hasil dikembalikan apa adanya ke agen.
    Final,
    /// Kunci diistirahatkan (selama `rest`, untuk `scope`) dan kunci berikutnya dicoba.
    Fallback { scope: Scope, rest: Duration, reason: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Scope {
    Key,
    Group,
}

impl KeyPool {
    pub fn new(clients: Vec<Arc<UpstreamClient>>, cooldown: Duration, min_balance: f64, paid_groups: Vec<String>) -> Self {
        KeyPool { clients: RwLock::new(clients), state: Mutex::new(PoolState::default()), cooldown, min_balance, paid_groups }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Kunci aktif saat ini, dalam urutan fallback.
    pub fn clients(&self) -> Vec<Arc<UpstreamClient>> {
        self.clients.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Ganti daftar kunci (setelah kunci ditambah, diurutkan ulang, dimatikan atau dihapus).
    pub fn set_clients(&self, clients: Vec<Arc<UpstreamClient>>) {
        *self.clients.write().unwrap_or_else(|e| e.into_inner()) = clients;
    }

    pub fn get(&self, name: &str) -> Option<Arc<UpstreamClient>> {
        self.clients().into_iter().find(|c| c.name == name)
    }

    /// Urutan kunci untuk panggilan baru di kelompok `group`. Kunci yang sedang
    /// istirahat atau saldonya di bawah batas ditaruh di belakang, bukan dibuang: kalau
    /// semua kunci bermasalah, tetap dicoba daripada langsung menolak.
    pub fn order_for(&self, group: &str) -> Vec<Arc<UpstreamClient>> {
        let now = Instant::now();
        let st = self.state();
        let paid = self.paid_groups.iter().any(|g| g == group);
        let mut ready = Vec::new();
        let mut later = Vec::new();
        for c in &self.clients() {
            let resting = [ALL, group].iter().any(|scope| {
                st.cooldowns.get(&(c.name.clone(), scope.to_string())).is_some_and(|(until, _)| *until > now)
            });
            let poor = paid && st.balances.get(&c.name).is_some_and(|b| *b < self.min_balance);
            if resting || poor {
                later.push(c.clone());
            } else {
                ready.push(c.clone());
            }
        }
        ready.extend(later);
        ready
    }

    pub fn rest(&self, key: &str, group: &str, verdict: &Verdict) {
        if let Verdict::Fallback { scope, rest, reason } = verdict {
            let scope = match scope {
                Scope::Key => ALL.to_string(),
                Scope::Group => group.to_string(),
            };
            tracing::warn!(kunci = key, lingkup = %scope, detik = rest.as_secs(), alasan = %reason, "kunci diistirahatkan");
            self.state().cooldowns.insert((key.to_string(), scope), (Instant::now() + *rest, reason.clone()));
        }
    }

    /// Panggilan sukses: jeda kunci untuk kelompok ini dihapus.
    pub fn healthy(&self, key: &str, group: &str) {
        let mut st = self.state();
        st.cooldowns.remove(&(key.to_string(), group.to_string()));
        st.cooldowns.remove(&(key.to_string(), ALL.to_string()));
    }

    pub fn set_balance(&self, key: &str, balance: f64) {
        self.state().balances.insert(key.to_string(), balance);
    }

    pub fn status(&self) -> Vec<KeyStatus> {
        let now = Instant::now();
        let st = self.state();
        self.clients()
            .iter()
            .map(|c| KeyStatus {
                name: c.name.clone(),
                balance_usd: st.balances.get(&c.name).copied(),
                resting: st
                    .cooldowns
                    .iter()
                    .filter(|((k, _), (until, _))| k == &c.name && *until > now)
                    .map(|((_, scope), (until, reason))| RestInfo {
                        scope: scope.clone(),
                        seconds_left: until.duration_since(now).as_secs(),
                        reason: reason.clone(),
                    })
                    .collect(),
            })
            .collect()
    }

    /// Nilai kegagalan HTTP/transport dari TinyFish.
    pub fn judge_error(&self, err: &UpstreamError, read_only: bool) -> Verdict {
        let fb = |scope, rest, reason: String| Verdict::Fallback { scope, rest, reason };
        match err {
            UpstreamError::Connect(_) => fb(Scope::Key, self.cooldown, "tidak terjangkau".into()),
            UpstreamError::Transport(_) | UpstreamError::Protocol(_) if read_only => {
                fb(Scope::Key, self.cooldown, err.to_string())
            }
            UpstreamError::Transport(_) | UpstreamError::Protocol(_) => Verdict::Final,
            UpstreamError::Http { status, retry_after, body } => {
                let code = crate::tools::find_known_code(body);
                self.judge_code(Some(*status), code.as_deref(), *retry_after, read_only)
            }
            UpstreamError::Rpc { message, data, .. } => {
                let text = format!("{message} {}", data.as_ref().map(|d| d.to_string()).unwrap_or_default());
                let code = crate::tools::find_known_code(&text);
                self.judge_code(None, code.as_deref(), None, read_only)
            }
        }
    }

    /// Nilai kode error TinyFish (dari HTTP atau dari hasil tool yang `isError`).
    pub fn judge_code(&self, status: Option<u16>, code: Option<&str>, retry_after: Option<u64>, read_only: bool) -> Verdict {
        let fb = |scope, rest, reason: &str| Verdict::Fallback { scope, rest, reason: reason.to_string() };
        let wait = retry_after.map(Duration::from_secs);
        match code {
            Some("MISSING_API_KEY" | "INVALID_API_KEY" | "UNAUTHORIZED") => {
                fb(Scope::Key, self.cooldown.max(Duration::from_secs(3600)), "kunci ditolak")
            }
            Some("INSUFFICIENT_CREDITS" | "BILLING_REJECTED") => fb(Scope::Key, self.cooldown, "saldo habis"),
            Some("FORBIDDEN") => fb(Scope::Group, self.cooldown, "akses ditolak"),
            Some("FREE_ALLOWANCE_EXHAUSTED" | "DAILY_LIMIT_EXCEEDED") => {
                fb(Scope::Group, until_utc_midnight(), "kuota gratis harian habis")
            }
            Some("RATE_LIMIT_EXCEEDED") => {
                fb(Scope::Group, wait.unwrap_or(Duration::from_secs(60)), "kena batas kecepatan")
            }
            Some("BACKEND_UNAVAILABLE" | "SERVICE_BUSY") => {
                fb(Scope::Key, wait.unwrap_or(self.cooldown), "layanan TinyFish sibuk")
            }
            Some("INTERNAL_ERROR") if read_only => fb(Scope::Key, self.cooldown, "error server TinyFish"),
            Some(_) => Verdict::Final,
            None => match status {
                Some(401) => fb(Scope::Key, self.cooldown.max(Duration::from_secs(3600)), "kunci ditolak"),
                Some(402) => fb(Scope::Key, self.cooldown, "saldo habis"),
                Some(403) => fb(Scope::Group, self.cooldown, "akses ditolak"),
                Some(429) => fb(Scope::Group, wait.unwrap_or(Duration::from_secs(60)), "kena batas kecepatan"),
                Some(502..=504) => fb(Scope::Key, wait.unwrap_or(self.cooldown), "layanan TinyFish sibuk"),
                Some(500) if read_only => fb(Scope::Key, self.cooldown, "error server TinyFish"),
                _ => Verdict::Final,
            },
        }
    }
}

/// Sisa waktu sampai 00:00 UTC berikutnya, saat kuota gratis harian direset.
pub fn until_utc_midnight() -> Duration {
    let now = chrono::Utc::now();
    let tomorrow = (now.date_naive() + chrono::Days::new(1)).and_hms_opt(0, 0, 5).expect("jam valid");
    let secs = (tomorrow.and_utc() - now).num_seconds().max(60);
    Duration::from_secs(secs as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool() -> KeyPool {
        let http = reqwest::Client::new();
        let clients = ["a", "b", "c"]
            .iter()
            .map(|n| Arc::new(UpstreamClient::new(n.to_string(), "k".into(), "http://x".into(), http.clone())))
            .collect();
        KeyPool::new(clients, Duration::from_secs(300), 2.0, vec!["agent".into()])
    }

    fn names(v: Vec<Arc<UpstreamClient>>) -> Vec<String> {
        v.into_iter().map(|c| c.name.clone()).collect()
    }

    #[test]
    fn kunci_istirahat_pindah_ke_belakang() {
        let p = pool();
        let v = p.judge_code(Some(402), None, None, false);
        p.rest("a", "agent", &v);
        assert_eq!(names(p.order_for("agent")), ["b", "c", "a"]);
        p.healthy("a", "agent");
        assert_eq!(names(p.order_for("agent")), ["a", "b", "c"]);
    }

    #[test]
    fn jeda_per_kelompok_tidak_ganggu_kelompok_lain() {
        let p = pool();
        let v = p.judge_code(Some(402), Some("FREE_ALLOWANCE_EXHAUSTED"), None, true);
        p.rest("a", "search", &v);
        assert_eq!(names(p.order_for("search")), ["b", "c", "a"]);
        assert_eq!(names(p.order_for("agent")), ["a", "b", "c"]);
    }

    #[test]
    fn saldo_rendah_hanya_untuk_layanan_berbayar() {
        let p = pool();
        p.set_balance("a", 1.5);
        assert_eq!(names(p.order_for("agent")), ["b", "c", "a"]);
        assert_eq!(names(p.order_for("search")), ["a", "b", "c"]);
    }

    #[test]
    fn input_salah_tidak_fallback() {
        let p = pool();
        assert_eq!(p.judge_code(Some(400), Some("INVALID_INPUT"), None, false), Verdict::Final);
        assert_eq!(p.judge_code(Some(500), None, None, false), Verdict::Final);
        assert!(matches!(p.judge_code(Some(500), None, None, true), Verdict::Fallback { .. }));
    }

    #[test]
    fn retry_after_dipakai() {
        let p = pool();
        match p.judge_code(Some(429), None, Some(7), false) {
            Verdict::Fallback { rest, scope, .. } => {
                assert_eq!(rest, Duration::from_secs(7));
                assert_eq!(scope, Scope::Group);
            }
            v => panic!("{v:?}"),
        }
    }

    #[test]
    fn tengah_malam_utc_di_masa_depan() {
        let d = until_utc_midnight();
        assert!(d.as_secs() >= 60 && d.as_secs() <= 86_405);
    }
}
