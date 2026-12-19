//! Siapa boleh memanggil gateway. Tahap 1: satu token bersama untuk server HTTP,
//! diambil dari `SEARCH_GATEWAY_TOKEN`. Kunci per agen datang di tahap 2.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::gateway::Gateway;
use crate::rpc::Caller;

pub const TOKEN_ENV: &str = "SEARCH_GATEWAY_TOKEN";

/// Cocokkan token dari header dengan token bersama.
pub fn authenticate(_gw: &Gateway, presented: Option<&str>) -> Option<Caller> {
    let expected = std::env::var(TOKEN_ENV).ok().filter(|t| !t.is_empty())?;
    let presented = presented?;
    if constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
        Some(Caller { agent: Some("token-bersama".into()) })
    } else {
        None
    }
}

pub async fn call(gw: &Arc<Gateway>, _caller: &Caller, name: &str, args: Map<String, Value>) -> Value {
    gw.call_tool(name, args).await.result
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
