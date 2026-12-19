//! Dashboard admin kecil di `/dashboard`: saldo dan status kunci TinyFish, kunci agen,
//! limit, pemakaian dan log. HTML dirender di server, tanpa JavaScript.
//!
//! Aktif hanya kalau `SEARCH_GATEWAY_ADMIN_TOKEN` diisi. Masuk dengan token itu; sesi
//! disimpan di memori dan cookie `HttpOnly; SameSite=Strict`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;

use crate::access::constant_time_eq;
use crate::agents::{describe_scope, Window};
use crate::gateway::Gateway;

pub const ADMIN_TOKEN_ENV: &str = "SEARCH_GATEWAY_ADMIN_TOKEN";
const COOKIE: &str = "sgw_admin";
const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);

pub struct Admin {
    pub gw: Arc<Gateway>,
    token: Option<String>,
    sessions: Mutex<HashMap<String, Instant>>,
}

impl Admin {
    pub fn new(gw: Arc<Gateway>, token: Option<String>) -> Arc<Admin> {
        Arc::new(Admin { gw, token: token.filter(|t| !t.trim().is_empty()), sessions: Mutex::new(HashMap::new()) })
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Instant>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn logged_in(&self, headers: &HeaderMap) -> bool {
        let Some(sid) = cookie(headers, COOKIE) else { return false };
        let mut s = self.sessions();
        s.retain(|_, t| t.elapsed() < SESSION_TTL);
        s.contains_key(&sid)
    }
}

pub fn router(admin: Arc<Admin>) -> Router {
    Router::new()
        .route("/dashboard", get(page))
        .route("/dashboard/masuk", post(login))
        .route("/dashboard/keluar", post(logout))
        .route("/dashboard/agen/buat", post(agent_create))
        .route("/dashboard/agen/putar", post(agent_rotate))
        .route("/dashboard/agen/cabut", post(agent_revoke))
        .route("/dashboard/agen/izin", post(agent_tools))
        .route("/dashboard/limit/pasang", post(limit_set))
        .route("/dashboard/limit/hapus", post(limit_rm))
        .route("/dashboard/saldo", post(refresh_balance))
        .route("/dashboard/akun/tambah", post(upstream_add))
        .route("/dashboard/akun/hapus", post(upstream_remove))
        .route("/dashboard/akun/aktif", post(upstream_toggle))
        .route("/dashboard/akun/geser", post(upstream_move))
        .with_state(admin)
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

/// POST dari halaman lain ditolak: kalau ada header Origin, host-nya harus sama.
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else { return true };
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let origin_host = origin.split("://").nth(1).unwrap_or(origin);
    origin != "null" && origin_host == host
}

fn secure(headers: &HeaderMap) -> bool {
    headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https")
}

/// Pemeriksaan bersama untuk semua POST yang mengubah sesuatu.
fn guard(admin: &Admin, headers: &HeaderMap) -> Option<Response> {
    if admin.token.is_none() {
        return Some(StatusCode::NOT_FOUND.into_response());
    }
    if !same_origin(headers) {
        return Some((StatusCode::FORBIDDEN, "asal permintaan tidak cocok").into_response());
    }
    if !admin.logged_in(headers) {
        return Some(Redirect::to("/dashboard").into_response());
    }
    None
}

fn back(msg: &str) -> Response {
    Redirect::to(&format!("/dashboard?pesan={}", urlencode(msg))).into_response()
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[derive(Deserialize)]
struct PageQuery {
    pesan: Option<String>,
    agen: Option<String>,
}

async fn page(State(admin): State<Arc<Admin>>, headers: HeaderMap, Query(q): Query<PageQuery>) -> Response {
    if admin.token.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !admin.logged_in(&headers) {
        return Html(login_page(None)).into_response();
    }
    Html(render(&admin, q.pesan.as_deref(), None, q.agen.as_deref())).into_response()
}

#[derive(Deserialize)]
struct LoginForm {
    token: String,
}

async fn login(State(admin): State<Arc<Admin>>, headers: HeaderMap, Form(f): Form<LoginForm>) -> Response {
    let Some(expected) = &admin.token else { return StatusCode::NOT_FOUND.into_response() };
    if !same_origin(&headers) {
        return (StatusCode::FORBIDDEN, "asal permintaan tidak cocok").into_response();
    }
    if !constant_time_eq(f.token.trim().as_bytes(), expected.as_bytes()) {
        tokio::time::sleep(Duration::from_millis(700)).await;
        return (StatusCode::UNAUTHORIZED, Html(login_page(Some("Token salah.")))).into_response();
    }
    let sid = hex::encode(rand::random::<[u8; 24]>());
    admin.sessions().insert(sid.clone(), Instant::now());
    let flags = if secure(&headers) { "; Secure" } else { "" };
    let mut resp = Redirect::to("/dashboard").into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        format!("{COOKIE}={sid}; Path=/dashboard; HttpOnly; SameSite=Strict; Max-Age={}{flags}", SESSION_TTL.as_secs())
            .parse()
            .expect("cookie"),
    );
    resp
}

async fn logout(State(admin): State<Arc<Admin>>, headers: HeaderMap) -> Response {
    if let Some(sid) = cookie(&headers, COOKIE) {
        admin.sessions().remove(&sid);
    }
    let mut resp = Redirect::to("/dashboard").into_response();
    resp.headers_mut()
        .insert(header::SET_COOKIE, format!("{COOKIE}=; Path=/dashboard; Max-Age=0").parse().expect("cookie"));
    resp
}

#[derive(Deserialize)]
struct AgentForm {
    nama: String,
    #[serde(default)]
    tool: String,
}

fn parse_tools(s: &str) -> Option<Vec<String>> {
    let items: Vec<String> = s.split([',', ' ', '\n']).map(str::trim).filter(|t| !t.is_empty()).map(String::from).collect();
    if items.is_empty() || items.iter().any(|t| t == "*") {
        None
    } else {
        Some(items)
    }
}

async fn agent_create(State(admin): State<Arc<Admin>>, headers: HeaderMap, Form(f): Form<AgentForm>) -> Response {
    if let Some(r) = guard(&admin, &headers) {
        return r;
    }
    match admin.gw.store.create_agent(f.nama.trim(), parse_tools(&f.tool)) {
        // Kunci dirender langsung di halaman, tidak lewat redirect, supaya tidak masuk URL.
        Ok(key) => Html(render(&admin, None, Some((f.nama.trim(), &key)), None)).into_response(),
        Err(e) => back(&format!("Gagal membuat agen: {e}")),
    }
}

async fn agent_rotate(State(admin): State<Arc<Admin>>, headers: HeaderMap, Form(f): Form<AgentForm>) -> Response {
    if let Some(r) = guard(&admin, &headers) {
        return r;
    }
    match admin.gw.store.rotate_agent(&f.nama) {
        Ok(key) => Html(render(&admin, None, Some((&f.nama, &key)), None)).into_response(),
        Err(e) => back(&format!("Gagal mengganti kunci: {e}")),
    }
}

async fn agent_revoke(State(admin): State<Arc<Admin>>, headers: HeaderMap, Form(f): Form<AgentForm>) -> Response {
    if let Some(r) = guard(&admin, &headers) {
        return r;
    }
    match admin.gw.store.revoke_agent(&f.nama) {
        Ok(()) => back(&format!("Kunci agen {} dicabut.", f.nama)),
        Err(e) => back(&format!("Gagal mencabut: {e}")),
    }
}

async fn agent_tools(State(admin): State<Arc<Admin>>, headers: HeaderMap, Form(f): Form<AgentForm>) -> Response {
    if let Some(r) = guard(&admin, &headers) {
        return r;
    }
    match admin.gw.store.set_agent_tools(&f.nama, parse_tools(&f.tool)) {
        Ok(()) => back(&format!("Izin tool agen {} diperbarui.", f.nama)),
        Err(e) => back(&format!("Gagal mengubah izin: {e}")),
    }
}

#[derive(Deserialize)]
struct LimitForm {
    agen: String,
    #[serde(default)]
    lingkup: String,
    jendela: String,
    #[serde(default)]
    request: String,
    #[serde(default)]
    usd: String,
}

async fn limit_set(State(admin): State<Arc<Admin>>, headers: HeaderMap, Form(f): Form<LimitForm>) -> Response {
    if let Some(r) = guard(&admin, &headers) {
        return r;
    }
    let scope = if f.lingkup.trim().is_empty() { "*" } else { f.lingkup.trim() };
    let window = match Window::parse(&f.jendela) {
        Ok(w) => w,
        Err(e) => return back(&e.to_string()),
    };
    let req = f.request.trim();
    let usd = f.usd.trim().replace(',', ".");
    if req.is_empty() && usd.is_empty() {
        return back("Isi jumlah request atau batas USD.");
    }
    let store = &admin.gw.store;
    if !req.is_empty() {
        match req.parse::<i64>() {
            Ok(n) if n >= 0 => {
                if let Err(e) = store.set_request_limit(&f.agen, scope, window, Some(n)) {
                    return back(&format!("Gagal memasang limit: {e}"));
                }
            }
            _ => return back("Jumlah request harus bilangan bulat 0 atau lebih."),
        }
    }
    if !usd.is_empty() {
        match usd.parse::<f64>() {
            Ok(x) if x >= 0.0 && x.is_finite() => {
                if let Err(e) = store.set_usd_limit(&f.agen, scope, window, Some(x)) {
                    return back(&format!("Gagal memasang limit: {e}"));
                }
            }
            _ => return back("Batas USD harus angka 0 atau lebih."),
        }
    }
    back(&format!("Limit {} untuk {} per {} dipasang.", f.agen, describe_scope(scope), window.as_str()))
}

async fn limit_rm(State(admin): State<Arc<Admin>>, headers: HeaderMap, Form(f): Form<LimitForm>) -> Response {
    if let Some(r) = guard(&admin, &headers) {
        return r;
    }
    let Ok(window) = Window::parse(&f.jendela) else { return back("Jendela tidak dikenal.") };
    let store = &admin.gw.store;
    let res = store
        .set_request_limit(&f.agen, &f.lingkup, window, None)
        .and_then(|_| store.set_usd_limit(&f.agen, &f.lingkup, window, None));
    match res {
        Ok(()) => back("Limit dihapus."),
        Err(e) => back(&format!("Gagal menghapus limit: {e}")),
    }
}

async fn refresh_balance(State(admin): State<Arc<Admin>>, headers: HeaderMap) -> Response {
    if let Some(r) = guard(&admin, &headers) {
        return r;
    }
    admin.gw.refresh_balances().await;
    back("Saldo dibaca ulang.")
}

#[derive(Deserialize)]
struct UpstreamForm {
    nama: String,
    #[serde(default)]
    kunci: String,
    #[serde(default)]
    posisi: String,
    #[serde(default)]
    aktif: String,
    #[serde(default)]
    arah: String,
}

fn back_accounts(msg: &str) -> Response {
    Redirect::to(&format!("/dashboard?pesan={}#akun", urlencode(msg))).into_response()
}

async fn upstream_add(State(admin): State<Arc<Admin>>, headers: HeaderMap, Form(f): Form<UpstreamForm>) -> Response {
    if let Some(r) = guard(&admin, &headers) {
        return r;
    }
    let name = f.nama.trim();
    let store = &admin.gw.store;
    if let Err(e) = store.add_manual_key(name, &f.kunci) {
        return back_accounts(&format!("Gagal menambah kunci: {e}"));
    }
    if let Ok(p) = f.posisi.trim().parse::<usize>() {
        let _ = store.move_upstream_key(name, p);
    }
    admin.gw.reload_keys().await;
    let msg = match admin.gw.pool.get(name) {
        Some(c) => match c.wallet_balance(&admin.gw.cfg.upstream.wallet_url).await {
            Some(b) => {
                admin.gw.pool.set_balance(name, b);
                format!("Kunci {name} ditambahkan, saldo ${b:.2}.")
            }
            None => format!("Kunci {name} ditambahkan, tapi saldonya belum terbaca. Periksa lagi kuncinya kalau tetap kosong."),
        },
        None => format!("Kunci {name} ditambahkan."),
    };
    back_accounts(&msg)
}

async fn upstream_remove(State(admin): State<Arc<Admin>>, headers: HeaderMap, Form(f): Form<UpstreamForm>) -> Response {
    if let Some(r) = guard(&admin, &headers) {
        return r;
    }
    match admin.gw.store.remove_upstream_key(&f.nama) {
        Ok(()) => {
            admin.gw.reload_keys().await;
            back_accounts(&format!("Kunci {} dihapus.", f.nama))
        }
        Err(e) => back_accounts(&format!("Gagal menghapus: {e}")),
    }
}

async fn upstream_toggle(State(admin): State<Arc<Admin>>, headers: HeaderMap, Form(f): Form<UpstreamForm>) -> Response {
    if let Some(r) = guard(&admin, &headers) {
        return r;
    }
    let on = f.aktif == "1";
    match admin.gw.store.set_upstream_enabled(&f.nama, on) {
        Ok(()) => {
            admin.gw.reload_keys().await;
            back_accounts(&format!("Kunci {} {}.", f.nama, if on { "aktif" } else { "nonaktif" }))
        }
        Err(e) => back_accounts(&format!("Gagal mengubah: {e}")),
    }
}

async fn upstream_move(State(admin): State<Arc<Admin>>, headers: HeaderMap, Form(f): Form<UpstreamForm>) -> Response {
    if let Some(r) = guard(&admin, &headers) {
        return r;
    }
    let store = &admin.gw.store;
    let rows = store.list_upstream_keys().unwrap_or_default();
    let Some(idx) = rows.iter().position(|r| r.name == f.nama) else { return back_accounts("Kunci tidak ada.") };
    let target = match f.arah.as_str() {
        "naik" => idx.max(1),     // posisi 1-based: satu di atas posisi sekarang
        _ => idx + 2,
    };
    match store.move_upstream_key(&f.nama, target) {
        Ok(()) => {
            admin.gw.reload_keys().await;
            back_accounts(&format!("Urutan kunci {} diubah.", f.nama))
        }
        Err(e) => back_accounts(&format!("Gagal mengubah urutan: {e}")),
    }
}

// ---------------------------------------------------------------------------------
// Tampilan

pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn wib(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| d.with_timezone(&chrono::FixedOffset::east_opt(7 * 3600).expect("offset")).format("%d/%m %H:%M:%S").to_string())
        .unwrap_or_default()
}

