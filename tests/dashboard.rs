mod common;

use common::Mock;
use reqwest::redirect::Policy;

const ADMIN: &str = "rahasia-admin";

async fn start(m: &Mock, token: Option<&str>) -> (String, std::sync::Arc<search_gateway::gateway::Gateway>) {
    let gw = m.gateway("");
    let app = search_gateway::server::router_with_admin(gw.clone(), token.map(String::from));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), gw)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().redirect(Policy::none()).build().unwrap()
}

async fn login(base: &str) -> String {
    let r = client().post(format!("{base}/dashboard/masuk")).form(&[("token", ADMIN)]).send().await.unwrap();
    assert_eq!(r.status(), 303);
    let c = r.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict"));
    c.split(';').next().unwrap().to_string()
}

#[tokio::test]
async fn dashboard_mati_tanpa_token_admin() {
    let m = Mock::start().await;
    let (base, _) = start(&m, None).await;
    assert_eq!(client().get(format!("{base}/dashboard")).send().await.unwrap().status(), 404);
    let r = client().post(format!("{base}/dashboard/masuk")).form(&[("token", "")]).send().await.unwrap();
    assert_eq!(r.status(), 404);
}

#[tokio::test]
async fn masuk_dan_token_salah() {
    let m = Mock::start().await;
    let (base, _) = start(&m, Some(ADMIN)).await;
    let page = client().get(format!("{base}/dashboard")).send().await.unwrap().text().await.unwrap();
    assert!(page.contains("name=\"token\""));
    let r = client().post(format!("{base}/dashboard/masuk")).form(&[("token", "salah")]).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let cookie = login(&base).await;
    let page = client().get(format!("{base}/dashboard")).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
    assert!(page.contains("Akun TinyFish") && page.contains("cadangan2"));
    // Sesi palsu tidak berlaku.
    let page = client().get(format!("{base}/dashboard")).header("cookie", "sgw_admin=palsu").send().await.unwrap().text().await.unwrap();
    assert!(page.contains("name=\"token\""));
}

#[tokio::test]
async fn buat_agen_dan_pasang_limit() {
    let m = Mock::start().await;
    let (base, gw) = start(&m, Some(ADMIN)).await;
    let cookie = login(&base).await;
    let page = client()
        .post(format!("{base}/dashboard/agen/buat"))
        .header("cookie", &cookie)
        .form(&[("nama", "openclaw"), ("tool", "search, group:research")])
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("Kunci untuk agen openclaw"));
    let key_start = page.find("<code>sgw_").unwrap() + 6;
    let key = &page[key_start..key_start + 44];
    assert_eq!(gw.store.agent_by_key(key).unwrap().unwrap().name, "openclaw");
    assert_eq!(gw.store.agent_by_name("openclaw").unwrap().unwrap().allowed_tools.unwrap(), ["search", "group:research"]);

    let r = client()
        .post(format!("{base}/dashboard/limit/pasang"))
        .header("cookie", &cookie)
        .form(&[("agen", "openclaw"), ("lingkup", "group:research"), ("jendela", "hari"), ("request", "5"), ("usd", "4,5")])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 303);
    let l = gw.store.list_limits(Some("openclaw")).unwrap();
    assert_eq!((l[0].max_requests, l[0].max_usd), (Some(5), Some(4.5)));

    let r = client()
        .post(format!("{base}/dashboard/agen/cabut"))
        .header("cookie", &cookie)
        .form(&[("nama", "openclaw")])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 303);
    assert!(gw.store.agent_by_key(key).unwrap().is_none());
}

#[tokio::test]
async fn tanpa_sesi_atau_dari_situs_lain_ditolak() {
    let m = Mock::start().await;
    let (base, gw) = start(&m, Some(ADMIN)).await;
    let r = client().post(format!("{base}/dashboard/agen/buat")).form(&[("nama", "x")]).send().await.unwrap();
    assert_eq!(r.status(), 303);
    assert!(gw.store.agent_by_name("x").unwrap().is_none());
    let cookie = login(&base).await;
    let r = client()
        .post(format!("{base}/dashboard/agen/buat"))
        .header("cookie", &cookie)
        .header("origin", "https://jahat.example")
        .form(&[("nama", "x")])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert!(gw.store.agent_by_name("x").unwrap().is_none());
}

#[tokio::test]
async fn isi_log_di_escape() {
    let m = Mock::start().await;
    let (base, gw) = start(&m, Some(ADMIN)).await;
    gw.store.create_agent("a", None).unwrap();
    gw.store.log_rejected("a", "search", "<script>alert(1)</script>").unwrap();
    let cookie = login(&base).await;
    let page = client().get(format!("{base}/dashboard?pesan=%3Cb%3Ehalo")).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
    assert!(!page.contains("<script>alert") && page.contains("&lt;script&gt;alert(1)"));
    assert!(!page.contains("<b>halo") && page.contains("&lt;b&gt;halo"));
}

#[tokio::test]
async fn keluar_menghapus_sesi() {
    let m = Mock::start().await;
    let (base, _) = start(&m, Some(ADMIN)).await;
    let cookie = login(&base).await;
    client().post(format!("{base}/dashboard/keluar")).header("cookie", &cookie).send().await.unwrap();
    let page = client().get(format!("{base}/dashboard")).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
    assert!(page.contains("name=\"token\""));
}

#[tokio::test]
async fn kelola_kunci_tinyfish_dari_dashboard() {
    let m = Mock::start().await;
    let (base, gw) = start(&m, Some(ADMIN)).await;
    let cookie = login(&base).await;
    let post = |path: &'static str, form: Vec<(&'static str, &'static str)>| {
        let base = base.clone();
        let cookie = cookie.clone();
        async move {
            client().post(format!("{base}{path}")).header("cookie", cookie).form(&form).send().await.unwrap()
        }
    };
    let r = post("/dashboard/akun/tambah", vec![("nama", "akun4"), ("kunci", "sk-mock-akun4"), ("posisi", "")]).await;
    assert_eq!(r.status(), 303);
    let names = |gw: &search_gateway::gateway::Gateway| gw.pool.clients().iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&gw), ["utama", "cadangan1", "cadangan2", "akun4"]);

    post("/dashboard/akun/geser", vec![("nama", "akun4"), ("arah", "naik")]).await;
    assert_eq!(names(&gw), ["utama", "cadangan1", "akun4", "cadangan2"]);
    post("/dashboard/akun/aktif", vec![("nama", "utama"), ("aktif", "0")]).await;
    assert_eq!(names(&gw), ["cadangan1", "akun4", "cadangan2"]);

    let page = client().get(format!("{base}/dashboard")).header("cookie", &cookie).send().await.unwrap().text().await.unwrap();
    assert!(page.contains("4 kunci, 3 aktif"));
    assert!(page.contains("…kun4") && !page.contains("sk-mock-akun4"), "kunci utuh tidak boleh tampil");
    assert!(page.contains("type=\"password\" name=\"kunci\""));

    // Kunci dari config tidak bisa dihapus dari dashboard, kunci manual bisa.
    post("/dashboard/akun/hapus", vec![("nama", "cadangan2")]).await;
    assert_eq!(gw.store.list_upstream_keys().unwrap().len(), 4);
    post("/dashboard/akun/hapus", vec![("nama", "akun4")]).await;
    assert_eq!(names(&gw), ["cadangan1", "cadangan2"]);

    let r = post("/dashboard/akun/tambah", vec![("nama", "x"), ("kunci", "pendek"), ("posisi", "")]).await;
    assert!(r.headers()["location"].to_str().unwrap().contains("Gagal"));
}
