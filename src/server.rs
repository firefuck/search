//! Dua cara agen tersambung: stdio (gateway dijalankan sebagai proses anak oleh agen)
//! dan HTTP (satu gateway untuk banyak agen, misalnya di server lewat Cloudflare Tunnel).

use std::sync::Arc;

use anyhow::Result;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::gateway::Gateway;
use crate::rpc::{self, Caller};

/// Server stdio: satu pesan JSON per baris di stdin, jawaban per baris di stdout.
pub async fn serve_stdio(gw: Arc<Gateway>, caller: Caller) -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let stdout = Arc::new(tokio::sync::Mutex::new(tokio::io::stdout()));
    let mut tasks = tokio::task::JoinSet::new();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let gw = gw.clone();
        let caller = caller.clone();
        let stdout = stdout.clone();
        // Tiap pesan dijawab sendiri-sendiri, supaya panggilan lama tidak menahan ping.
        tasks.spawn(async move {
            let reply = match serde_json::from_str::<Value>(&line) {
                Ok(msg) => rpc::handle_body(&gw, &caller, msg).await,
                Err(e) => Some(rpc::error(Value::Null, -32700, &format!("JSON tidak valid: {e}"))),
            };
            if let Some(reply) = reply {
                let mut out = stdout.lock().await;
                let _ = out.write_all(format!("{reply}\n").as_bytes()).await;
                let _ = out.flush().await;
            }
        });
    }
    while tasks.join_next().await.is_some() {}
    Ok(())
}

/// Router lengkap: MCP di `/mcp`, dashboard di `/dashboard` (token admin dari lingkungan).
pub fn router(gw: Arc<Gateway>) -> Router {
    let token = std::env::var(crate::dashboard::ADMIN_TOKEN_ENV).ok();
    router_with_admin(gw, token)
}

pub fn router_with_admin(gw: Arc<Gateway>, admin_token: Option<String>) -> Router {
    let admin = crate::dashboard::Admin::new(gw.clone(), admin_token);
    Router::new()
        .route("/mcp", post(mcp_post).get(mcp_get).delete(mcp_delete))
        .route("/healthz", get(|| async { "ok" }))
        .with_state(gw)
        .merge(crate::dashboard::router(admin))
}

pub async fn serve_http(gw: Arc<Gateway>, listen: &str) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let addr = listener.local_addr()?;
    tracing::info!("gateway MCP mendengarkan di http://{addr}/mcp");
    if std::env::var(crate::dashboard::ADMIN_TOKEN_ENV).is_ok_and(|t| !t.trim().is_empty()) {
        tracing::info!("dashboard di http://{addr}/dashboard");
    } else {
        tracing::info!("dashboard mati; isi {} untuk menyalakannya", crate::dashboard::ADMIN_TOKEN_ENV);
    }
    axum::serve(listener, router(gw)).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}

/// Token agen dari `Authorization: Bearer ...` atau `X-API-Key`.
pub fn presented_token(headers: &HeaderMap) -> Option<String> {
    if let Some(v) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        if let Some(t) = v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")) {
            return Some(t.trim().to_string());
        }
    }
    headers.get("x-api-key").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string())
}

fn unauthorized() -> Response {
    let body = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32001, "message": "kunci agen tidak valid"}});
    (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response()
}

async fn mcp_post(State(gw): State<Arc<Gateway>>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(caller) = crate::access::authenticate(&gw, presented_token(&headers).as_deref()) else {
        return unauthorized();
    };
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            let err = rpc::error(Value::Null, -32700, &format!("JSON tidak valid: {e}"));
            return (StatusCode::BAD_REQUEST, axum::Json(err)).into_response();
        }
    };
    let is_init = msg.get("method").and_then(Value::as_str) == Some("initialize");
    match rpc::handle_body(&gw, &caller, msg).await {
        None => StatusCode::ACCEPTED.into_response(),
        Some(reply) => {
            let mut resp = axum::Json(reply).into_response();
            if is_init {
                // Gateway tidak menyimpan keadaan per sesi; ID ini hanya untuk klien yang memintanya.
                let sid = hex::encode(rand::random::<[u8; 16]>());
                if let Ok(v) = HeaderValue::from_str(&sid) {
                    resp.headers_mut().insert("mcp-session-id", v);
                }
            }
            resp
        }
    }
}

/// Gateway tidak mengirim pesan dari server ke agen, jadi tidak ada stream GET.
async fn mcp_get() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn mcp_delete() -> StatusCode {
    StatusCode::OK
}
