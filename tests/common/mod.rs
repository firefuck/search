//! TinyFish tiruan untuk tes: server MCP dan endpoint wallet yang mengenali kunci dari
//! header `X-API-Key`. Tidak ada kunci asli yang dipakai.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};

use search_gateway::config::Config;
use search_gateway::gateway::Gateway;
use search_gateway::store::Store;

#[derive(Clone, Debug)]
pub enum Fail {
    /// Endpoint MCP menjawab status HTTP ini (dengan Retry-After opsional).
    Http(u16, Option<u64>, &'static str),
    /// Tool menjawab `isError` dengan kode TinyFish ini.
    Tool(&'static str),
}

#[derive(Default)]
pub struct MockState {
    /// (kunci, tool) untuk tiap tools/call yang sampai.
    pub calls: Vec<(String, String, Value)>,
    /// (kunci, tool atau "*") -> kegagalan.
    pub fail: HashMap<(String, String), Fail>,
    pub balances: HashMap<String, f64>,
    pub created: HashMap<String, String>,
    pub counter: u64,
    pub sse: bool,
    /// Kunci yang sesinya "dilupakan" sekali (jawab 404 untuk Mcp-Session-Id lama).
    pub expire_session_once: Vec<String>,
    pub inits: Vec<String>,
}

pub struct Mock {
    pub url: String,
    pub wallet_url: String,
    pub state: Arc<Mutex<MockState>>,
}

impl Mock {
    pub async fn start() -> Mock {
        let state = Arc::new(Mutex::new(MockState::default()));
        let app = Router::new()
            .route("/mcp", post(mcp))
            .route("/v1/wallet", get(wallet))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Mock { url: format!("http://{addr}/mcp"), wallet_url: format!("http://{addr}/v1/wallet"), state }
    }

    pub fn fail(&self, key: &str, tool: &str, f: Fail) {
        self.state.lock().unwrap().fail.insert((key.into(), tool.into()), f);
    }

    pub fn heal(&self, key: &str, tool: &str) {
        self.state.lock().unwrap().fail.remove(&(key.to_string(), tool.to_string()));
    }

    pub fn calls(&self) -> Vec<(String, String)> {
        self.state.lock().unwrap().calls.iter().map(|(k, t, _)| (k.clone(), t.clone())).collect()
    }

    pub fn calls_to(&self, tool: &str) -> Vec<String> {
        self.calls().into_iter().filter(|(_, t)| t == tool).map(|(k, _)| k).collect()
    }

    pub fn clear_calls(&self) {
        self.state.lock().unwrap().calls.clear();
    }

    pub fn config_toml(&self, extra: &str) -> String {
        format!(
            r#"
            [upstream]
            url = "{}"
            wallet_url = "{}"
            timeout_secs = 10
            [[upstream.keys]]
            name = "utama"
            env = "UNUSED_1"
            [[upstream.keys]]
            name = "cadangan1"
            env = "UNUSED_2"
            [[upstream.keys]]
            name = "cadangan2"
            env = "UNUSED_3"
            [fallback]
            cooldown_secs = 300
            min_balance_usd = 2.0
            {extra}
            "#,
            self.url, self.wallet_url
        )
    }

    /// Gateway yang memakai tiruan ini, kunci palsu k1/k2/k3.
    pub fn gateway(&self, extra: &str) -> Arc<Gateway> {
        let cfg = Config::parse(&self.config_toml(extra)).unwrap();
        let keys = vec![("utama".into(), "k1".into()), ("cadangan1".into(), "k2".into()), ("cadangan2".into(), "k3".into())];
        Arc::new(Gateway::new(cfg, keys, Arc::new(Store::in_memory().unwrap())))
    }
}

fn key_name(headers: &HeaderMap) -> Option<String> {
    let k = headers.get("x-api-key")?.to_str().ok()?;
    // Kunci manual di tes: "sk-mock-<nama>" dikenali sebagai akun <nama>.
    if let Some(name) = k.strip_prefix("sk-mock-") {
        return Some(name.to_string());
    }
    Some(
        match k {
            "k1" => "utama",
            "k2" => "cadangan1",
            "k3" => "cadangan2",
            _ => return None,
        }
        .to_string(),
    )
}

async fn wallet(State(st): State<Arc<Mutex<MockState>>>, headers: HeaderMap) -> Response {
    let Some(key) = key_name(&headers) else { return StatusCode::UNAUTHORIZED.into_response() };
    let bal = st.lock().unwrap().balances.get(&key).copied().unwrap_or(35.0);
    axum::Json(json!({"available_balance": format!("{bal:.2}"), "currency": "USD"})).into_response()
}

fn tool_text(v: Value) -> Value {
    json!({"content": [{"type": "text", "text": v.to_string()}]})
}

fn tool_err(code: &str) -> Value {
    json!({"isError": true, "content": [{"type": "text", "text": format!("Error {code}: ditolak oleh tiruan")}]})
}

const TOOLS: &[&str] = &[
    "search",
    "fetch_content",
    "run_web_automation_async",
    "get_run",
    "cancel_run",
    "batch_status",
    "list_runs",
    "get_wallet",
    "top_up_wallet",
    "create_monitor",
    "get_monitor",
];

async fn mcp(State(st): State<Arc<Mutex<MockState>>>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(key) = key_name(&headers) else {
        return (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": {"code": "INVALID_API_KEY"}}))).into_response();
    };
    let msg: Value = serde_json::from_slice(&body).unwrap();
    let method = msg["method"].as_str().unwrap_or("").to_string();
    let id = msg.get("id").cloned();
    let session = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()).map(str::to_string);

    if method == "initialize" {
        st.lock().unwrap().inits.push(key.clone());
        let n = st.lock().unwrap().inits.len();
        let reply = json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "tiruan"}}});
        let mut resp = axum::Json(reply).into_response();
        resp.headers_mut().insert("mcp-session-id", format!("s-{key}-{n}").parse().unwrap());
        return resp;
    }
    if id.is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    if session.is_none() {
        return (StatusCode::BAD_REQUEST, "missing session").into_response();
    }
    {
        let mut s = st.lock().unwrap();
        if let Some(pos) = s.expire_session_once.iter().position(|k| k == &key) {
            s.expire_session_once.remove(pos);
            return (StatusCode::NOT_FOUND, "session expired").into_response();
        }
    }

    let result = match method.as_str() {
        "tools/list" => {
            let tools: Vec<Value> = TOOLS
                .iter()
                .map(|t| json!({"name": t, "description": "tiruan", "inputSchema": {"type": "object", "properties": {}}}))
                .collect();
            json!({"tools": tools})
        }
        "tools/call" => {
            let tool = msg["params"]["name"].as_str().unwrap_or("").to_string();
            let args = msg["params"]["arguments"].clone();
            let mut s = st.lock().unwrap();
            s.calls.push((key.clone(), tool.clone(), args.clone()));
            let fail = s
                .fail
                .get(&(key.clone(), tool.clone()))
                .or_else(|| s.fail.get(&(key.clone(), "*".to_string())))
                .cloned();
            match fail {
                Some(Fail::Http(code, retry, text)) => {
                    let mut resp = (
                        StatusCode::from_u16(code).unwrap(),
                        axum::Json(json!({"error": {"code": text, "message": "tiruan"}})),
                    )
                        .into_response();
                    if let Some(r) = retry {
                        resp.headers_mut().insert("retry-after", r.to_string().parse().unwrap());
                    }
                    return resp;
                }
                Some(Fail::Tool(code)) => tool_err(code),
                None => run_tool(&mut s, &key, &tool, &args),
            }
        }
        _ => return axum::Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "unknown"}})).into_response(),
    };
    let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
    if st.lock().unwrap().sse {
        let body = format!(
            "event: message\ndata: {}\n\nevent: message\ndata: {}\n\n",
            json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 1}}),
            reply
        );
        return ([("content-type", "text/event-stream")], body).into_response();
    }
    axum::Json(reply).into_response()
}

