//! Inti gateway: menjawab pesan JSON-RPC MCP dari agen dan meneruskannya ke TinyFish
//! dengan fallback kunci, pin sumber daya ke kunci pembuatnya, dan blok tool.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use crate::config::Config;
use crate::pool::{KeyPool, Verdict};
use crate::store::Store;
use crate::tools::{self, ACCOUNT_ARG};
use crate::upstream::{UpstreamClient, UpstreamError};

pub const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

pub struct Gateway {
    http: reqwest::Client,
    /// Nilai kunci dari lingkungan, per nama kunci di config. Tidak disimpan di basis data.
    env_secrets: std::collections::HashMap<String, String>,
    pub cfg: Config,
    pub pool: KeyPool,
    pub pricing: crate::pricing::Pricing,
    pub store: Arc<Store>,
    tools_cache: Mutex<Option<(Instant, Vec<Value>)>>,
}

/// Hasil satu panggilan tool beserta kunci TinyFish yang menjawabnya.
#[derive(Debug, Clone)]
pub struct CallOutcome {
    pub result: Value,
    pub upstream_key: Option<String>,
}

impl CallOutcome {
    pub fn is_error(&self) -> bool {
        self.result.get("isError").and_then(Value::as_bool).unwrap_or(false)
    }
}

impl Gateway {
    pub fn new(cfg: Config, keys: Vec<(String, String)>, store: Arc<Store>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.upstream.timeout_secs))
            .connect_timeout(Duration::from_secs(15))
            .build()
            .expect("klien HTTP");
        let env_secrets: std::collections::HashMap<String, String> = keys.into_iter().collect();
        let listed: Vec<(String, String, Option<String>)> = cfg
            .upstream
            .keys
            .iter()
            .map(|k| (k.name.clone(), k.env.clone(), env_secrets.get(&k.name).cloned()))
            .collect();
        if let Err(e) = store.sync_env_keys(&listed) {
            tracing::error!("gagal menyamakan kunci config dengan basis data: {e}");
        }
        let pool = KeyPool::new(
            Vec::new(),
            Duration::from_secs(cfg.fallback.cooldown_secs),
            cfg.fallback.min_balance_usd,
            cfg.fallback.paid_groups.clone(),
        );
        let pricing = crate::pricing::Pricing::new(&cfg.harga);
        let gw = Gateway { http, env_secrets, cfg, pool, pricing, store, tools_cache: Mutex::new(None) };
        gw.reload_keys_now();
        gw
    }

    /// Gateway dengan kumpulan kunci yang sudah jadi (untuk tes). Tidak membaca daftar
    /// kunci dari basis data.
    pub fn with_pool(cfg: Config, pool: KeyPool, store: Arc<Store>) -> Self {
        let pricing = crate::pricing::Pricing::new(&cfg.harga);
        Gateway {
            http: reqwest::Client::new(),
            env_secrets: Default::default(),
            cfg,
            pool,
            pricing,
            store,
            tools_cache: Mutex::new(None),
        }
    }

    /// Bangun ulang daftar kunci aktif dari basis data, dalam urutan fallback. Klien
    /// yang kuncinya tidak berubah dipakai lagi, supaya sesi MCP-nya tetap.
    /// Mengembalikan true kalau nama atau urutan kunci berubah.
    fn reload_keys_now(&self) -> bool {
        let rows = match self.store.list_upstream_keys() {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("gagal membaca daftar kunci TinyFish: {e}");
                return false;
            }
        };
        let current = self.pool.clients();
        let mut next = Vec::new();
        for row in rows.into_iter().filter(|r| r.enabled) {
            let secret = match row.source.as_str() {
                "manual" => row.secret.clone(),
                _ => self.env_secrets.get(&row.name).cloned(),
            };
            let Some(secret) = secret else { continue };
            let client = current
                .iter()
                .find(|c| c.name == row.name && c.has_key(&secret))
                .cloned()
                .unwrap_or_else(|| {
                    Arc::new(UpstreamClient::new(row.name.clone(), secret, self.cfg.upstream.url.clone(), self.http.clone()))
                });
            next.push(client);
        }
        let changed = current.iter().map(|c| &c.name).ne(next.iter().map(|c| &c.name));
        self.pool.set_clients(next);
        changed
    }

    /// Muat ulang kunci setelah ditambah, diurutkan, dimatikan atau dihapus.
    pub async fn reload_keys(&self) {
        if self.reload_keys_now() {
            // Parameter `akun` di daftar tool menyebut nama kunci; ambil ulang.
            *self.tools_cache.lock().await = None;
            tracing::info!(
                kunci = %self.pool.clients().iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", "),
                "urutan kunci TinyFish diperbarui"
            );
        }
    }

    /// Muat ulang kunci berkala, supaya perubahan lewat perintah `upstream` ikut terbaca
    /// oleh server yang sedang jalan.
    pub fn spawn_reload_loop(self: &Arc<Self>) {
        let gw = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                gw.reload_keys().await;
            }
        });
    }

    /// Baca saldo semua kunci sekarang.
    pub async fn refresh_balances(&self) {
        let clients = self.pool.clients();
        let reads = clients.iter().map(|c| async move { (c.name.clone(), c.wallet_balance(&self.cfg.upstream.wallet_url).await) });
        for (name, balance) in futures::future::join_all(reads).await {
            if let Some(b) = balance {
                self.pool.set_balance(&name, b);
            }
        }
    }

    /// Jalankan pembacaan saldo berkala di latar belakang.
    pub fn spawn_balance_loop(self: &Arc<Self>) {
        let gw = Arc::clone(self);
        let every = Duration::from_secs(self.cfg.fallback.wallet_refresh_secs.max(30));
        tokio::spawn(async move {
            loop {
                gw.refresh_balances().await;
                tokio::time::sleep(every).await;
            }
        });
    }

    pub fn initialize_result(&self, params: &Value) -> Value {
        let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(SUPPORTED_VERSIONS[0]);
        let version = if SUPPORTED_VERSIONS.contains(&asked) { asked } else { SUPPORTED_VERSIONS[0] };
        json!({
            "protocolVersion": version,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "search-gateway", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Gateway ke layanan TinyFish (search, fetch, agent, research, monitor, dataset, browser). \
                Tool daftar dan saldo menggabungkan semua akun; isi parameter `akun` untuk satu akun saja."
        })
    }

    /// Daftar tool dari TinyFish, tanpa tool yang diblok, dengan parameter `akun`
    /// ditambahkan ke tool daftar/saldo.
    pub async fn list_tools(&self) -> Result<Vec<Value>, String> {
        {
            let cache = self.tools_cache.lock().await;
            if let Some((at, tools)) = cache.as_ref() {
                if at.elapsed() < Duration::from_secs(self.cfg.tools.cache_secs) {
                    return Ok(tools.clone());
                }
            }
        }
        let mut last_err = String::from("tidak ada kunci");
        for client in self.pool.order_for("lain") {
            match fetch_all_tools(&client).await {
                Ok(raw) => {
                    let tools = self.shape_tools(raw);
                    *self.tools_cache.lock().await = Some((Instant::now(), tools.clone()));
                    return Ok(tools);
                }
                Err(e) => {
                    let verdict = self.pool.judge_error(&e, true);
                    self.pool.rest(&client.name, "lain", &verdict);
                    last_err = e.to_string();
                }
            }
        }
        Err(last_err)
    }

    fn shape_tools(&self, raw: Vec<Value>) -> Vec<Value> {
        let accounts: Vec<String> = self.pool.clients().iter().map(|c| c.name.clone()).collect();
        raw.into_iter()
            .filter(|t| {
                let name = t.get("name").and_then(Value::as_str).unwrap_or("");
                !self.cfg.tools.blocked.iter().any(|b| b == name)
            })
            .map(|mut t| {
                let name = t.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                if tools::is_fan_out(&name) {
                    add_account_param(&mut t, &accounts);
                }
                t
            })
            .collect()
    }

    pub fn is_blocked(&self, tool: &str) -> bool {
        self.cfg.tools.blocked.iter().any(|b| b == tool)
    }

    /// Teruskan satu panggilan tool ke TinyFish. Kunci agen dan limit diperiksa
    /// sebelum fungsi ini (lihat `access.rs`).
    pub async fn call_tool(&self, name: &str, args: Map<String, Value>) -> CallOutcome {
        if self.is_blocked(name) {
            return local_error(format!("Tool `{name}` diblok oleh gateway."));
        }
        if tools::is_fan_out(name) {
            return self.call_fan_out(name, args).await;
        }
        let ids = tools::ids_in_args(&args);
        if ids.is_empty() {
            return self.call_new(name, args).await;
        }
        let mut by_owner: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut unknown = Vec::new();
        for id in &ids {
            match self.store.owner_of(id) {
                Ok(Some(owner)) if self.pool.get(&owner).is_some() => by_owner.entry(owner).or_default().push(id.clone()),
                Ok(Some(owner)) => {
                    return local_error(format!(
                        "`{id}` dibuat lewat kunci TinyFish `{owner}`, yang sekarang nonaktif atau sudah dihapus. \
                         Aktifkan kunci itu dulu untuk mengaksesnya."
                    ))
                }
                _ => unknown.push(id.clone()),
            }
        }
        match by_owner.len() {
            0 => self.call_lookup(name, args, &ids).await,
            1 => {
                let owner = by_owner.into_keys().next().expect("satu pemilik");
                self.call_pinned(&owner, name, args, &unknown).await
            }
            _ => self.call_split(name, args, by_owner, unknown).await,
        }
    }

    /// Panggilan baru: coba kunci menurut urutan fallback.
    async fn call_new(&self, name: &str, args: Map<String, Value>) -> CallOutcome {
        let group = tools::group(name);
        let read_only = tools::is_read_only(name);
        let mut tried = Vec::new();
        let mut last: Option<CallOutcome> = None;
        for client in self.pool.order_for(group) {
            let attempt = self.call_once(&client, name, &args).await;
            let verdict = self.verdict_for(&attempt, read_only);
            match verdict {
                Verdict::Final => {
                    if let Ok(result) = &attempt {
                        if !is_error(result) {
                            self.pool.healthy(&client.name, group);
                            self.remember_ids(&client.name, name, result);
                        }
                    }
                    return outcome(&client.name, attempt);
                }
                Verdict::Fallback { ref reason, .. } => {
                    self.pool.rest(&client.name, group, &verdict);
                    tried.push(format!("{} ({reason})", client.name));
                    last = Some(outcome(&client.name, attempt));
                }
            }
        }
        let mut out = last.unwrap_or_else(|| local_error("Tidak ada kunci TinyFish yang tersedia.".into()));
        prepend_text(&mut out.result, format!("Semua kunci TinyFish gagal: {}.", tried.join(", ")));
        out
    }

    /// Sumber daya dengan pemilik yang diketahui: hanya lewat kunci pemiliknya.
    async fn call_pinned(&self, owner: &str, name: &str, args: Map<String, Value>, unknown: &[String]) -> CallOutcome {
        let Some(client) = self.pool.get(owner) else {
            return local_error(format!("Kunci `{owner}` pemilik sumber daya ini tidak ada di config."));
        };
        let attempt = self.call_once(&client, name, &args).await;
        if let Ok(result) = &attempt {
            if !is_error(result) {
                for id in unknown {
                    let _ = self.store.record_owner(id, owner, name);
                }
                self.remember_ids(owner, name, result);
            }
        }
        outcome(owner, attempt)
    }

    /// ID belum tercatat (misalnya dibuat sebelum gateway dipakai): coba tiap kunci
    /// sampai ada yang mengenalinya, lalu catat pemiliknya.
    async fn call_lookup(&self, name: &str, args: Map<String, Value>, ids: &[String]) -> CallOutcome {
        let mut last = None;
        for client in self.pool.clients() {
            let attempt = self.call_once(&client, name, &args).await;
            let not_found = match &attempt {
                Ok(r) => is_error(r) && looks_not_found(r),
                Err(UpstreamError::Http { status: 404, .. }) => true,
                Err(UpstreamError::Rpc { message, .. }) => message.to_lowercase().contains("not found"),
                Err(_) => false,
            };
            let verdict = self.verdict_for(&attempt, tools::is_read_only(name));
            if not_found || matches!(verdict, Verdict::Fallback { .. }) {
                last = Some(outcome(&client.name, attempt));
                continue;
            }
            if let Ok(result) = &attempt {
                if !is_error(result) {
                    for id in ids {
                        let _ = self.store.record_owner(id, &client.name, name);
                    }
                    self.remember_ids(&client.name, name, result);
                }
            }
            return outcome(&client.name, attempt);
        }
        last.unwrap_or_else(|| local_error("Tidak ada kunci TinyFish yang tersedia.".into()))
    }

    /// Daftar ID dari beberapa akun (batch_status, batch_cancel): pecah per pemilik.
    async fn call_split(
        &self,
        name: &str,
        args: Map<String, Value>,
        by_owner: BTreeMap<String, Vec<String>>,
        unknown: Vec<String>,
    ) -> CallOutcome {
        let Some(list_key) = args
            .iter()
            .find(|(k, v)| k.ends_with("_ids") && v.is_array())
            .map(|(k, _)| k.clone())
        else {
            return local_error(
                "Argumen ini menyebut sumber daya dari akun TinyFish yang berbeda; panggil terpisah per akun.".into(),
            );
        };
        let mut groups = by_owner;
        if !unknown.is_empty() {
            // ID tak dikenal ikut ke kunci utama; kalau salah, TinyFish menjawab not found.
            if let Some(first) = self.pool.clients().first() {
                groups.entry(first.name.clone()).or_default().extend(unknown);
            }
        }
        let calls = groups.into_iter().map(|(owner, ids)| {
            let mut a = args.clone();
            a.insert(list_key.clone(), json!(ids));
            async move {
                let out = self.call_pinned(&owner, name, a, &[]).await;
                (owner, out)
            }
        });
        let parts = futures::future::join_all(calls).await;
        merge_parts(parts)
    }

    /// Tool daftar/saldo: satu akun kalau `akun` diisi, kalau tidak semua akun digabung.
    async fn call_fan_out(&self, name: &str, mut args: Map<String, Value>) -> CallOutcome {
        let account = args.remove(ACCOUNT_ARG).and_then(|v| v.as_str().map(str::to_string));
        if let Some(account) = account {
            return match self.pool.get(&account) {
                Some(_) => self.call_pinned(&account, name, args, &[]).await,
                None => local_error(format!(
                    "Akun `{account}` tidak dikenal. Pilihan: {}.",
                    self.pool.clients().iter().map(|c| c.name.clone()).collect::<Vec<_>>().join(", ")
                )),
            };
        }
        if args.contains_key("cursor") || args.contains_key("after") {
            return local_error(format!(
                "Halaman lanjutan berlaku untuk satu akun saja; isi juga parameter `{ACCOUNT_ARG}`."
            ));
        }
        let clients = self.pool.clients();
        let calls = clients.iter().map(|c| {
            let a = args.clone();
            let owner = c.name.clone();
            async move {
                let out = self.call_pinned(&owner, name, a, &[]).await;
                (owner, out)
            }
        });
        let parts = futures::future::join_all(calls).await;
        merge_parts(parts)
    }

    async fn call_once(&self, client: &UpstreamClient, name: &str, args: &Map<String, Value>) -> Result<Value, UpstreamError> {
        tracing::debug!(kunci = %client.name, tool = name, "meneruskan panggilan");
        client.request("tools/call", json!({"name": name, "arguments": args})).await
    }

    fn verdict_for(&self, attempt: &Result<Value, UpstreamError>, read_only: bool) -> Verdict {
        match attempt {
            Ok(result) if is_error(result) => {
                let code = tools::error_code_in_result(result);
                if code.is_none() {
                    return Verdict::Final;
                }
                self.pool.judge_code(None, code.as_deref(), retry_after_in(result), read_only)
            }
            Ok(_) => Verdict::Final,
            Err(e) => self.pool.judge_error(e, read_only),
        }
    }

    fn remember_ids(&self, key: &str, tool: &str, result: &Value) {
        if matches!(tools::group(tool), "search" | "fetch") {
            return;
        }
        for id in tools::ids_in_result(result) {
            if let Err(e) = self.store.record_owner(&id, key, tool) {
                tracing::warn!("gagal mencatat pemilik {id}: {e}");
            }
        }
    }
}

