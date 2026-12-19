//! Perkiraan biaya panggilan dalam USD, dari tabel harga di config.
//!
//! TinyFish tidak mengembalikan biaya per panggilan, jadi angka di sini perkiraan dari
//! halaman pricing. Untuk agent dan browser, biaya ditahan dari perkiraan di awal lalu
//! dikoreksi saat hasil run memuat `num_of_steps` atau sesi browser memuat `duration_ms`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Price {
    /// Harga tetap per panggilan.
    #[serde(default)]
    pub per_call: f64,
    /// Harga per step agent, dengan perkiraan jumlah step untuk ditahan di awal.
    #[serde(default)]
    pub per_step: f64,
    #[serde(default)]
    pub estimate_steps: f64,
    /// Harga per menit sesi browser, dengan perkiraan lama sesi.
    #[serde(default)]
    pub per_minute: f64,
    #[serde(default)]
    pub estimate_minutes: f64,
    /// Harga per baris dataset. Jumlah baris dari argumen `target_rows`, atau 40.
    #[serde(default)]
    pub per_row: f64,
}

/// Harga default dari tinyfish.ai/pricing (dibaca 19 Desember 2026), paket Hobby:
/// search dan fetch gratis dalam kuota hariannya.
pub fn default_prices() -> BTreeMap<String, Price> {
    let mut m = BTreeMap::new();
    let p = |f: fn(&mut Price)| {
        let mut x = Price::default();
        f(&mut x);
        x
    };
    m.insert("search".into(), Price::default());
    m.insert("fetch".into(), Price::default());
    m.insert("run_web_automation".into(), p(|x| { x.per_step = 0.016; x.estimate_steps = 25.0 }));
    m.insert("run_web_automation_async".into(), p(|x| { x.per_step = 0.016; x.estimate_steps = 25.0 }));
    m.insert("run_deep_research_async".into(), p(|x| x.per_call = 2.0));
    m.insert("run_deep_research_async:max".into(), p(|x| x.per_call = 3.0));
    m.insert("create_monitor".into(), p(|x| x.per_call = 0.005));
    m.insert("run_monitor".into(), p(|x| x.per_call = 0.005));
    m.insert("create_dataset".into(), p(|x| x.per_row = 0.10));
    m.insert("populate_dataset".into(), p(|x| x.per_row = 0.10));
    m.insert("create_browser_session".into(), p(|x| { x.per_minute = 0.002; x.estimate_minutes = 15.0 }));
    m
}

pub struct Pricing {
    table: BTreeMap<String, Price>,
}

/// Koreksi biaya dari hasil yang memuat angka pemakaian sebenarnya.
#[derive(Debug, Clone, PartialEq)]
pub enum Actual {
    Steps(f64),
    Minutes(f64),
    Rows(f64),
}

impl Pricing {
    /// Tabel config menimpa default per kunci; kunci yang tidak disebut tetap default.
    pub fn new(overrides: &BTreeMap<String, Price>) -> Pricing {
        let mut table = default_prices();
        for (k, v) in overrides {
            table.insert(k.clone(), v.clone());
        }
        Pricing { table }
    }

    pub fn table(&self) -> &BTreeMap<String, Price> {
        &self.table
    }

    /// Harga yang berlaku: `tool:mode`, lalu nama tool, lalu kelompok layanan.
    pub fn price_for(&self, tool: &str, args: Option<&Map<String, Value>>) -> Option<&Price> {
        if let Some(mode) = args.and_then(|a| a.get("mode")).and_then(Value::as_str) {
            if let Some(p) = self.table.get(&format!("{tool}:{mode}")) {
                return Some(p);
            }
        }
        self.table.get(tool).or_else(|| self.table.get(crate::tools::group(tool)))
    }

    /// Perkiraan biaya yang ditahan saat panggilan masuk.
    pub fn estimate(&self, tool: &str, args: &Map<String, Value>) -> f64 {
        let Some(p) = self.price_for(tool, Some(args)) else { return 0.0 };
        let rows = args.get("target_rows").and_then(Value::as_f64).unwrap_or(40.0);
        round(p.per_call + p.per_step * p.estimate_steps + p.per_minute * p.estimate_minutes + p.per_row * rows)
    }

    /// Biaya sebenarnya setelah angka pemakaian diketahui.
    pub fn actual(&self, tool: &str, mode: Option<&str>, actual: &Actual) -> Option<f64> {
        let p = match mode {
            Some(m) => self.table.get(&format!("{tool}:{m}")).or_else(|| self.price_for(tool, None)),
            None => self.price_for(tool, None),
        }?;
        Some(round(match actual {
            Actual::Steps(n) => p.per_call + p.per_step * n,
            Actual::Minutes(n) => p.per_call + p.per_minute * n.ceil(),
            Actual::Rows(n) => p.per_call + p.per_row * n,
        }))
    }
}

