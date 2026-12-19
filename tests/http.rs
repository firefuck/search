mod common;

use common::Mock;
use serde_json::{json, Value};

use std::sync::Arc;

use search_gateway::agents::Window;
use search_gateway::gateway::Gateway;

async fn serve(gw: Arc<Gateway>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, search_gateway::server::router(gw)).await.unwrap() });
    format!("http://{addr}/mcp")
}

/// Gateway dengan satu agen "clite" tanpa batas; mengembalikan URL dan kuncinya.
async fn start_with(m: &Mock) -> (String, String, Arc<Gateway>) {
    let gw = m.gateway("");
    let key = gw.store.create_agent("clite", None).unwrap();
    (serve(gw.clone()).await, key, gw)
}

async fn start(m: &Mock) -> (String, String) {
    let (url, key, _) = start_with(m).await;
    (url, key)
}

fn call(id: i64, tool: &str, args: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": args}})
}

async fn post(url: &str, token: Option<&str>, body: Value) -> reqwest::Response {
    let mut req = reqwest::Client::new()
        .post(url)
        .header("Accept", "application/json, text/event-stream")
        .json(&body);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    req.send().await.unwrap()
}

#[tokio::test]
async fn alur_mcp_lengkap_lewat_http() {
    let m = Mock::start().await;
    let (url, key) = start(&m).await;
    let tok = key.as_str();

    let r = post(&url, Some(tok), json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})).await;
    assert_eq!(r.status(), 200);
    assert!(r.headers().get("mcp-session-id").is_some());
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(v["result"]["serverInfo"]["name"], "search-gateway");

    let r = post(&url, Some(tok), json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    assert_eq!(r.status(), 202);

    let v: Value = post(&url, Some(tok), json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).await.json().await.unwrap();
    let names: Vec<&str> = v["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"search") && !names.contains(&"top_up_wallet"));

    let v: Value = post(
        &url,
        Some(tok),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "search", "arguments": {"query": "q"}}}),
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(v["id"], 3);
    assert_eq!(v["result"]["_meta"]["search-gateway/akun"], "utama");
}

