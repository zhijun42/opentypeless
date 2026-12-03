use std::{
    path::Path,
    sync::{Mutex, OnceLock},
};

use chrono::{Local, NaiveDate};
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter};

struct Ledger {
    conn: Mutex<Connection>,
    app: AppHandle,
}

static STORE: OnceLock<Ledger> = OnceLock::new();

pub(crate) fn initialize(app: AppHandle, path: &Path) -> rusqlite::Result<()> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS model_usage (
           day TEXT NOT NULL, service TEXT NOT NULL, provider TEXT NOT NULL, model TEXT NOT NULL,
           requests INTEGER NOT NULL, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
           audio_ms INTEGER NOT NULL, cost_nanos INTEGER NOT NULL, unpriced INTEGER NOT NULL,
           PRIMARY KEY (day, service, provider, model)
         );",
    )?;
    let _ = STORE.set(Ledger {
        conn: Mutex::new(conn),
        app,
    });
    Ok(())
}

#[derive(Debug, Default)]
pub(crate) struct Tokens {
    input: u64,
    cached: u64,
    output: u64,
}

impl Tokens {
    pub(crate) fn accumulate(&mut self, usage: &Value) {
        let number = |key: &str| usage[key].as_u64().unwrap_or(0).min(u32::MAX as u64);
        let cache_read = number("cache_read_input_tokens");
        if usage["prompt_tokens"].is_number() {
            self.input = self.input.max(number("prompt_tokens"));
        } else if usage["input_tokens"].is_number() {
            self.input = self
                .input
                .max(number("input_tokens") + cache_read + number("cache_creation_input_tokens"));
        }
        self.cached = self.cached.max(
            usage["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or(cache_read)
                .min(self.input),
        );
        self.output = self
            .output
            .max(number("completion_tokens").max(number("output_tokens")));
    }
}

fn record(
    service: &str,
    provider: &str,
    model: &str,
    tokens: Tokens,
    audio_ms: u64,
    cost_nanos: Option<u64>,
) {
    if let Some(store) = STORE.get() {
        let conn = store.conn.lock().unwrap_or_else(|error| error.into_inner());
        let db_int = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        let result = conn.execute(
            "INSERT INTO model_usage VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (day, service, provider, model) DO UPDATE SET
               requests = requests + 1, input_tokens = input_tokens + excluded.input_tokens,
               output_tokens = output_tokens + excluded.output_tokens, audio_ms = audio_ms + excluded.audio_ms,
               cost_nanos = cost_nanos + excluded.cost_nanos, unpriced = unpriced + excluded.unpriced",
            params![
                Local::now().date_naive().to_string(), service, provider, model, db_int(tokens.input),
                db_int(tokens.output), db_int(audio_ms), db_int(cost_nanos.unwrap_or(0)),
                i64::from(cost_nanos.is_none())
            ],
        );
        drop(conn);
        match result {
            Ok(_) => {
                let _ = store.app.emit_to("main", "model-usage:updated", ());
            }
            Err(error) => tracing::warn!("Could not record model usage: {error}"),
        }
    }
}

pub(crate) fn record_asr(region: &str, audio_ms: u64) {
    if audio_ms == 0 {
        return;
    }
    let price = if region == "international" { 660 } else { 330 };
    record(
        "asr",
        crate::stt::aliyun_qwen3_asr::ALIYUN_QWEN3_ASR_PROVIDER,
        "qwen3-asr-flash-realtime",
        Tokens::default(),
        audio_ms,
        Some(audio_ms.saturating_mul(price)),
    );
}

pub(crate) fn record_llm(provider: &str, model: &str, base_url: &str, tokens: Tokens) {
    let cost = estimate_llm(provider, model, base_url, &tokens);
    record("llm", provider, model, tokens, 0, cost);
}

fn estimate_llm(provider: &str, model: &str, base_url: &str, tokens: &Tokens) -> Option<u64> {
    if provider != "qwen" || model != "qwen3.8-flash" || tokens.input + tokens.output == 0 {
        return None;
    }
    let url = url::Url::parse(base_url).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    let host = url.host_str()?;
    let (input, cached, output) = match host {
        "dashscope.aliyuncs.com" => (800, 100, 2700),
        "dashscope-intl.aliyuncs.com" => (1094, 117, 3427),
        host if host.ends_with(".cn-beijing.maas.aliyuncs.com") => (800, 100, 2700),
        host if host.ends_with(".ap-southeast-1.maas.aliyuncs.com") => (1094, 117, 3427),
        _ => return None,
    };
    Some((tokens.input - tokens.cached) * input + tokens.cached * cached + tokens.output * output)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UsageDay {
    day: String,
    service: String,
    requests: i64,
    input_tokens: i64,
    output_tokens: i64,
    audio_ms: i64,
    cost_nanos: i64,
    unpriced: i64,
}

#[tauri::command]
pub(crate) fn get_model_usage<R: tauri::Runtime>(
    window: tauri::Window<R>,
    start_day: String,
    end_day: String,
) -> Result<Vec<UsageDay>, String> {
    if window.label() != "main" {
        return Err("Model usage is only available in the main window".into());
    }
    let parse = |day: &str| NaiveDate::parse_from_str(day, "%Y-%m-%d");
    let start = parse(&start_day).map_err(|_| "Invalid usage start date".to_string())?;
    let end = parse(&end_day).map_err(|_| "Invalid usage end date".to_string())?;
    if !(0..=62).contains(&(end - start).num_days()) {
        return Err("Invalid usage date range".into());
    }
    let store = STORE
        .get()
        .ok_or_else(|| "Model usage storage is unavailable".to_string())?;
    let conn = store.conn.lock().unwrap_or_else(|error| error.into_inner());
    let mut statement = conn
        .prepare(
            "SELECT day, service, SUM(requests), SUM(input_tokens), SUM(output_tokens),
                SUM(audio_ms), SUM(cost_nanos), SUM(unpriced)
         FROM model_usage WHERE day BETWEEN ?1 AND ?2 GROUP BY day, service ORDER BY day, service",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map(params![start.to_string(), end.to_string()], |row| {
            Ok(UsageDay {
                day: row.get(0)?,
                service: row.get(1)?,
                requests: row.get(2)?,
                input_tokens: row.get(3)?,
                output_tokens: row.get(4)?,
                audio_ms: row.get(5)?,
                cost_nanos: row.get(6)?,
                unpriced: row.get(7)?,
            })
        })
        .map_err(|error| error.to_string())?;
    rows.collect::<rusqlite::Result<_>>()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_cached_tokens_separately_and_leaves_unknown_gateways_unpriced() {
        let mut tokens = Tokens::default();
        tokens.accumulate(&serde_json::json!({
            "prompt_tokens": 1000,
            "completion_tokens": 120,
            "prompt_tokens_details": { "cached_tokens": 250 }
        }));
        assert_eq!(
            estimate_llm(
                "qwen",
                "qwen3.8-flash",
                "https://dashscope.aliyuncs.com/v1",
                &tokens
            ),
            Some(949_000)
        );
        assert_eq!(
            estimate_llm(
                "qwen",
                "qwen3.8-flash",
                "https://gateway.example/v1",
                &tokens
            ),
            None
        );
    }
}
