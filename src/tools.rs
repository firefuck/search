//! Pengetahuan tentang tool TinyFish: kelompok layanan, tool yang aman diulang,
//! tool yang hasilnya dikumpulkan dari semua akun, dan cara mencari ID di argumen
//! serta hasil.

use serde_json::{Map, Value};

/// Nama parameter tambahan dari gateway untuk memilih akun pada tool daftar/saldo.
pub const ACCOUNT_ARG: &str = "akun";

/// Kelompok layanan sebuah tool. Dipakai untuk saldo minimum, jeda per layanan dan harga.
pub fn group(tool: &str) -> &'static str {
    match tool {
        "search" | "get_search_usage" => "search",
        "fetch_content" | "list_fetch_usage" => "fetch",
        "run_web_automation" | "run_web_automation_async" | "get_run" | "wait_for_run"
        | "list_runs" | "cancel_run" | "batch_status" | "batch_cancel" => "agent",
        t if t.contains("deep_research") => "research",
        t if t.contains("monitor") => "monitor",
        t if t.contains("dataset") => "dataset",
        t if t.contains("browser_session") => "browser",
        t if t.contains("profile") => "profile",
        "get_wallet" | "top_up_wallet" => "wallet",
        _ => "lain",
    }
}

/// Tool yang hasilnya per akun dan tidak menyentuh sumber daya tertentu. Tanpa
/// parameter `akun`, gateway memanggil semua akun dan menggabungkan hasilnya.
pub fn is_fan_out(tool: &str) -> bool {
    matches!(
        tool,
        "list_runs"
            | "list_deep_research"
            | "list_monitors"
            | "list_datasets"
            | "list_profiles"
            | "list_browser_sessions"
            | "get_search_usage"
            | "list_fetch_usage"
            | "get_wallet"
    )
}

/// Tool yang hanya membaca, jadi aman diulang di kunci lain walau permintaan pertama
/// mungkin sudah sampai ke TinyFish (timeout, koneksi putus, error 500).
pub fn is_read_only(tool: &str) -> bool {
    tool == "search"
        || tool == "fetch_content"
        || tool == "plan_dataset"
        || tool == "guide_next_step"
        || tool.starts_with("get_")
        || tool.starts_with("list_")
        || tool == "batch_status"
}

/// Kunci argumen yang bukan ID sumber daya walau namanya berakhiran `_id`.
fn ignored_id_key(key: &str) -> bool {
    matches!(key, "request_id" | "idempotency_key" | "trace_id")
}

fn is_id_key(key: &str) -> bool {
    (key.ends_with("_id") || key.ends_with("_ids")) && !ignored_id_key(key)
}

