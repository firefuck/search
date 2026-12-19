//! Menjawab pesan JSON-RPC MCP dari agen. Dipakai oleh server stdio dan HTTP.

use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::gateway::Gateway;

/// Siapa yang memanggil. Diisi oleh lapisan server dari kunci agen.
#[derive(Debug, Clone, Default)]
pub struct Caller {
    /// `None` hanya di tes unit; server selalu mengisi agen dari kuncinya.
    pub agent: Option<crate::agents::Agent>,
}

/// Jawab satu pesan. `None` untuk notifikasi dan jawaban (tanpa balasan).
pub async fn handle(gw: &Arc<Gateway>, caller: &Caller, msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).map(str::to_string);
    let Some(method) = method else {
        // Jawaban dari agen atas permintaan kita (tidak pernah kita kirim) atau sampah.
        return id.map(|id| error(id, -32600, "permintaan tanpa method"));
    };
    let Some(id) = id else {
        return None; // notifikasi: notifications/initialized, cancelled, dst.
    };
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
    let result = match method.as_str() {
        "initialize" => Ok(gw.initialize_result(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => match gw.list_tools().await {
            Ok(tools) => Ok(json!({"tools": crate::access::visible_tools(caller, tools)})),
            Err(e) => Err((-32603, format!("gagal mengambil daftar tool TinyFish: {e}"))),
        },
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            if name.is_empty() {
                Err((-32602, "tools/call tanpa name".to_string()))
            } else {
                let args = match params.get("arguments") {
                    Some(Value::Object(m)) => m.clone(),
                    None | Some(Value::Null) => Map::new(),
                    Some(_) => return Some(error(id, -32602, "arguments harus objek")),
                };
                Ok(crate::access::call(gw, caller, &name, args).await)
            }
        }
        "resources/list" => Ok(json!({"resources": []})),
        "resources/templates/list" => Ok(json!({"resourceTemplates": []})),
        "prompts/list" => Ok(json!({"prompts": []})),
        "logging/setLevel" => Ok(json!({})),
        other => Err((-32601, format!("method tidak dikenal: {other}"))),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, message)) => error(id, code, &message),
    })
}

pub fn error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// Jawab satu body HTTP/baris stdio, yang bisa berupa satu pesan atau batch.
pub async fn handle_body(gw: &Arc<Gateway>, caller: &Caller, body: Value) -> Option<Value> {
    match body {
        Value::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                if let Some(r) = handle(gw, caller, item).await {
                    out.push(r);
                }
            }
            if out.is_empty() {
                None
            } else {
                Some(Value::Array(out))
            }
        }
        msg => handle(gw, caller, msg).await,
    }
}