fn round(x: f64) -> f64 {
    (x * 1_000_000.0).round() / 1_000_000.0
}

/// Angka pemakaian sebenarnya di hasil tool, per ID sumber daya, beserta apakah sudah
/// final (run selesai, sesi berakhir).
pub fn actuals_in_result(result: &Value) -> Vec<(String, Actual, bool)> {
    let mut out = Vec::new();
    let mut visit = |v: &Value| walk(v, &mut out);
    if let Some(sc) = result.get("structuredContent") {
        visit(sc);
    }
    if let Some(items) = result.get("content").and_then(Value::as_array) {
        for item in items {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                if let Ok(v) = serde_json::from_str::<Value>(text.trim()) {
                    visit(&v);
                }
            }
        }
    }
    out
}

fn terminal(status: Option<&str>) -> bool {
    matches!(
        status.map(str::to_ascii_uppercase).as_deref(),
        Some("COMPLETED" | "FAILED" | "CANCELLED" | "CANCELED" | "SUCCEEDED" | "DONE" | "CLOSED" | "TERMINATED" | "ENDED")
    )
}

fn walk(v: &Value, out: &mut Vec<(String, Actual, bool)>) {
    match v {
        Value::Object(m) => {
            let status = m.get("status").and_then(Value::as_str);
            if let (Some(id), Some(n)) = (m.get("run_id").and_then(Value::as_str), m.get("num_of_steps").and_then(Value::as_f64)) {
                out.push((id.to_string(), Actual::Steps(n), terminal(status)));
            }
            if let (Some(id), Some(ms)) = (m.get("session_id").and_then(Value::as_str), m.get("duration_ms").and_then(Value::as_f64)) {
                let ended = m.get("end_time").is_some_and(|e| !e.is_null()) || terminal(status);
                out.push((id.to_string(), Actual::Minutes(ms / 60_000.0), ended));
            }
            if let (Some(id), Some(n)) = (m.get("dataset_id").and_then(Value::as_str), m.get("row_count").and_then(Value::as_f64)) {
                out.push((id.to_string(), Actual::Rows(n), terminal(status)));
            }
            for val in m.values() {
                if val.is_object() || val.is_array() {
                    walk(val, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|i| walk(i, out)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn perkiraan_default() {
        let p = Pricing::new(&BTreeMap::new());
        assert_eq!(p.estimate("search", &args(json!({}))), 0.0);
        assert_eq!(p.estimate("run_web_automation_async", &args(json!({}))), 0.4);
        assert_eq!(p.estimate("run_deep_research_async", &args(json!({"mode": "max"}))), 3.0);
        assert_eq!(p.estimate("run_deep_research_async", &args(json!({"mode": "deep"}))), 2.0);
        assert_eq!(p.estimate("create_dataset", &args(json!({"target_rows": 10}))), 1.0);
        assert_eq!(p.estimate("create_browser_session", &args(json!({}))), 0.03);
        assert_eq!(p.estimate("get_run", &args(json!({}))), 0.0);
    }

    #[test]
    fn config_menimpa_default() {
        let mut o = BTreeMap::new();
        o.insert("search".into(), Price { per_call: 0.005, ..Default::default() });
        let p = Pricing::new(&o);
        assert_eq!(p.estimate("search", &args(json!({}))), 0.005);
        assert_eq!(p.estimate("fetch_content", &args(json!({}))), 0.0);
    }

    #[test]
    fn biaya_sebenarnya() {
        let p = Pricing::new(&BTreeMap::new());
        assert_eq!(p.actual("run_web_automation_async", None, &Actual::Steps(10.0)), Some(0.16));
        assert_eq!(p.actual("create_browser_session", None, &Actual::Minutes(2.1)), Some(0.006));
        assert_eq!(p.actual("create_dataset", None, &Actual::Rows(7.0)), Some(0.7));
    }

    #[test]
    fn angka_pemakaian_dari_hasil() {
        let r = json!({"content": [{"type": "text", "text": "{\"run_id\":\"r1\",\"status\":\"COMPLETED\",\"num_of_steps\":12}"}]});
        assert_eq!(actuals_in_result(&r), vec![("r1".into(), Actual::Steps(12.0), true)]);
        let r = json!({"structuredContent": {"items": [{"session_id": "s1", "duration_ms": 90000, "end_time": null}]}});
        assert_eq!(actuals_in_result(&r), vec![("s1".into(), Actual::Minutes(1.5), false)]);
        let r = json!({"structuredContent": {"run_id": "r2", "status": "RUNNING", "num_of_steps": null}});
        assert!(actuals_in_result(&r).is_empty());
    }
}