const STYLE: &str = r#"
:root{--bg:#fff1e8;--panel:#ffe3dc;--ink:#1a1817;--muted:#6b5f59;--rule:#ecd0c6;
--act:#0d7680;--ok:#0d7680;--warn:#8a5a00;--bad:#990f3d;
--sans:"Libre Franklin","Franklin Gothic Medium","Helvetica Neue",Arial,sans-serif;
--mono:ui-monospace,"SF Mono",Menlo,Consolas,monospace}
@media (prefers-color-scheme:dark){:root{--bg:#1c1512;--panel:#2a201b;--ink:#f3e7e0;--muted:#b3a299;--rule:#3d302a;
--act:#4fb3bd;--ok:#4fb3bd;--warn:#e0a83c;--bad:#ef6f93}}
*{box-sizing:border-box;min-width:0}
body{margin:0;background:var(--bg);color:var(--ink);font:15px/1.45 var(--sans)}
main{max-width:1240px;margin:0 auto;padding:24px 20px 64px}
header{display:flex;align-items:baseline;justify-content:space-between;gap:16px;border-bottom:3px solid var(--ink);padding-bottom:10px}
h1{font:800 28px/1.05 var(--sans);margin:0;letter-spacing:-.01em}
h1 small{font:400 13px var(--sans);color:var(--muted);margin-left:10px;letter-spacing:0}
h2{font:800 19px/1.15 var(--sans);margin:36px 0 10px;display:flex;flex-wrap:wrap;gap:4px 12px;align-items:baseline}
h2 span{font:400 13px var(--sans);color:var(--muted)}
.scroll{overflow-x:auto}
table{width:100%;border-collapse:collapse;font-size:14px}
th{text-align:left;font:600 12px/1.2 var(--sans);color:var(--muted);padding:6px 10px;border-bottom:1px solid var(--ink)}
td{padding:8px 10px;border-bottom:1px solid var(--rule);vertical-align:top}
td.n,th.n{text-align:right;font-variant-numeric:tabular-nums}
.mono{font-family:var(--mono);font-size:13px}
.muted{color:var(--muted)}
.ok{color:var(--ok)}.warn{color:var(--warn)}.bad{color:var(--bad)}
.note{background:var(--panel);padding:10px 14px;margin:16px 0;border-radius:3px}
.key{background:var(--ink);color:var(--bg);padding:14px 16px;margin:16px 0;border-radius:3px}
.key code{display:block;font:15px var(--mono);margin-top:8px;word-break:break-all;user-select:all}
form.inline{display:inline}
.row{display:flex;flex-wrap:wrap;gap:10px;align-items:end;margin-top:12px;padding:12px;background:var(--panel);border-radius:3px}
label{display:flex;flex-direction:column;font:600 12px var(--sans);color:var(--muted);gap:4px}
input,select{font:14px var(--sans);padding:7px 9px;border:1px solid var(--rule);background:var(--bg);color:var(--ink);border-radius:3px;min-height:36px}
input:focus,select:focus,button:focus-visible{outline:2px solid var(--act);outline-offset:1px}
button{font:700 13px var(--sans);padding:8px 14px;border:0;background:var(--act);color:#fff;border-radius:3px;cursor:pointer;min-height:36px}
button.ghost{background:transparent;color:var(--ink);border:1px solid var(--rule);font-weight:600;padding:5px 10px;min-height:30px}
button.ghost:hover{border-color:var(--ink)}
button:disabled{opacity:.35;cursor:default}
button.danger{background:transparent;color:var(--bad);border:1px solid currentColor;font-weight:600;padding:5px 10px;min-height:30px}
a{color:var(--act)}
.login{max-width:380px;margin:16vh auto;padding:0 20px}
.login input{width:100%}
"#;

fn shell(body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"id\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>search-gateway</title><style>{STYLE}</style></head><body>{body}</body></html>"
    )
}

fn login_page(err: Option<&str>) -> String {
    let err = err.map(|e| format!("<p class=\"bad\">{}</p>", esc(e))).unwrap_or_default();
    shell(&format!(
        "<div class=\"login\"><h1>search-gateway</h1><p class=\"muted\">Masuk dengan token admin dari <span class=\"mono\">{ADMIN_TOKEN_ENV}</span>.</p>{err}\
         <form method=\"post\" action=\"/dashboard/masuk\"><label>Token<input type=\"password\" name=\"token\" autofocus autocomplete=\"current-password\"></label>\
         <p><button>Masuk</button></p></form></div>"
    ))
}

fn usd(x: f64) -> String {
    if x == 0.0 {
        "–".into()
    } else if x < 0.01 {
        format!("${x:.4}")
    } else {
        format!("${x:.2}")
    }
}

fn window_options(selected: &str) -> String {
    Window::ALL
        .iter()
        .map(|w| {
            let s = w.as_str();
            format!("<option{}>{s}</option>", if s == selected { " selected" } else { "" })
        })
        .collect()
}

pub fn render(admin: &Admin, message: Option<&str>, new_key: Option<(&str, &str)>, log_agent: Option<&str>) -> String {
    let gw = &admin.gw;
    let store = &gw.store;
    let mut b = String::new();
    let _ = write!(
        b,
        "<main><header><h1>search-gateway<small>v{}</small></h1>\
         <form class=\"inline\" method=\"post\" action=\"/dashboard/keluar\"><button class=\"ghost\">Keluar</button></form></header>",
        env!("CARGO_PKG_VERSION")
    );
    if let Some(m) = message {
        let _ = write!(b, "<div class=\"note\">{}</div>", esc(m));
    }
    if let Some((name, key)) = new_key {
        let _ = write!(
            b,
            "<div class=\"key\"><strong>Kunci untuk agen {}</strong>. Simpan sekarang, kunci ini tidak bisa ditampilkan lagi.<code>{}</code></div>",
            esc(name),
            esc(key)
        );
    }

    // Akun TinyFish
    let rows = store.list_upstream_keys().unwrap_or_default();
    let status: std::collections::HashMap<String, crate::pool::KeyStatus> =
        gw.pool.status().into_iter().map(|s| (s.name.clone(), s)).collect();
    let active = rows.iter().filter(|r| r.enabled).count();
    let _ = write!(
        b,
        "<h2 id=\"akun\">Akun TinyFish <span>{} kunci, {active} aktif; urutan = urutan fallback; saldo minimum ${:.2} untuk layanan berbayar</span></h2>\
         <div class=\"scroll\"><table><tr><th>#</th><th>Akun</th><th>Kunci</th><th>Asal</th><th class=\"n\">Saldo</th><th>Status</th><th>Urutan</th><th></th></tr>",
        rows.len(),
        gw.cfg.fallback.min_balance_usd
    );
    let mut first_active = true;
    for (i, row) in rows.iter().enumerate() {
        let st = status.get(&row.name);
        let saldo = match st.and_then(|s| s.balance_usd) {
            Some(x) if x < gw.cfg.fallback.min_balance_usd => format!("<span class=\"warn\">${x:.2}</span>"),
            Some(x) => format!("${x:.2}"),
            None if row.enabled => "<span class=\"muted\">belum terbaca</span>".into(),
            None => String::new(),
        };
        let state = match st {
            _ if !row.enabled => "<span class=\"muted\">nonaktif</span>".to_string(),
            None => "<span class=\"bad\">kunci kosong di .env</span>".to_string(),
            Some(s) if s.resting.is_empty() => "<span class=\"ok\">siap</span>".to_string(),
            Some(s) => s
                .resting
                .iter()
                .map(|r| {
                    let scope = if r.scope == "*" { "semua layanan".to_string() } else { esc(&r.scope) };
                    format!(
                        "<span class=\"bad\">istirahat</span> {scope}: {} <span class=\"muted\">({} lagi)</span>",
                        esc(&r.reason),
                        crate::agents::human_secs(r.seconds_left as i64)
                    )
                })
                .collect::<Vec<_>>()
                .join("<br>"),
        };
        let label = if row.enabled && st.is_some() && first_active {
            first_active = false;
            " <span class=\"muted\">utama</span>"
        } else {
            ""
        };
        let name = esc(&row.name);
        let source = match (&row.source[..], &row.env_var) {
            ("env", Some(v)) => format!("config <span class=\"mono muted\">{}</span>", esc(v)),
            _ => "manual".to_string(),
        };
        let hidden = format!("<input type=\"hidden\" name=\"nama\" value=\"{name}\">");
        let mv = |dir: &str, label: &str, disabled: bool| {
            format!(
                "<form class=\"inline\" method=\"post\" action=\"/dashboard/akun/geser\">{hidden}<input type=\"hidden\" name=\"arah\" value=\"{dir}\">\
                 <button class=\"ghost\" title=\"{label}\" aria-label=\"{label}\"{}>{}</button></form>",
                if disabled { " disabled" } else { "" },
                if dir == "naik" { "↑" } else { "↓" }
            )
        };
        let toggle = format!(
            "<form class=\"inline\" method=\"post\" action=\"/dashboard/akun/aktif\">{hidden}<input type=\"hidden\" name=\"aktif\" value=\"{}\">\
             <button class=\"ghost\">{}</button></form>",
            if row.enabled { "0" } else { "1" },
            if row.enabled { "Nonaktifkan" } else { "Aktifkan" }
        );
        let remove = if row.source == "manual" {
            format!(
                " <form class=\"inline\" method=\"post\" action=\"/dashboard/akun/hapus\">{hidden}<button class=\"danger\">Hapus</button></form>"
            )
        } else {
            String::new()
        };
        let _ = write!(
            b,
            "<tr><td class=\"mono\">{}</td><td>{name}{label}</td><td class=\"mono\">{}</td><td>{source}</td><td class=\"n\">{saldo}</td>\
             <td>{state}</td><td>{}{}</td><td>{toggle}{remove}</td></tr>",
            i + 1,
            esc(&row.hint),
            mv("naik", "Naikkan", i == 0),
            mv("turun", "Turunkan", i + 1 == rows.len()),
        );
    }
    if rows.is_empty() {
        b.push_str("<tr><td colspan=\"8\" class=\"muted\">Belum ada kunci TinyFish. Tambahkan di bawah ini.</td></tr>");
    }
    let _ = write!(
        b,
        "</table></div><form class=\"row\" method=\"post\" action=\"/dashboard/akun/tambah\">\
         <label>Nama akun<input name=\"nama\" required pattern=\"[A-Za-z0-9._\\-]+\" maxlength=\"40\" placeholder=\"akun{}\"></label>\
         <label>Kunci TinyFish<input type=\"password\" name=\"kunci\" required size=\"34\" autocomplete=\"off\" placeholder=\"sk-tinyfish-…\"></label>\
         <label>Posisi<input name=\"posisi\" inputmode=\"numeric\" size=\"4\" placeholder=\"akhir\"></label>\
         <button>Tambah kunci</button>\
         <span class=\"muted\" style=\"flex-basis:100%;font-size:13px\">Kunci manual disimpan di basis data gateway dan tidak pernah tampil lagi utuh.</span></form>\
         <form method=\"post\" action=\"/dashboard/saldo\" style=\"margin-top:8px\"><button class=\"ghost\">Baca ulang saldo</button></form>",
        rows.len() + 1
    );

    // Agen
    b.push_str(
        "<h2>Agen <span>kunci gateway per agen</span></h2><div class=\"scroll\"><table><tr><th>Agen</th><th>Kunci</th><th>Izin tool</th>\
         <th class=\"n\">Req hari</th><th class=\"n\">Req bulan</th><th class=\"n\">USD hari</th><th class=\"n\">USD bulan</th><th></th></tr>",
    );
    let agents = store.list_agents().unwrap_or_default();
    for a in &agents {
        let tools = a.allowed_tools.as_ref().map(|t| t.join(", ")).unwrap_or_else(|| "*".into());
        let revoked = a.revoked_at.is_some();
        let n = |s: &str, w| store.count_calls(&a.name, s, w).unwrap_or(0);
        let c = |w| store.spend(&a.name, "*", w).unwrap_or(0.0);
        let name = esc(&a.name);
        let actions = if revoked {
            format!(
                "<span class=\"bad\">dicabut</span> <form class=\"inline\" method=\"post\" action=\"/dashboard/agen/putar\">\
                 <input type=\"hidden\" name=\"nama\" value=\"{name}\"><button class=\"ghost\">Aktifkan dengan kunci baru</button></form>"
            )
        } else {
            format!(
                "<form class=\"inline\" method=\"post\" action=\"/dashboard/agen/putar\"><input type=\"hidden\" name=\"nama\" value=\"{name}\">\
                 <button class=\"ghost\">Ganti kunci</button></form> \
                 <form class=\"inline\" method=\"post\" action=\"/dashboard/agen/cabut\"><input type=\"hidden\" name=\"nama\" value=\"{name}\">\
                 <button class=\"danger\">Cabut</button></form>"
            )
        };
        let _ = write!(
            b,
            "<tr><td><a href=\"/dashboard?agen={}#log\">{name}</a></td><td class=\"mono\">{}…</td>\
             <td><form class=\"inline\" method=\"post\" action=\"/dashboard/agen/izin\"><input type=\"hidden\" name=\"nama\" value=\"{name}\">\
             <input name=\"tool\" value=\"{}\" size=\"26\" title=\"nama tool, group:layanan, atau *\"> <button class=\"ghost\">Simpan</button></form></td>\
             <td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td>{actions}</td></tr>",
            urlencode(&a.name),
            esc(&a.prefix),
            esc(&tools),
            n("*", Window::Day),
            n("*", Window::Month),
            usd(c(Window::Day)),
            usd(c(Window::Month)),
        );
    }
    if agents.is_empty() {
        b.push_str("<tr><td colspan=\"8\" class=\"muted\">Belum ada agen.</td></tr>");
    }
    b.push_str(
        "</table></div><form class=\"row\" method=\"post\" action=\"/dashboard/agen/buat\">\
         <label>Nama agen<input name=\"nama\" required pattern=\"[A-Za-z0-9._\\-]+\" placeholder=\"clite\"></label>\
         <label>Izin tool<input name=\"tool\" size=\"34\" placeholder=\"* atau search, group:research\"></label>\
         <button>Buat kunci</button></form>",
    );

    // Limit
    b.push_str(
        "<h2>Limit <span>jendela bergulir; bulan = 30 hari; biaya = perkiraan dari tabel harga</span></h2>\
         <div class=\"scroll\"><table><tr><th>Agen</th><th>Lingkup</th><th>Per</th><th class=\"n\">Request</th><th class=\"n\">Terpakai</th>\
         <th class=\"n\">USD</th><th class=\"n\">Terpakai</th><th></th></tr>",
    );
    let limits = store.list_limits(None).unwrap_or_default();
    for l in &limits {
        let used_req = store.count_calls(&l.agent, &l.scope, l.window).unwrap_or(0);
        let used_usd = store.spend(&l.agent, &l.scope, l.window).unwrap_or(0.0);
        let req_cls = match l.max_requests {
            Some(m) if used_req >= m => "bad",
            Some(m) if used_req * 5 >= m * 4 => "warn",
            _ => "",
        };
        let usd_cls = match l.max_usd {
            Some(m) if used_usd >= m => "bad",
            Some(m) if used_usd >= m * 0.8 => "warn",
            _ => "",
        };
        let _ = write!(
            b,
            "<tr><td>{}</td><td class=\"mono\">{}</td><td>{}</td><td class=\"n\">{}</td><td class=\"n {req_cls}\">{used_req}</td>\
             <td class=\"n\">{}</td><td class=\"n {usd_cls}\">{}</td><td><form class=\"inline\" method=\"post\" action=\"/dashboard/limit/hapus\">\
             <input type=\"hidden\" name=\"agen\" value=\"{}\"><input type=\"hidden\" name=\"lingkup\" value=\"{}\">\
             <input type=\"hidden\" name=\"jendela\" value=\"{}\"><button class=\"danger\">Hapus</button></form></td></tr>",
            esc(&l.agent),
            esc(&l.scope),
            l.window.as_str(),
            l.max_requests.map(|m| m.to_string()).unwrap_or_else(|| "–".into()),
            l.max_usd.map(|m| format!("${m:.2}")).unwrap_or_else(|| "–".into()),
            usd(used_usd),
            esc(&l.agent),
            esc(&l.scope),
            l.window.as_str(),
        );
    }
    if limits.is_empty() {
        b.push_str("<tr><td colspan=\"8\" class=\"muted\">Belum ada limit. Tanpa limit, agen boleh memanggil sebanyak-banyaknya.</td></tr>");
    }
    let agent_opts: String = agents
        .iter()
        .filter(|a| a.revoked_at.is_none())
        .map(|a| format!("<option>{}</option>", esc(&a.name)))
        .collect();
    let _ = write!(
        b,
        "</table></div><form class=\"row\" method=\"post\" action=\"/dashboard/limit/pasang\">\
         <label>Agen<select name=\"agen\">{agent_opts}</select></label>\
         <label>Lingkup<input name=\"lingkup\" value=\"*\" size=\"20\" title=\"*, group:layanan, atau nama tool\"></label>\
         <label>Per<select name=\"jendela\">{}</select></label>\
         <label>Maks request<input name=\"request\" inputmode=\"numeric\" size=\"8\"></label>\
         <label>Maks USD<input name=\"usd\" inputmode=\"decimal\" size=\"8\"></label>\
         <button>Pasang limit</button></form>",
        window_options("hari")
    );

    // Log
    let calls = store.recent_calls(log_agent, 100).unwrap_or_default();
    let filter = match log_agent {
        Some(a) => format!("agen {} · <a href=\"/dashboard#log\">semua</a>", esc(a)),
        None => "100 terakhir".into(),
    };
    let _ = write!(
        b,
        "<h2 id=\"log\">Log <span>{filter}</span></h2><div class=\"scroll\"><table><tr><th>Waktu (WIB)</th><th>Agen</th><th>Tool</th><th>Akun</th>\
         <th>Status</th><th class=\"n\">ms</th><th class=\"n\">USD</th><th>Catatan</th></tr>"
    );
    for c in &calls {
        let cls = match c.status.as_str() {
            "ok" => "ok",
            "ditolak" => "warn",
            "error" => "bad",
            _ => "muted",
        };
        let cost = if c.cost_usd == 0.0 {
            "–".to_string()
        } else if c.cost_final {
            usd(c.cost_usd)
        } else {
            format!("~{}", usd(c.cost_usd))
        };
        let _ = write!(
            b,
            "<tr><td class=\"mono\">{}</td><td>{}</td><td class=\"mono\">{}</td><td>{}</td><td class=\"{cls}\">{}</td>\
             <td class=\"n\">{}</td><td class=\"n\">{cost}</td><td class=\"muted\">{}</td></tr>",
            wib(c.ts),
            esc(&c.agent),
            esc(&c.tool),
            esc(c.upstream_key.as_deref().unwrap_or("–")),
            esc(&c.status),
            c.duration_ms.map(|d| d.to_string()).unwrap_or_default(),
            esc(c.note.as_deref().unwrap_or("")),
        );
    }
    if calls.is_empty() {
        b.push_str("<tr><td colspan=\"8\" class=\"muted\">Belum ada panggilan.</td></tr>");
    }
    b.push_str("</table></div>");

    // Harga
    b.push_str(
        "<h2>Harga <span>ubah di [harga] gateway.toml</span></h2><div class=\"scroll\"><table><tr><th>Tool / layanan</th>\
         <th class=\"n\">Per panggilan</th><th class=\"n\">Per step</th><th class=\"n\">Per menit</th><th class=\"n\">Per baris</th><th>Ditahan di awal</th></tr>",
    );
    for (k, p) in gw.pricing.table() {
        let held = match (p.estimate_steps > 0.0, p.estimate_minutes > 0.0) {
            (true, _) => format!("{} step", p.estimate_steps),
            (_, true) => format!("{} menit", p.estimate_minutes),
            _ if p.per_row > 0.0 => "target_rows (40)".into(),
            _ => String::new(),
        };
        let cell = |x: f64| if x == 0.0 { "–".to_string() } else { format!("${x}") };
        let _ = write!(
            b,
            "<tr><td class=\"mono\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"muted\">{held}</td></tr>",
            esc(k),
            cell(p.per_call),
            cell(p.per_step),
            cell(p.per_minute),
            cell(p.per_row)
        );
    }
    b.push_str("</table></div></main>");
    shell(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_html() {
        assert_eq!(esc("<a href=\"x\">&'"), "&lt;a href=&quot;x&quot;&gt;&amp;&#39;");
    }

    #[test]
    fn urlencode_pesan() {
        assert_eq!(urlencode("a b/é"), "a%20b%2F%C3%A9");
    }

    #[test]
    fn cookie_dibaca() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "x=1; sgw_admin=abc; y=2".parse().unwrap());
        assert_eq!(cookie(&h, COOKIE).as_deref(), Some("abc"));
    }

    #[test]
    fn asal_lain_ditolak() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "gw.local:8787".parse().unwrap());
        assert!(same_origin(&h));
        h.insert(header::ORIGIN, "http://gw.local:8787".parse().unwrap());
        assert!(same_origin(&h));
        h.insert(header::ORIGIN, "https://jahat.example".parse().unwrap());
        assert!(!same_origin(&h));
    }
}
