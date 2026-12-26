use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ashley_calc::ExchangeRates;
use serde::Deserialize;

const APP_DISPLAY_NAME: &str = "Ashley";
const APP_UNIX_NAME: &str = "ashley";
const EXCHANGE_RATES_FILE_NAME: &str = "exchange_rates.json";

/// Keyless Frankfurter v2 endpoint shared with the Ashley desktop shells.
pub(crate) const FRANKFURTER_V2_RATES_URL: &str = "https://api.frankfurter.dev/v2/rates?base=USD";

const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Deserialize)]
struct FrankfurterV2Row {
	base: String,
	quote: String,
	rate: f64,
}

/// Returns the current Unix timestamp in seconds.
pub(crate) fn now_unix_secs() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or(0, |d| d.as_secs())
}

/// Returns the shared `exchange_rates.json` path used by both Ashley desktop and CLI.
pub(crate) fn default_cache_path() -> Option<PathBuf> {
	ashley_store::app_data_dir(APP_DISPLAY_NAME, APP_UNIX_NAME)
		.ok()
		.map(|dir| dir.join(EXCHANGE_RATES_FILE_NAME))
}

/// Loads cached exchange rates from `path`, returning `None` when absent or unreadable.
pub(crate) fn load_cached(path: &Path) -> Option<ExchangeRates> {
	ashley_store::read_json::<ExchangeRates>(path)
		.ok()
		.flatten()
}

/// Atomically writes `rates` to `path` without replacing a newer snapshot.
pub(crate) fn save_cached(path: &Path, rates: &ExchangeRates) -> Result<(), String> {
	if let Ok(Some(existing)) = ashley_store::read_json::<ExchangeRates>(path)
		&& existing.updated_at_secs > rates.updated_at_secs
	{
		return Ok(());
	}
	ashley_store::write_json(path, rates).map_err(|err| err.to_string())
}

/// Fetches latest exchange rates from Frankfurter v2 using `ureq` with OS root certs.
pub(crate) fn fetch_latest(now_secs: u64) -> Result<ExchangeRates, String> {
	// Keep `ring` (`Apache-2.0 AND ISC`) instead of `aws-lc-rs`: `aws-lc-sys` carries
	// OpenSSL-licensed components (GPL-3.0 compatibility risk) and heavier CMake/NASM
	// build requirements on Windows.
	#[allow(deprecated)]
	let crypto_provider = Arc::new(rustls::crypto::ring::default_provider());

	let agent = ureq::Agent::config_builder()
		.timeout_global(Some(FETCH_TIMEOUT))
		.tls_config(
			ureq::tls::TlsConfig::builder()
				.provider(ureq::tls::TlsProvider::Rustls)
				.root_certs(ureq::tls::RootCerts::PlatformVerifier)
				.unversioned_rustls_crypto_provider(crypto_provider)
				.build(),
		)
		.build()
		.new_agent();

	let body = agent
		.get(FRANKFURTER_V2_RATES_URL)
		.call()
		.map_err(|err| format!("failed to fetch exchange rates: {err}"))?
		.into_body()
		.read_to_string()
		.map_err(|err| format!("failed to read exchange-rate response: {err}"))?;

	parse_frankfurter_v2_rates(&body, now_secs)
}

/// Parses a Frankfurter `/v2/rates` JSON array into an [`ExchangeRates`] snapshot.
pub(crate) fn parse_frankfurter_v2_rates(
	json: &str,
	fetched_at_secs: u64,
) -> Result<ExchangeRates, String> {
	let rows: Vec<FrankfurterV2Row> =
		serde_json::from_str(json).map_err(|err| format!("invalid exchange-rate JSON: {err}"))?;

	let mut base: Option<String> = None;
	let mut pairs = Vec::with_capacity(rows.len());

	for row in rows {
		if !row.rate.is_finite() || row.rate <= 0.0 || row.quote.trim().is_empty() {
			continue;
		}
		if base.is_none() && !row.base.trim().is_empty() {
			base = Some(row.base.trim().to_ascii_uppercase());
		}
		pairs.push((row.quote.trim().to_ascii_uppercase(), row.rate));
	}

	if pairs.is_empty() {
		return Err("exchange-rate response contained no valid rates".to_owned());
	}

	let base_code = base.unwrap_or_else(|| "USD".into());
	Ok(ExchangeRates::new(base_code, pairs, fetched_at_secs))
}

#[cfg(test)]
mod tests {
	use std::fs;
	use std::sync::atomic::{AtomicU64, Ordering};

	use super::*;

	static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

	fn unique_temp_path(name: &str) -> PathBuf {
		let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
		let dir = std::env::temp_dir().join(format!(
			"ashley-cli-rates-{name}-{}-{seq}",
			std::process::id()
		));
		fs::create_dir_all(&dir).unwrap();
		dir.join(EXCHANGE_RATES_FILE_NAME)
	}

	#[test]
	fn parses_frankfurter_v2_rates_and_skips_invalid_rows() {
		let sample = r#"[
			{"date":"2026-12-24","base":"USD","quote":"CNY","rate":6.7001},
			{"date":"2026-12-24","base":"USD","quote":"EUR","rate":0.93538},
			{"date":"2026-12-24","base":"USD","quote":"BAD","rate":-1.0}
		]"#;

		let rates = parse_frankfurter_v2_rates(sample, 1_700_000_000).unwrap();
		assert_eq!(rates.base, "USD");
		assert_eq!(rates.rates.get("USD"), Some(&1.0));
		assert_eq!(rates.rates.get("CNY"), Some(&6.7001));
		assert_eq!(rates.rates.get("EUR"), Some(&0.93538));
		assert!(!rates.rates.contains_key("BAD"));
	}

	#[test]
	fn save_cached_does_not_overwrite_newer_snapshot() {
		let path = unique_temp_path("monotonic");
		let newer = ExchangeRates::new("USD", [("CNY".to_owned(), 6.71)], 2_000);
		let older = ExchangeRates::new("USD", [("CNY".to_owned(), 7.20)], 1_000);

		save_cached(&path, &newer).unwrap();
		save_cached(&path, &older).unwrap();

		let loaded = load_cached(&path).unwrap();
		assert_eq!(loaded.updated_at_secs, 2_000);
		assert_eq!(loaded.rates.get("CNY"), Some(&6.71));

		let _ = fs::remove_dir_all(path.parent().unwrap());
	}
}