async fn fetch_all_tools(client: &UpstreamClient) -> Result<Vec<Value>, UpstreamError> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..20 {
        let params = match &cursor {
            Some(c) => json!({"cursor": c}),
            None => json!({}),
        };
        let page = client.request("tools/list", params).await?;
        if let Some(items) = page.get("tools").and_then(Value::as_array) {
            out.extend(items.iter().cloned());
        }
        cursor = page.get("nextCursor").and_then(Value::as_str).map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    Ok(out)
}

fn add_account_param(tool: &mut Value, accounts: &[String]) {
    let schema = tool
        .as_object_mut()
        .map(|t| t.entry("inputSchema").or_insert_with(|| json!({"type": "object"})));
    let Some(Value::Object(schema)) = schema else { return };
    let props = schema.entry("properties").or_insert_with(|| json!({}));
    if let Value::Object(props) = props {
        props.insert(
            ACCOUNT_ARG.into(),
            json!({
                "type": "string",
                "enum": accounts,
                "description": "Opsional, dari gateway: hanya akun TinyFish ini. Kosongkan untuk menggabungkan semua akun."
            }),
        );
    }
}

fn is_error(result: &Value) -> bool {
    result.get("isError").and_then(Value::as_bool).unwrap_or(false)
}

fn looks_not_found(result: &Value) -> bool {
    tools::error_code_in_result(result).as_deref() == Some("NOT_FOUND") || {
        let text = result.to_string().to_lowercase();
        text.contains("not found") || text.contains("not_found")
    }
}