fn run_tool(s: &mut MockState, key: &str, tool: &str, args: &Value) -> Value {
    let owns = |s: &MockState, id: &str| s.created.get(id).map(String::as_str) == Some(key);
    match tool {
        "search" => tool_text(json!({"results": [{"title": format!("hasil dari {key}"), "id": "r-noise"}]})),
        "run_web_automation_async" | "create_monitor" => {
            s.counter += 1;
            let (field, prefix) = if tool == "create_monitor" { ("monitor_id", "mon") } else { ("run_id", "run") };
            let id = format!("{prefix}-{key}-{}", s.counter);
            s.created.insert(id.clone(), key.to_string());
            tool_text(json!({ field: id }))
        }
        "get_run" | "cancel_run" | "get_monitor" => {
            let id = args.get("run_id").or_else(|| args.get("monitor_id")).and_then(Value::as_str).unwrap_or("");
            if owns(s, id) && tool == "get_run" {
                tool_text(json!({"run_id": id, "status": "COMPLETED", "num_of_steps": 10}))
            } else if owns(s, id) {
                tool_text(json!({"id": id, "status": "COMPLETED"}))
            } else {
                tool_err("NOT_FOUND")
            }
        }
        "batch_status" => {
            let ids: Vec<String> = args["run_ids"].as_array().cloned().unwrap_or_default().iter().filter_map(|v| v.as_str().map(String::from)).collect();
            if ids.iter().all(|id| owns(s, id)) {
                tool_text(json!({"runs": ids.iter().map(|i| json!({"run_id": i, "status": "COMPLETED"})).collect::<Vec<_>>()}))
            } else {
                tool_err("NOT_FOUND")
            }
        }
        "list_runs" => {
            let mut ids: Vec<&String> = s.created.iter().filter(|(_, k)| k.as_str() == key).map(|(id, _)| id).collect();
            ids.sort();
            tool_text(json!({"runs": ids.iter().map(|i| json!({"id": i})).collect::<Vec<_>>()}))
        }
        "get_wallet" => tool_text(json!({"available_balance": format!("{:.2}", s.balances.get(key).copied().unwrap_or(35.0))})),
        _ => tool_text(json!({"ok": true, "akun": key})),
    }
}