/// ID sumber daya yang disebut di argumen tingkat atas sebuah panggilan.
pub fn ids_in_args(args: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in args {
        if !is_id_key(k) {
            continue;
        }
        match v {
            Value::String(s) if !s.is_empty() => out.push(s.clone()),
            Value::Array(items) => {
                out.extend(items.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).map(String::from))
            }
            _ => {}
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Cari ID sumber daya di hasil tool: `structuredContent` dan teks yang berisi JSON.
pub fn ids_in_result(result: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(sc) = result.get("structuredContent") {
        collect_ids(sc, true, &mut out);
    }
    if let Some(items) = result.get("content").and_then(Value::as_array) {
        for item in items {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                if let Ok(v) = serde_json::from_str::<Value>(text.trim()) {
                    collect_ids(&v, true, &mut out);
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn collect_ids(v: &Value, top: bool, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                let take = is_id_key(k) || (top && k == "id");
                match val {
                    Value::String(s) if take && !s.is_empty() && s.len() <= 200 => out.push(s.clone()),
                    Value::Array(items) if take => {
                        out.extend(items.iter().filter_map(Value::as_str).map(String::from))
                    }
                    // Daftar sumber daya (list_runs dan sejenisnya): `id` tiap entri ikut dicatat.
                    Value::Array(items) if is_resource_list(k) => {
                        for item in items {
                            collect_ids(item, true, out);
                        }
                    }
                    _ => collect_ids(val, false, out),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_ids(item, top, out);
            }
        }
        _ => {}
    }
}

fn is_resource_list(key: &str) -> bool {
    matches!(
        key,
        "runs" | "monitors" | "datasets" | "sessions" | "browser_sessions" | "profiles" | "research_runs" | "data" | "items"
    )
}

/// Kode error TinyFish yang muncul di teks atau `structuredContent` hasil tool.
pub fn error_code_in_result(result: &Value) -> Option<String> {
    if let Some(code) = result.pointer("/structuredContent/error/code").and_then(Value::as_str) {
        return Some(code.to_string());
    }
    let mut text = String::new();
    if let Some(items) = result.get("content").and_then(Value::as_array) {
        for item in items {
            if let Some(t) = item.get("text").and_then(Value::as_str) {
                text.push_str(t);
                text.push('\n');
            }
        }
    }
    find_known_code(&text)
}

pub const KNOWN_CODES: &[&str] = &[
    "MISSING_API_KEY",
    "INVALID_API_KEY",
    "UNAUTHORIZED",
    "FORBIDDEN",
    "INSUFFICIENT_CREDITS",
    "FREE_ALLOWANCE_EXHAUSTED",
    "RATE_LIMIT_EXCEEDED",
    "DAILY_LIMIT_EXCEEDED",
    "BILLING_REJECTED",
    "BACKEND_UNAVAILABLE",
    "SERVICE_BUSY",
    "INTERNAL_ERROR",
    "NOT_FOUND",
    "INVALID_INPUT",
];

pub fn find_known_code(text: &str) -> Option<String> {
    // Kode yang lebih spesifik dicek dulu, misalnya INVALID_API_KEY sebelum UNAUTHORIZED.
    KNOWN_CODES.iter().find(|c| contains_token(text, c)).map(|c| c.to_string())
}

fn contains_token(text: &str, token: &str) -> bool {
    let bytes = text.as_bytes();
    let mut start = 0;
    while let Some(pos) = text[start..].find(token) {
        let i = start + pos;
        let j = i + token.len();
        let before_ok = i == 0 || !is_code_char(bytes[i - 1]);
        let after_ok = j == bytes.len() || !is_code_char(bytes[j]);
        if before_ok && after_ok {
            return true;
        }
        start = j;
    }
    false
}

fn is_code_char(b: u8) -> bool {
    b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kelompok_tool() {
        assert_eq!(group("run_deep_research_async"), "research");
        assert_eq!(group("cancel_monitor"), "monitor");
        assert_eq!(group("get_dataset_rows"), "dataset");
        assert_eq!(group("close_browser_session"), "browser");
        assert_eq!(group("start_profile_setup_session"), "profile");
        assert_eq!(group("batch_cancel"), "agent");
        assert_eq!(group("search"), "search");
    }

    #[test]
    fn id_dari_argumen() {
        let args = json!({"run_ids": ["a", "b"], "monitor_id": "m1", "request_id": "x", "goal": "y"});
        assert_eq!(ids_in_args(args.as_object().unwrap()), vec!["a", "b", "m1"]);
    }

    #[test]
    fn id_dari_hasil_teks_json() {
        let r = json!({"content": [{"type": "text", "text": "{\"dataset_id\":\"d1\",\"run_id\":\"r1\",\"rows\":[{\"id\":\"row\"}]}"}]});
        assert_eq!(ids_in_result(&r), vec!["d1", "r1"]);
    }

    #[test]
    fn id_dari_daftar() {
        let r = json!({"structuredContent": {"runs": [{"id": "r1"}, {"run_id": "r2"}]}});
        assert_eq!(ids_in_result(&r), vec!["r1", "r2"]);
    }

    #[test]
    fn kode_error_sebagai_token_utuh() {
        let r = json!({"isError": true, "content": [{"type": "text", "text": "Error: INSUFFICIENT_CREDITS (402)"}]});
        assert_eq!(error_code_in_result(&r).as_deref(), Some("INSUFFICIENT_CREDITS"));
        assert_eq!(find_known_code("XNOT_FOUND"), None);
        assert_eq!(find_known_code("code=INVALID_API_KEY"), Some("INVALID_API_KEY".into()));
    }
}
