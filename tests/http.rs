mod common;

use common::Mock;
use serde_json::{json, Value};

const TOKEN: &str = "token-uji-123";

async fn start(m: &Mock) -> String {
    std::env::set_var(search_gateway::access::TOKEN_ENV, TOKEN);
    let gw = m.gateway("");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, search_gateway::server::router(gw)).await.unwrap() });
    format!("http://{addr}/mcp")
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
    let url = start(&m).await;

    let r = post(&url, Some(TOKEN), json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})).await;
    assert_eq!(r.status(), 200);
    assert!(r.headers().get("mcp-session-id").is_some());
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(v["result"]["serverInfo"]["name"], "search-gateway");

    let r = post(&url, Some(TOKEN), json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    assert_eq!(r.status(), 202);

    let v: Value = post(&url, Some(TOKEN), json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).await.json().await.unwrap();
    let names: Vec<&str> = v["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"search") && !names.contains(&"top_up_wallet"));

    let v: Value = post(
        &url,
        Some(TOKEN),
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
    let url = start(&m).await;
    let r = post(&url, None, json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).await;
    assert_eq!(r.status(), 401);
    let r = post(&url, Some("salah"), json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).await;
    assert_eq!(r.status(), 401);
    let r = reqwest::Client::new().post(&url).header("X-API-Key", TOKEN).json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).send().await.unwrap();
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn method_tak_dikenal_dan_json_rusak() {
    let m = Mock::start().await;
    let url = start(&m).await;
    let v: Value = post(&url, Some(TOKEN), json!({"jsonrpc": "2.0", "id": 9, "method": "sampling/createMessage"})).await.json().await.unwrap();
    assert_eq!(v["error"]["code"], -32601);
    let r = reqwest::Client::new().post(&url).bearer_auth(TOKEN).body("{rusak").send().await.unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn batch_jsonrpc() {
    let m = Mock::start().await;
    let url = start(&m).await;
    let v: Value = post(
        &url,
        Some(TOKEN),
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
