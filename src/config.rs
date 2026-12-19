//! Konfigurasi gateway, dibaca dari file TOML. Kunci TinyFish asli tidak pernah ditulis
//! di file ini: tiap kunci menyebut nama variabel lingkungan (biasanya dari `.env`).

use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub upstream: Upstream,
    #[serde(default)]
    pub fallback: Fallback,
    #[serde(default)]
    pub server: Server,
    #[serde(default)]
    pub tools: Tools,
    #[serde(default)]
    pub storage: Storage,
    /// Harga per tool/kelompok dalam USD, menimpa default di `pricing.rs`.
    #[serde(default)]
    pub harga: std::collections::BTreeMap<String, crate::pricing::Price>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upstream {
    /// Endpoint MCP resmi TinyFish.
    #[serde(default = "default_mcp_url")]
    pub url: String,
    /// Endpoint REST untuk membaca saldo wallet tiap kunci.
    #[serde(default = "default_wallet_url")]
    pub wallet_url: String,
    /// Batas waktu satu panggilan ke TinyFish. Otomasi sinkron bisa lama.
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// Urutan di sini adalah urutan fallback: kunci pertama adalah kunci utama.
    #[serde(default)]
    pub keys: Vec<UpstreamKey>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstreamKey {
    /// Nama pendek yang muncul di log dan dashboard, misalnya "utama".
    pub name: String,
    /// Nama variabel lingkungan yang berisi kunci TinyFish.
    pub env: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fallback {
    /// Lama kunci diistirahatkan setelah gagal (401, 402, 403, 429, 5xx, tidak terjangkau).
    #[serde(default = "default_cooldown")]
    pub cooldown_secs: u64,
    /// Kunci dilewati untuk layanan berbayar kalau saldonya di bawah angka ini (USD).
    #[serde(default = "default_min_balance")]
    pub min_balance_usd: f64,
    /// Seberapa sering saldo tiap kunci dibaca ulang.
    #[serde(default = "default_wallet_refresh")]
    pub wallet_refresh_secs: u64,
    /// Kelompok layanan yang memotong saldo. Search dan fetch gratis di Hobby.
    #[serde(default = "default_paid_groups")]
    pub paid_groups: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    #[serde(default = "default_listen")]
    pub listen: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tools {
    /// Tool yang tidak pernah diteruskan, untuk semua kunci agen.
    #[serde(default = "default_blocked")]
    pub blocked: Vec<String>,
    /// Lama daftar tool dari TinyFish disimpan sebelum diambil ulang.
    #[serde(default = "default_tools_cache")]
    pub cache_secs: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Storage {
    #[serde(default = "default_db")]
    pub path: String,
}

fn default_mcp_url() -> String {
    "https://agent.tinyfish.ai/mcp".into()
}
fn default_wallet_url() -> String {
    "https://agent.tinyfish.ai/v1/wallet".into()
}
fn default_timeout() -> u64 {
    600
}
fn default_cooldown() -> u64 {
    300
}
fn default_min_balance() -> f64 {
    2.0
}
fn default_wallet_refresh() -> u64 {
    300
}
fn default_paid_groups() -> Vec<String> {
    ["agent", "research", "monitor", "dataset", "browser"].iter().map(|s| s.to_string()).collect()
}
fn default_listen() -> String {
    "127.0.0.1:8787".into()
}
fn default_blocked() -> Vec<String> {
    vec!["top_up_wallet".into()]
}
fn default_tools_cache() -> u64 {
    600
}
fn default_db() -> String {
    "gateway.db".into()
}

impl Default for Upstream {
    fn default() -> Self {
        Upstream {
            url: default_mcp_url(),
            wallet_url: default_wallet_url(),
            timeout_secs: default_timeout(),
            keys: Vec::new(),
        }
    }
}
impl Default for Fallback {
    fn default() -> Self {
        Fallback {
            cooldown_secs: default_cooldown(),
            min_balance_usd: default_min_balance(),
            wallet_refresh_secs: default_wallet_refresh(),
            paid_groups: default_paid_groups(),
        }
    }
}
impl Default for Server {
    fn default() -> Self {
        Server { listen: default_listen() }
    }
}
impl Default for Tools {
    fn default() -> Self {
        Tools { blocked: default_blocked(), cache_secs: default_tools_cache() }
    }
}
impl Default for Storage {
    fn default() -> Self {
        Storage { path: default_db() }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("tidak bisa membaca config {}", path.display()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Config> {
        let mut cfg: Config = toml::from_str(text).context("config TOML tidak valid")?;
        // top_up_wallet selalu diblok, apa pun isi config.
        if !cfg.tools.blocked.iter().any(|t| t == "top_up_wallet") {
            cfg.tools.blocked.push("top_up_wallet".into());
        }
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        if self.upstream.keys.is_empty() {
            bail!("config: [[upstream.keys]] kosong, minimal satu kunci TinyFish");
        }
        let mut seen = std::collections::HashSet::new();
        for k in &self.upstream.keys {
            if k.name.trim().is_empty() {
                bail!("config: nama kunci upstream tidak boleh kosong");
            }
            if !seen.insert(k.name.as_str()) {
                bail!("config: nama kunci upstream '{}' dipakai dua kali", k.name);
            }
        }
        Ok(())
    }

    /// Ambil nilai kunci asli dari lingkungan. Kunci yang variabelnya kosong dilewati
    /// dengan peringatan, supaya gateway tetap jalan dengan kunci yang ada.
    pub fn resolve_keys(&self) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        for k in &self.upstream.keys {
            match std::env::var(&k.env) {
                Ok(v) if !v.trim().is_empty() => out.push((k.name.clone(), v.trim().to_string())),
                _ => tracing::warn!(kunci = %k.name, env = %k.env, "variabel kunci kosong, dilewati"),
            }
        }
        if out.is_empty() {
            bail!("tidak ada kunci TinyFish yang terisi di lingkungan (.env)");
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_up_selalu_diblok() {
        let cfg = Config::parse(
            r#"
            [tools]
            blocked = []
            [[upstream.keys]]
            name = "utama"
            env = "K1"
            "#,
        )
        .unwrap();
        assert!(cfg.tools.blocked.contains(&"top_up_wallet".to_string()));
        assert_eq!(cfg.upstream.url, "https://agent.tinyfish.ai/mcp");
    }

    #[test]
    fn nama_kunci_ganda_ditolak() {
        let err = Config::parse(
            r#"
            [[upstream.keys]]
            name = "a"
            env = "K1"
            [[upstream.keys]]
            name = "a"
            env = "K2"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("dua kali"));
    }

    #[test]
    fn tanpa_kunci_ditolak() {
        assert!(Config::parse("").is_err());
    }
}
