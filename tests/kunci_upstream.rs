mod common;

use common::{Fail, Mock};
use serde_json::{json, Map, Value};

fn args(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn order(gw: &search_gateway::gateway::Gateway) -> Vec<String> {
    gw.pool.clients().iter().map(|c| c.name.clone()).collect()
}

#[tokio::test]
async fn kunci_manual_ikut_urutan_fallback_tanpa_batas() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    for n in ["akun4", "akun5", "akun6", "akun7"] {
        gw.store.add_manual_key(n, &format!("sk-mock-{n}")).unwrap();
    }
    gw.reload_keys().await;
    assert_eq!(order(&gw), ["utama", "cadangan1", "cadangan2", "akun4", "akun5", "akun6", "akun7"]);
    for k in ["utama", "cadangan1", "cadangan2", "akun4", "akun5"] {
        m.fail(k, "*", Fail::Http(402, None, "INSUFFICIENT_CREDITS"));
    }
    let out = gw.call_tool("run_web_automation_async", args(json!({"url": "u", "goal": "g"}))).await;
    assert_eq!(out.upstream_key.as_deref(), Some("akun6"), "{}", out.result);
    assert_eq!(m.calls_to("run_web_automation_async").len(), 6);
}

#[tokio::test]
async fn kunci_dipindah_ke_depan_jadi_utama() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    gw.store.add_manual_key("baru", "sk-mock-baru").unwrap();
    gw.store.move_upstream_key("baru", 1).unwrap();
    gw.reload_keys().await;
    let out = gw.call_tool("search", args(json!({"query": "q"}))).await;
    assert_eq!(out.upstream_key.as_deref(), Some("baru"));
}

#[tokio::test]
async fn kunci_nonaktif_dilewati_dan_sesinya_dipakai_lagi() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    gw.call_tool("search", args(json!({"query": "q"}))).await;
    gw.store.set_upstream_enabled("utama", false).unwrap();
    gw.reload_keys().await;
    let out = gw.call_tool("search", args(json!({"query": "q"}))).await;
    assert_eq!(out.upstream_key.as_deref(), Some("cadangan1"));
    gw.store.set_upstream_enabled("utama", true).unwrap();
    gw.reload_keys().await;
    gw.call_tool("search", args(json!({"query": "q"}))).await;
    // utama dibuka ulang sekali karena kliennya dibuat baru setelah dinonaktifkan;
    // cadangan1 tetap memakai sesi yang sama.
    let inits = m.state.lock().unwrap().inits.clone();
    assert_eq!(inits.iter().filter(|k| *k == "cadangan1").count(), 1);
}

#[tokio::test]
async fn run_milik_kunci_nonaktif_tidak_dialihkan() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    let out = gw.call_tool("run_web_automation_async", args(json!({"url": "u", "goal": "g"}))).await;
    let run: Value = serde_json::from_str(out.result["content"][0]["text"].as_str().unwrap()).unwrap();
    gw.store.set_upstream_enabled("utama", false).unwrap();
    gw.reload_keys().await;
    m.clear_calls();
    let out = gw.call_tool("get_run", args(json!({"run_id": run["run_id"]}))).await;
    assert!(out.is_error());
    assert!(out.result["content"][0]["text"].as_str().unwrap().contains("nonaktif"));
    assert!(m.calls().is_empty());
}

#[tokio::test]
async fn tanpa_kunci_di_config_tetap_jalan_dengan_kunci_manual() {
    let m = Mock::start().await;
    let toml = format!("[upstream]\nurl = \"{}\"\nwallet_url = \"{}\"\n", m.url, m.wallet_url);
    let cfg = search_gateway::config::Config::parse(&toml).unwrap();
    let store = std::sync::Arc::new(search_gateway::store::Store::in_memory().unwrap());
    let gw = search_gateway::gateway::Gateway::new(cfg, vec![], store);
    assert!(gw.pool.clients().is_empty());
    let out = gw.call_tool("search", args(json!({"query": "q"}))).await;
    assert!(out.is_error());
    gw.store.add_manual_key("satu", "sk-mock-satu").unwrap();
    gw.reload_keys().await;
    let out = gw.call_tool("search", args(json!({"query": "q"}))).await;
    assert_eq!(out.upstream_key.as_deref(), Some("satu"));
    // Daftar tool ikut memuat nama akun yang baru.
    let tools = gw.list_tools().await.unwrap();
    let list_runs = tools.iter().find(|t| t["name"] == "list_runs").unwrap();
    assert_eq!(list_runs["inputSchema"]["properties"]["akun"]["enum"], json!(["satu"]));
}
