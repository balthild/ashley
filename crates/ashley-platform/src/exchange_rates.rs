//! Frankfurter v2 exchange-rate response parser.
//!
//! Keeps API endpoint configuration and JSON deserialization in Rust while
//! allowing native platform shells to execute the actual HTTPS GET through
//! their system network stack (`URLSession` on macOS, `HttpClient` on Windows),
//! preserving OS proxy settings and avoiding a duplicate Rust TLS dependency.

use std::fmt;

use ashley_core::calc::ExchangeRates;
use serde::Deserialize;

/// Keyless Frankfurter v2 endpoint returning latest rates quoted against `USD`.
pub const FRANKFURTER_V2_RATES_URL: &str = "https://api.frankfurter.dev/v2/rates?base=USD";

/// Errors raised while parsing a Frankfurter exchange-rate payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExchangeRateError {
	/// JSON failed to deserialize into the expected schema.
	InvalidJson(String),
	/// Payload contained no valid positive exchange rates.
	EmptyPayload,
}

impl fmt::Display for ExchangeRateError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::InvalidJson(msg) => write!(f, "invalid exchange-rate JSON: {msg}"),
			Self::EmptyPayload => f.write_str("exchange-rate response contained no valid rates"),
		}
	}
}

impl std::error::Error for ExchangeRateError {}

#[derive(Debug, Deserialize)]
struct FrankfurterV2Row {
	base: String,
	quote: String,
	rate: f64,
}

/// Parses a Frankfurter `/v2/rates` JSON array into an [`ExchangeRates`] snapshot.
///
/// Expected shape: `[{"date":"2026-12-24","base":"USD","quote":"CNY","rate":6.7001}, ...]`.
pub fn parse_frankfurter_v2_rates(
	json: &str,
	fetched_at_secs: u64,
) -> Result<ExchangeRates, ExchangeRateError> {
	let rows: Vec<FrankfurterV2Row> =
		serde_json::from_str(json).map_err(|e| ExchangeRateError::InvalidJson(e.to_string()))?;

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
		return Err(ExchangeRateError::EmptyPayload);
	}

	let base_code = base.unwrap_or_else(|| "USD".into());
	Ok(ExchangeRates::new(base_code, pairs, fetched_at_secs))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_frankfurter_v2_array_and_skips_invalid_rows() {
		let sample = r#"[
			{"date":"2026-12-24","base":"USD","quote":"CNY","rate":6.7001},
			{"date":"2026-12-24","base":"USD","quote":"EUR","rate":0.93538},
			{"date":"2026-12-23","base":"USD","quote":"BTC","rate":0.000021812},
			{"date":"2026-12-24","base":"USD","quote":"BAD","rate":-1.0}
		]"#;

		let rates = parse_frankfurter_v2_rates(sample, 1_700_000_000).unwrap();
		assert_eq!(rates.base, "USD");
		assert_eq!(rates.updated_at_secs, 1_700_000_000);
		assert_eq!(rates.rates.get("USD"), Some(&1.0));
		assert_eq!(rates.rates.get("CNY"), Some(&6.7001));
		assert_eq!(rates.rates.get("EUR"), Some(&0.93538));
		assert_eq!(rates.rates.get("BTC"), Some(&0.000021812));
		assert!(!rates.rates.contains_key("BAD"));
	}

	#[test]
	fn rejects_empty_or_malformed_payloads() {
		assert_eq!(
			parse_frankfurter_v2_rates("[]", 100),
			Err(ExchangeRateError::EmptyPayload)
		);
		assert!(matches!(
			parse_frankfurter_v2_rates("{not json", 100),
			Err(ExchangeRateError::InvalidJson(_))
		));
	}
}
