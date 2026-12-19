mod common;

use common::{Fail, Mock};
use serde_json::{json, Map, Value};

fn args(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn text_of(result: &Value) -> String {
    result["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn json_text(result: &Value) -> Value {
    let t = result["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(t).unwrap()
}

#[tokio::test]
async fn panggilan_lewat_kunci_utama() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    let out = gw.call_tool("search", args(json!({"query": "rust"}))).await;
    assert!(!out.is_error());
    assert_eq!(out.upstream_key.as_deref(), Some("utama"));
    assert_eq!(m.calls_to("search"), ["utama"]);
    assert_eq!(out.result["_meta"]["search-gateway/akun"], "utama");
}

#[tokio::test]
async fn fallback_saat_saldo_habis_lalu_kunci_istirahat() {
    let m = Mock::start().await;
    m.fail("utama", "*", Fail::Http(402, None, "INSUFFICIENT_CREDITS"));
    let gw = m.gateway("");
    let out = gw.call_tool("run_web_automation_async", args(json!({"url": "https://x", "goal": "g"}))).await;
    assert!(!out.is_error(), "{}", out.result);
    assert_eq!(out.upstream_key.as_deref(), Some("cadangan1"));
    m.clear_calls();
    // Panggilan berikutnya langsung ke cadangan, kunci utama sedang istirahat.
    gw.call_tool("run_web_automation_async", args(json!({"url": "https://x", "goal": "g"}))).await;
    assert_eq!(m.calls_to("run_web_automation_async"), ["cadangan1"]);
}

#[tokio::test]
async fn fallback_dari_error_di_hasil_tool() {
    let m = Mock::start().await;
    m.fail("utama", "search", Fail::Tool("FREE_ALLOWANCE_EXHAUSTED"));
    m.fail("cadangan1", "search", Fail::Tool("RATE_LIMIT_EXCEEDED"));
    let gw = m.gateway("");
    let out = gw.call_tool("search", args(json!({"query": "q"}))).await;
    assert_eq!(out.upstream_key.as_deref(), Some("cadangan2"));
    assert_eq!(m.calls_to("search"), ["utama", "cadangan1", "cadangan2"]);
    // Kuota search kunci utama habis, tapi agent di kunci utama tetap jalan.
    m.clear_calls();
    gw.call_tool("run_web_automation_async", args(json!({"url": "u", "goal": "g"}))).await;
    assert_eq!(m.calls_to("run_web_automation_async"), ["utama"]);
}

#[tokio::test]
async fn kunci_ditolak_dan_server_mati_juga_fallback() {
    let m = Mock::start().await;
    m.fail("utama", "*", Fail::Http(401, None, "INVALID_API_KEY"));
    m.fail("cadangan1", "*", Fail::Http(503, Some(5), "BACKEND_UNAVAILABLE"));
    let gw = m.gateway("");
    let out = gw.call_tool("create_monitor", args(json!({"type": "search"}))).await;
    assert_eq!(out.upstream_key.as_deref(), Some("cadangan2"));
}

#[tokio::test]
async fn input_salah_tidak_pindah_kunci() {
    let m = Mock::start().await;
    m.fail("utama", "search", Fail::Tool("INVALID_INPUT"));
    let gw = m.gateway("");
    let out = gw.call_tool("search", args(json!({}))).await;
    assert!(out.is_error());
    assert_eq!(m.calls_to("search"), ["utama"]);
}

#[tokio::test]
async fn error_500_hanya_diulang_untuk_tool_baca() {
    let m = Mock::start().await;
    m.fail("utama", "*", Fail::Http(500, None, "INTERNAL_ERROR"));
    let gw = m.gateway("");
    // Membuat run bisa saja sudah terjadi di TinyFish: jangan diulang di kunci lain.
    let out = gw.call_tool("run_web_automation_async", args(json!({"url": "u", "goal": "g"}))).await;
    assert!(out.is_error());
    assert_eq!(m.calls_to("run_web_automation_async"), ["utama"]);
    // Search aman diulang.
    let out = gw.call_tool("search", args(json!({"query": "q"}))).await;
    assert_eq!(out.upstream_key.as_deref(), Some("cadangan1"));
}

#[tokio::test]
async fn semua_kunci_gagal_dilaporkan() {
    let m = Mock::start().await;
    for k in ["utama", "cadangan1", "cadangan2"] {
        m.fail(k, "*", Fail::Http(402, None, "INSUFFICIENT_CREDITS"));
    }
    let gw = m.gateway("");
    let out = gw.call_tool("run_web_automation_async", args(json!({"url": "u", "goal": "g"}))).await;
    assert!(out.is_error());
    let t = text_of(&out.result);
    assert!(t.contains("Semua kunci TinyFish gagal"), "{t}");
    assert!(t.contains("utama (saldo habis)"), "{t}");
}

#[tokio::test]
async fn run_dipin_ke_kunci_pembuatnya() {
    let m = Mock::start().await;
    m.fail("utama", "*", Fail::Http(402, None, "INSUFFICIENT_CREDITS"));
    let gw = m.gateway("");
    let out = gw.call_tool("run_web_automation_async", args(json!({"url": "u", "goal": "g"}))).await;
    let run_id = json_text(&out.result)["run_id"].as_str().unwrap().to_string();
    assert!(run_id.contains("cadangan1"));
    // Kunci utama pulih, tapi get_run tetap lewat cadangan1 yang membuat run itu.
    m.heal("utama", "*");
    gw.pool.healthy("utama", "agent");
    m.clear_calls();
    let out = gw.call_tool("get_run", args(json!({"run_id": run_id}))).await;
    assert!(!out.is_error(), "{}", out.result);
    assert_eq!(m.calls_to("get_run"), ["cadangan1"]);
}

#[tokio::test]
async fn pin_tidak_fallback_walau_kunci_pemilik_gagal() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    let out = gw.call_tool("create_monitor", args(json!({"type": "fetch"}))).await;
    let mon = json_text(&out.result)["monitor_id"].as_str().unwrap().to_string();
    m.fail("utama", "get_monitor", Fail::Http(429, Some(3), "RATE_LIMIT_EXCEEDED"));
    m.clear_calls();
    let out = gw.call_tool("get_monitor", args(json!({"monitor_id": mon}))).await;
    assert!(out.is_error());
    assert_eq!(m.calls_to("get_monitor"), ["utama"]);
}

#[tokio::test]
async fn id_lama_dicari_lalu_dicatat() {
    let m = Mock::start().await;
    // Run dibuat di akun cadangan2 sebelum gateway mengenalnya.
    m.state.lock().unwrap().created.insert("run-lama".into(), "cadangan2".into());
    let gw = m.gateway("");
    let out = gw.call_tool("get_run", args(json!({"run_id": "run-lama"}))).await;
    assert!(!out.is_error(), "{}", out.result);
    assert_eq!(m.calls_to("get_run"), ["utama", "cadangan1", "cadangan2"]);
    assert_eq!(gw.store.owner_of("run-lama").unwrap().as_deref(), Some("cadangan2"));
    m.clear_calls();
    gw.call_tool("cancel_run", args(json!({"run_id": "run-lama"}))).await;
    assert_eq!(m.calls_to("cancel_run"), ["cadangan2"]);
}

#[tokio::test]
async fn batch_dipecah_per_akun() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    let a = gw.call_tool("run_web_automation_async", args(json!({"url": "u", "goal": "g"}))).await;
    let id_a = json_text(&a.result)["run_id"].as_str().unwrap().to_string();
    m.fail("utama", "run_web_automation_async", Fail::Http(402, None, "INSUFFICIENT_CREDITS"));
    let b = gw.call_tool("run_web_automation_async", args(json!({"url": "u", "goal": "g"}))).await;
    let id_b = json_text(&b.result)["run_id"].as_str().unwrap().to_string();
    assert_ne!(a.upstream_key, b.upstream_key);
    m.clear_calls();
    let out = gw.call_tool("batch_status", args(json!({"run_ids": [id_a, id_b]}))).await;
    assert!(!out.is_error(), "{}", out.result);
    let mut called = m.calls_to("batch_status");
    called.sort();
    assert_eq!(called, ["cadangan1", "utama"]);
    let t = text_of(&out.result);
    assert!(t.contains("akun: utama") && t.contains("akun: cadangan1"), "{t}");
}

