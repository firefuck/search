//! Klien MCP (streamable HTTP) ke TinyFish, satu per kunci. Tiap kunci punya sesi MCP
//! sendiri, dibuka saat panggilan pertama dan dibuka ulang kalau server melupakannya.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::Mutex;

pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Kegagalan saat berbicara dengan TinyFish.
#[derive(Debug, Clone, thiserror::Error)]
pub enum UpstreamError {
    /// Server tidak bisa dihubungi sama sekali; permintaan belum terkirim.
    #[error("tidak bisa terhubung ke TinyFish: {0}")]
    Connect(String),
    /// Permintaan sudah terkirim tapi jawaban tidak datang utuh (timeout, putus).
    #[error("koneksi ke TinyFish putus atau habis waktu: {0}")]
    Transport(String),
    /// Server menjawab dengan status HTTP gagal.
    #[error("TinyFish menjawab HTTP {status}: {body}")]
    Http { status: u16, retry_after: Option<u64>, body: String },
    /// Server menjawab JSON-RPC error.
    #[error("TinyFish menjawab error {code}: {message}")]
    Rpc { code: i64, message: String, data: Option<Value> },
    /// Jawaban tidak bisa dibaca sebagai MCP.
    #[error("jawaban TinyFish tidak bisa dibaca: {0}")]
    Protocol(String),
}

pub struct UpstreamClient {
    pub name: String,
    key: String,
    url: String,
    http: reqwest::Client,
    session: Mutex<Option<String>>,
    next_id: AtomicU64,
}

impl UpstreamClient {
    pub fn new(name: String, key: String, url: String, http: reqwest::Client) -> Self {
        UpstreamClient { name, key, url, http, session: Mutex::new(None), next_id: AtomicU64::new(1) }
    }

    pub fn has_key(&self, key: &str) -> bool {
        crate::access::constant_time_eq(self.key.as_bytes(), key.as_bytes())
    }

    /// Empat karakter terakhir kunci, untuk ditampilkan.
    pub fn hint(&self) -> String {
        key_hint(&self.key)
    }

    /// Kirim satu permintaan JSON-RPC dan kembalikan isi `result`-nya.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, UpstreamError> {
        self.ensure_session().await?;
        match self.send(method, params.clone()).await {
            // Sesi kedaluwarsa: server menjawab 404 untuk Mcp-Session-Id lama.
            Err(UpstreamError::Http { status: 404, .. }) if self.session.lock().await.is_some() => {
                *self.session.lock().await = None;
                self.ensure_session().await?;
                self.send(method, params).await
            }
            other => other,
        }
    }

    async fn ensure_session(&self) -> Result<(), UpstreamError> {
        let mut guard = self.session.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "search-gateway", "version": env!("CARGO_PKG_VERSION")}
        });
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": params});
        let (session, _) = self.post(&body, None, Some(id)).await?;
        // Server tanpa sesi (stateless) tetap boleh; tandai dengan string kosong.
        let sid = session.unwrap_or_default();
        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        let _ = self.post(&note, if sid.is_empty() { None } else { Some(&sid) }, None).await;
        *guard = Some(sid);
        Ok(())
    }

    async fn send(&self, method: &str, params: Value) -> Result<Value, UpstreamError> {
        let sid = self.session.lock().await.clone().filter(|s| !s.is_empty());
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let (_, result) = self.post(&body, sid.as_deref(), Some(id)).await?;
        result.ok_or_else(|| UpstreamError::Protocol("jawaban tanpa result".into()))
    }

    /// POST ke endpoint MCP. Mengembalikan Mcp-Session-Id (kalau ada) dan `result`
    /// dari pesan dengan `id` yang cocok (kalau `id` diberikan).
    async fn post(
        &self,
        body: &Value,
        session: Option<&str>,
        id: Option<u64>,
    ) -> Result<(Option<String>, Option<Value>), UpstreamError> {
        let mut req = self
            .http
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("X-API-Key", &self.key)
            .header("Authorization", format!("Bearer {}", self.key))
            .header("MCP-Protocol-Version", PROTOCOL_VERSION)
            .json(body);
        if let Some(s) = session {
            req = req.header("Mcp-Session-Id", s);
        }
        let resp = req.send().await.map_err(classify_reqwest)?;
        let status = resp.status();
        let session_id =
            resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()).map(str::to_string);
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let content_type =
            resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let text = resp.text().await.map_err(|e| UpstreamError::Transport(e.to_string()))?;

        if !status.is_success() {
            return Err(UpstreamError::Http {
                status: status.as_u16(),
                retry_after,
                body: truncate(&text, 2000),
            });
        }
        let Some(id) = id else { return Ok((session_id, None)) };

        let messages: Vec<Value> = if content_type.contains("text/event-stream") {
            parse_sse(&text)
        } else if text.trim().is_empty() {
            Vec::new()
        } else {
            match serde_json::from_str::<Value>(&text) {
                Ok(Value::Array(items)) => items,
                Ok(v) => vec![v],
                Err(e) => return Err(UpstreamError::Protocol(format!("JSON tidak valid: {e}"))),
            }
        };
        let reply = messages
            .into_iter()
            .find(|m| m.get("id").and_then(Value::as_u64) == Some(id) && m.get("method").is_none())
            .ok_or_else(|| UpstreamError::Protocol("tidak ada jawaban untuk permintaan ini".into()))?;
        if let Some(err) = reply.get("error") {
            return Err(UpstreamError::Rpc {
                code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                message: err.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
                data: err.get("data").cloned(),
            });
        }
        Ok((session_id, reply.get("result").cloned()))
    }

    /// Baca saldo wallet lewat REST. `None` kalau tidak bisa dibaca.
    pub async fn wallet_balance(&self, wallet_url: &str) -> Option<f64> {
        let resp = self
            .http
            .get(wallet_url)
            .header("X-API-Key", &self.key)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let v: Value = resp.json().await.ok()?;
        match v.get("available_balance")? {
            Value::String(s) => s.parse().ok(),
            Value::Number(n) => n.as_f64(),
            _ => None,
        }
    }
}

pub fn key_hint(key: &str) -> String {
    let tail: String = key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("…{tail}")
}

fn classify_reqwest(e: reqwest::Error) -> UpstreamError {
    if e.is_connect() || e.is_builder() {
        UpstreamError::Connect(e.to_string())
    } else {
        UpstreamError::Transport(e.to_string())
    }
}

/// Pisahkan isi `text/event-stream` menjadi pesan JSON dari field `data:`.
pub fn parse_sse(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut data = String::new();
    let flush = |data: &mut String, out: &mut Vec<Value>| {
        if !data.is_empty() {
            if let Ok(v) = serde_json::from_str::<Value>(data) {
                match v {
                    Value::Array(items) => out.extend(items),
                    v => out.push(v),
                }
            }
            data.clear();
        }
    };
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            flush(&mut data, &mut out);
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    flush(&mut data, &mut out);
    out
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_dengan_progress_dan_jawaban() {
        let text = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n\
                    event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"ok\":true}}\n\n";
        let msgs = parse_sse(text);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1]["id"], 7);
    }

    #[test]
    fn sse_data_banyak_baris() {
        let text = "data: {\"a\":\r\ndata: 1}\r\n\r\n";
        assert_eq!(parse_sse(text), vec![json!({"a": 1})]);
    }

    #[test]
    fn truncate_aman_utf8() {
        assert_eq!(truncate("héllo", 2), "h…");
    }
}