#[tokio::test]
async fn tanpa_token_ditolak() {
    let m = Mock::start().await;
    let (url, key) = start(&m).await;
    let tok = key.as_str();
    let r = post(&url, None, json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).await;
    assert_eq!(r.status(), 401);
    let r = post(&url, Some("salah"), json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).await;
    assert_eq!(r.status(), 401);
    let r = reqwest::Client::new().post(&url).header("X-API-Key", tok).json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).send().await.unwrap();
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn method_tak_dikenal_dan_json_rusak() {
    let m = Mock::start().await;
    let (url, key) = start(&m).await;
    let tok = key.as_str();
    let v: Value = post(&url, Some(tok), json!({"jsonrpc": "2.0", "id": 9, "method": "sampling/createMessage"})).await.json().await.unwrap();
    assert_eq!(v["error"]["code"], -32601);
    let r = reqwest::Client::new().post(&url).bearer_auth(tok).body("{rusak").send().await.unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn batch_jsonrpc() {
    let m = Mock::start().await;
    let (url, key) = start(&m).await;
    let tok = key.as_str();
    let v: Value = post(
        &url,
        Some(tok),
        json!([
            {"jsonrpc": "2.0", "id": 1, "method": "ping"},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "ping"}
        ]),
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(v.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn kunci_dicabut_langsung_ditolak() {
    let m = Mock::start().await;
    let (url, key, gw) = start_with(&m).await;
    assert_eq!(post(&url, Some(&key), json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).await.status(), 200);
    gw.store.revoke_agent("clite").unwrap();
    assert_eq!(post(&url, Some(&key), json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).await.status(), 401);
}

#[tokio::test]
async fn izin_tool_menyaring_daftar_dan_panggilan() {
    let m = Mock::start().await;
    let gw = m.gateway("");
    let key = gw.store.create_agent("hermes", Some(vec!["search".into(), "group:agent".into()])).unwrap();
    let url = serve(gw.clone()).await;
    let v: Value = post(&url, Some(&key), json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await.json().await.unwrap();
    let mut names: Vec<String> = v["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    names.sort();
    assert_eq!(names, ["batch_status", "cancel_run", "get_run", "list_runs", "run_web_automation_async", "search"]);

    let v: Value = post(&url, Some(&key), call(2, "create_monitor", json!({}))).await.json().await.unwrap();
    assert_eq!(v["result"]["isError"], true);
    assert!(v["result"]["content"][0]["text"].as_str().unwrap().contains("tidak diizinkan"));
    assert!(m.calls_to("create_monitor").is_empty());
    let log = gw.store.recent_calls(Some("hermes"), 10).unwrap();
    assert_eq!(log[0].status, "ditolak");
}

#[tokio::test]
async fn limit_request_lewat_http() {
    let m = Mock::start().await;
    let (url, key, gw) = start_with(&m).await;
    gw.store.set_request_limit("clite", "search", Window::Day, Some(2)).unwrap();
    for i in 0..2 {
        let v: Value = post(&url, Some(&key), call(i, "search", json!({"query": "q"}))).await.json().await.unwrap();
        assert!(v["result"].get("isError").is_none(), "{v}");
    }
    let v: Value = post(&url, Some(&key), call(3, "search", json!({"query": "q"}))).await.json().await.unwrap();
    assert_eq!(v["result"]["isError"], true);
    let text = v["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Limit tercapai: 2 request per hari"), "{text}");
    assert_eq!(m.calls_to("search").len(), 2);
    // Tool lain tidak kena limit search.
    let v: Value = post(&url, Some(&key), call(4, "fetch_content", json!({"urls": ["https://x"]}))).await.json().await.unwrap();
    assert!(v["result"].get("isError").is_none());
}

#[tokio::test]
async fn limit_tidak_bisa_ditembus_panggilan_serentak() {
    let m = Mock::start().await;
    let (url, key, gw) = start_with(&m).await;
    gw.store.set_request_limit("clite", "*", Window::Minute, Some(5)).unwrap();
    let calls = (0..20).map(|i| {
        let url = url.clone();
        let key = key.clone();
        async move { post(&url, Some(&key), call(i, "search", json!({"query": "q"}))).await.json::<Value>().await.unwrap() }
    });
    let results = futures::future::join_all(calls).await;
    let ok = results.iter().filter(|v| v["result"].get("isError").is_none()).count();
    assert_eq!(ok, 5);
    assert_eq!(m.calls_to("search").len(), 5);
}

#[tokio::test]
async fn log_mencatat_kunci_tinyfish_dan_status() {
    let m = Mock::start().await;
    m.fail("utama", "*", common::Fail::Http(402, None, "INSUFFICIENT_CREDITS"));
    let (url, key, gw) = start_with(&m).await;
    post(&url, Some(&key), call(1, "run_web_automation_async", json!({"url": "u", "goal": "g"}))).await;
    m.fail("cadangan1", "search", common::Fail::Tool("INVALID_INPUT"));
    m.fail("cadangan2", "search", common::Fail::Tool("INVALID_INPUT"));
    post(&url, Some(&key), call(2, "search", json!({}))).await;
    let log = gw.store.recent_calls(Some("clite"), 10).unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[1].tool, "run_web_automation_async");
    assert_eq!(log[1].status, "ok");
    assert_eq!(log[1].upstream_key.as_deref(), Some("cadangan1"));
    assert_eq!(log[0].status, "error");
    assert!(log[0].note.as_deref().unwrap().contains("INVALID_INPUT"));
}

#[tokio::test]
async fn limit_biaya_dan_koreksi_dari_jumlah_step() {
    let m = Mock::start().await;
    let (url, key, gw) = start_with(&m).await;
    gw.store.set_usd_limit("clite", "group:agent", Window::Day, Some(1.0)).unwrap();
    let v: Value = post(&url, Some(&key), call(1, "run_web_automation_async", json!({"url": "u", "goal": "g"}))).await.json().await.unwrap();
    let run_id: Value = serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let run_id = run_id["run_id"].as_str().unwrap().to_string();
    // Perkiraan 25 step x $0,016 = $0,40 ditahan.
    assert!((gw.store.spend("clite", "*", Window::Day).unwrap() - 0.40).abs() < 1e-9);
    // get_run melaporkan 10 step: biaya run dikoreksi jadi $0,16.
    post(&url, Some(&key), call(2, "get_run", json!({"run_id": run_id}))).await;
    assert!((gw.store.spend("clite", "*", Window::Day).unwrap() - 0.16).abs() < 1e-9);
    // Sisa anggaran $0,84 cukup untuk dua perkiraan $0,40, tidak untuk yang ketiga.
    for i in 0..2 {
        let v: Value = post(&url, Some(&key), call(10 + i, "run_web_automation_async", json!({"url": "u", "goal": "g"}))).await.json().await.unwrap();
        assert!(v["result"].get("isError").is_none(), "{v}");
    }
    let v: Value = post(&url, Some(&key), call(20, "run_web_automation_async", json!({"url": "u", "goal": "g"}))).await.json().await.unwrap();
    assert_eq!(v["result"]["isError"], true);
    assert!(v["result"]["content"][0]["text"].as_str().unwrap().contains("Limit biaya tercapai"));
    // Search gratis tidak kena limit biaya.
    let v: Value = post(&url, Some(&key), call(21, "search", json!({"query": "q"}))).await.json().await.unwrap();
    assert!(v["result"].get("isError").is_none());
}