#[tokio::test]
async fn top_up_wallet_diblok() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    let out = gw.call_tool("top_up_wallet", args(json!({"amount": 50}))).await;
    assert!(out.is_error());
    assert!(m.calls_to("top_up_wallet").is_empty());
    let tools = gw.list_tools().await.unwrap();
    assert!(!tools.iter().any(|t| t["name"] == "top_up_wallet"));
}

#[tokio::test]
async fn tool_tambahan_bisa_diblok_dari_config() {
    let m = Mock::start().await;
    let gw = m.gateway("[tools]\nblocked = [\"create_monitor\"]");
    let out = gw.call_tool("create_monitor", args(json!({}))).await;
    assert!(out.is_error());
    assert!(m.calls_to("create_monitor").is_empty());
    assert!(gw.is_blocked("top_up_wallet"));
}

#[tokio::test]
async fn daftar_tool_punya_parameter_akun_untuk_tool_daftar() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    let tools = gw.list_tools().await.unwrap();
    let list_runs = tools.iter().find(|t| t["name"] == "list_runs").unwrap();
    assert_eq!(list_runs["inputSchema"]["properties"]["akun"]["enum"], json!(["utama", "cadangan1", "cadangan2"]));
    let search = tools.iter().find(|t| t["name"] == "search").unwrap();
    assert!(search["inputSchema"]["properties"].get("akun").is_none());
}