fn retry_after_in(result: &Value) -> Option<u64> {
    for p in ["/structuredContent/error/retry_after", "/structuredContent/retry_after"] {
        if let Some(v) = result.pointer(p).and_then(Value::as_u64) {
            return Some(v);
        }
    }
    None
}

fn outcome(key: &str, attempt: Result<Value, UpstreamError>) -> CallOutcome {
    let mut result = match attempt {
        Ok(v) => v,
        Err(e) => json!({"isError": true, "content": [{"type": "text", "text": e.to_string()}]}),
    };
    set_meta(&mut result, key);
    CallOutcome { result, upstream_key: Some(key.to_string()) }
}

fn set_meta(result: &mut Value, key: &str) {
    if let Some(obj) = result.as_object_mut() {
        let meta = obj.entry("_meta").or_insert_with(|| json!({}));
        if let Value::Object(m) = meta {
            m.insert("search-gateway/akun".into(), json!(key));
        }
    }
}

pub fn local_error(text: String) -> CallOutcome {
    CallOutcome { result: json!({"isError": true, "content": [{"type": "text", "text": text}]}), upstream_key: None }
}

fn prepend_text(result: &mut Value, text: String) {
    if let Some(Value::Array(items)) = result.get_mut("content") {
        items.insert(0, json!({"type": "text", "text": text}));
    }
}

/// Gabungkan hasil beberapa akun menjadi satu hasil tool, dengan judul per akun.
fn merge_parts(parts: Vec<(String, CallOutcome)>) -> CallOutcome {
    let mut content = Vec::new();
    let mut structured = Map::new();
    let mut any_ok = false;
    let mut keys = Vec::new();
    for (account, out) in parts {
        let failed = out.is_error();
        any_ok |= !failed;
        keys.push(account.clone());
        let label = if failed { format!("── akun: {account} (gagal) ──") } else { format!("── akun: {account} ──") };
        content.push(json!({"type": "text", "text": label}));
        if let Some(items) = out.result.get("content").and_then(Value::as_array) {
            content.extend(items.iter().cloned());
        }
        if let Some(sc) = out.result.get("structuredContent") {
            structured.insert(account, sc.clone());
        }
    }
    let mut result = json!({"content": content, "isError": !any_ok});
    if !structured.is_empty() {
        result["structuredContent"] = json!({"akun": structured});
    }
    result["_meta"] = json!({"search-gateway/akun": keys});
    CallOutcome { result, upstream_key: None }
}
