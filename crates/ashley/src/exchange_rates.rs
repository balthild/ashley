use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ashley_calc::ExchangeRates;
use ashley_platform::exchange_rates::{FRANKFURTER_V2_RATES_URL, parse_frankfurter_v2_rates};
use ashley_platform::storage;

use crate::config;

const EXCHANGE_RATES_FILE_NAME: &str = "exchange_rates.json";
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Returns the current Unix timestamp in seconds.
pub(crate) fn now_unix_secs() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or(0, |d| d.as_secs())
}

/// Returns the shared `exchange_rates.json` path used by both Ashley desktop and CLI.
pub(crate) fn default_cache_path() -> Option<PathBuf> {
	config::default_data_dir().map(|dir| dir.join(EXCHANGE_RATES_FILE_NAME))
}

/// Loads cached exchange rates from `path`, returning `None` when absent or unreadable.
pub(crate) fn load_cached(path: &Path) -> Option<ExchangeRates> {
	storage::load_exchange_rates_from(path).ok().flatten()
}

/// Atomically writes `rates` to `path` without replacing a newer snapshot.
pub(crate) fn save_cached(path: &Path, rates: &ExchangeRates) -> Result<(), String> {
	storage::save_exchange_rates_to(path, rates).map_err(|err| err.to_string())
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

	parse_frankfurter_v2_rates(&body, now_secs).map_err(|err| err.to_string())
}