#[tokio::test]
async fn daftar_dari_semua_akun_digabung() {
    let m = Mock::start().await;
    {
        let mut s = m.state.lock().unwrap();
        s.created.insert("run-x".into(), "utama".into());
        s.created.insert("run-y".into(), "cadangan2".into());
    }
    let gw = m.gateway("");
    let out = gw.call_tool("list_runs", args(json!({}))).await;
    assert!(!out.is_error());
    let t = text_of(&out.result);
    assert!(t.contains("akun: utama") && t.contains("run-x") && t.contains("run-y"), "{t}");
    // ID dari daftar ikut dicatat, jadi get_run langsung ke pemiliknya.
    assert_eq!(gw.store.owner_of("run-y").unwrap().as_deref(), Some("cadangan2"));
    m.clear_calls();
    let out = gw.call_tool("list_runs", args(json!({"akun": "cadangan2"}))).await;
    assert_eq!(m.calls_to("list_runs"), ["cadangan2"]);
    let (_, _, sent) = m.state.lock().unwrap().calls[0].clone();
    assert!(sent.get("akun").is_none(), "parameter akun tidak diteruskan ke TinyFish");
    assert!(!out.is_error());
}

#[tokio::test]
async fn daftar_satu_akun_gagal_tetap_tampil() {
    let m = Mock::start().await;
    m.fail("cadangan1", "get_wallet", Fail::Http(401, None, "INVALID_API_KEY"));
    let gw = m.gateway("");
    let out = gw.call_tool("get_wallet", args(json!({}))).await;
    assert!(!out.is_error());
    assert!(text_of(&out.result).contains("akun: cadangan1 (gagal)"));
}

#[tokio::test]
async fn halaman_lanjutan_wajib_sebut_akun() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    let out = gw.call_tool("list_runs", args(json!({"cursor": "abc"}))).await;
    assert!(out.is_error());
    assert!(m.calls().is_empty());
}

#[tokio::test]
async fn saldo_rendah_dilewati_untuk_layanan_berbayar() {
    let m = Mock::start().await;
    m.state.lock().unwrap().balances.insert("utama".into(), 1.2);
    let gw = m.gateway("");
    gw.refresh_balances().await;
    let out = gw.call_tool("run_web_automation_async", args(json!({"url": "u", "goal": "g"}))).await;
    assert_eq!(out.upstream_key.as_deref(), Some("cadangan1"));
    // Search gratis di Hobby: saldo rendah tidak jadi alasan pindah.
    let out = gw.call_tool("search", args(json!({"query": "q"}))).await;
    assert_eq!(out.upstream_key.as_deref(), Some("utama"));
}

#[tokio::test]
async fn jawaban_sse_dan_sesi_kedaluwarsa() {
    let m = Mock::start().await;
    m.state.lock().unwrap().sse = true;
    let gw = m.gateway("");
    let out = gw.call_tool("search", args(json!({"query": "q"}))).await;
    assert!(!out.is_error(), "{}", out.result);
    m.state.lock().unwrap().expire_session_once.push("utama".into());
    let out = gw.call_tool("search", args(json!({"query": "q"}))).await;
    assert!(!out.is_error(), "{}", out.result);
    assert_eq!(out.upstream_key.as_deref(), Some("utama"));
    assert_eq!(m.state.lock().unwrap().inits.iter().filter(|k| *k == "utama").count(), 2);
}

#[tokio::test]
async fn server_tidak_terjangkau_pindah_kunci() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    // Kunci "utama" diarahkan ke port yang tidak mendengarkan.
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let cfg = search_gateway::config::Config::parse(&m.config_toml("")).unwrap();
    let http = reqwest::Client::new();
    let clients = vec![
        std::sync::Arc::new(search_gateway::upstream::UpstreamClient::new("utama".into(), "k1".into(), format!("http://{dead}/mcp"), http.clone())),
        std::sync::Arc::new(search_gateway::upstream::UpstreamClient::new("cadangan1".into(), "k2".into(), m.url.clone(), http.clone())),
    ];
    drop(gw);
    let pool = search_gateway::pool::KeyPool::new(clients, std::time::Duration::from_secs(60), 2.0, vec![]);
    let gw = search_gateway::gateway::Gateway::with_pool(cfg, pool, std::sync::Arc::new(search_gateway::store::Store::in_memory().unwrap()));
    let out = gw.call_tool("run_web_automation_async", args(json!({"url": "u", "goal": "g"}))).await;
    assert_eq!(out.upstream_key.as_deref(), Some("cadangan1"), "{}", out.result);
}
