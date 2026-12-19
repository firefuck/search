//! Siapa boleh memanggil gateway dan seberapa banyak: kunci per agen, izin tool,
//! limit request, dan log setiap panggilan.

use std::sync::Arc;
use std::time::Instant;

use serde_json::{Map, Value};

use crate::agents::{tool_allowed, Admission};
use crate::gateway::{local_error, Gateway};
use crate::rpc::Caller;

/// Cocokkan kunci agen dari header dengan kunci yang tersimpan.
pub fn authenticate(gw: &Gateway, presented: Option<&str>) -> Option<Caller> {
    let key = presented?.trim();
    match gw.store.agent_by_key(key) {
        Ok(Some(agent)) => Some(Caller { agent: Some(agent) }),
        Ok(None) => None,
        Err(e) => {
            tracing::error!("gagal membaca kunci agen: {e}");
            None
        }
    }
}

/// Daftar tool yang boleh dilihat agen ini.
pub fn visible_tools(caller: &Caller, tools: Vec<Value>) -> Vec<Value> {
    let Some(agent) = &caller.agent else { return tools };
    tools
        .into_iter()
        .filter(|t| t.get("name").and_then(Value::as_str).is_some_and(|n| tool_allowed(agent, n)))
        .collect()
}

/// Jalankan satu panggilan tool atas nama agen: izin, limit, teruskan, catat.
pub async fn call(gw: &Arc<Gateway>, caller: &Caller, name: &str, args: Map<String, Value>) -> Value {
    let Some(agent) = &caller.agent else {
        return local_error("Panggilan tanpa kunci agen ditolak.".into()).result;
    };
    if !tool_allowed(agent, name) {
        let reason = format!("Agen {} tidak diizinkan memakai tool `{name}`.", agent.name);
        let _ = gw.store.log_rejected(&agent.name, name, &reason);
        return local_error(reason).result;
    }
    if gw.is_blocked(name) {
        let reason = format!("Tool `{name}` diblok oleh gateway.");
        let _ = gw.store.log_rejected(&agent.name, name, &reason);
        return local_error(reason).result;
    }
    let estimate = gw.pricing.estimate(name, &args);
    let call_id = match gw.store.admit(agent, name, estimate) {
        Ok(Admission::Admitted(id)) => id,
        Ok(Admission::Rejected(reason)) => return local_error(reason).result,
        Err(e) => {
            tracing::error!("gagal memeriksa limit: {e}");
            return local_error("Gateway gagal memeriksa limit; panggilan tidak diteruskan.".into()).result;
        }
    };
    let started = Instant::now();
    let out = gw.call_tool(name, args).await;
    let ok = !out.is_error();
    let note = if ok { None } else { Some(first_text(&out.result)) };
    let resource = crate::tools::ids_in_result(&out.result).into_iter().next();
    if let Err(e) = gw.store.finish_call(
        call_id,
        out.upstream_key.as_deref(),
        ok,
        started.elapsed().as_millis() as i64,
        note.as_deref(),
        resource.as_deref(),
    ) {
        tracing::warn!("gagal mencatat log panggilan: {e}");
    }
    // Koreksi perkiraan biaya kalau hasil ini memuat angka pemakaian sebenarnya.
    if ok {
        for (id, actual, is_final) in crate::pricing::actuals_in_result(&out.result) {
            if let Err(e) = gw.store.apply_actual(&gw.pricing, &id, &actual, is_final) {
                tracing::warn!("gagal mengoreksi biaya {id}: {e}");
            }
        }
    }
    out.result
}

fn first_text(result: &Value) -> String {
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    crate::upstream::truncate(&text, 300)
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
