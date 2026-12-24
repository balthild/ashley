//! Evaluation context and external-data snapshots for pure synchronous evaluation.
//!
//! Instead of embedding an async runtime or I/O inside `ashley-calc`, callers
//! supply an immutable [`EvalContext`] holding cached external data (such as
//! [`ExchangeRates`]). When an expression touches missing or stale external
//! data, evaluation surfaces an [`ExternalDataKind`] signal so `ashley-core`
//! can schedule a refresh through its existing `Effect` loop.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Default time-to-live for cached exchange-rate snapshots (6 hours).
pub const DEFAULT_EXCHANGE_RATE_TTL_SECS: u64 = 6 * 3600;

/// Default angle interpretation for dimensionless trigonometric arguments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AngleUnit {
	/// Interpret dimensionless trig arguments as radians.
	#[default]
	Radians,
	/// Interpret dimensionless trig arguments as degrees.
	Degrees,
}

/// Kind of external data required to evaluate or refresh an expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternalDataKind {
	/// Fiat currency exchange-rate table.
	ExchangeRates,
}

/// Cached currency exchange-rate snapshot normalized to one base currency.
///
/// Each entry `rates[code]` gives how many units of `code` equal `1.0` unit of
/// `base` (the standard convention used by ECB / Frankfurter / Open Exchange
/// APIs; for example, `base = "USD"`, `rates["CNY"] = 6.71`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExchangeRates {
	/// Canonical uppercase ISO-4217 base currency code (for example, `"USD"`).
	pub base: String,
	/// Conversion rates expressed as `units of key per 1 unit of base`.
	pub rates: BTreeMap<String, f64>,
	/// Unix timestamp in seconds when this snapshot was fetched.
	pub updated_at_secs: u64,
	/// Maximum age in seconds before callers should refresh in the background.
	#[serde(default = "default_ttl_secs")]
	pub ttl_secs: u64,
}

const fn default_ttl_secs() -> u64 {
	DEFAULT_EXCHANGE_RATE_TTL_SECS
}

impl ExchangeRates {
	/// Creates a new exchange-rate snapshot with [`DEFAULT_EXCHANGE_RATE_TTL_SECS`].
	pub fn new(
		base: impl Into<String>,
		rates: impl IntoIterator<Item = (String, f64)>,
		updated_at_secs: u64,
	) -> Self {
		let base = base.into().to_ascii_uppercase();
		let mut map = BTreeMap::new();
		for (code, rate) in rates {
			if rate.is_finite() && rate > 0.0 {
				map.insert(code.to_ascii_uppercase(), rate);
			}
		}
		map.insert(base.clone(), 1.0);
		Self {
			base,
			rates: map,
			updated_at_secs,
			ttl_secs: DEFAULT_EXCHANGE_RATE_TTL_SECS,
		}
	}

	/// Returns how many units of `self.base` equal `1.0` unit of `code`.
	///
	/// For example, if `base = "USD"` and `rates["CNY"] = 6.71`, then
	/// `to_base("CNY")` returns `1.0 / 6.71` and `to_base("USD")` returns `1.0`.
	pub fn to_base(&self, code: &str) -> Option<f64> {
		let upper = code.to_ascii_uppercase();
		if upper == self.base {
			return Some(1.0);
		}
		let per_base = *self.rates.get(&upper)?;
		if per_base.is_finite() && per_base > 0.0 {
			Some(1.0 / per_base)
		} else {
			None
		}
	}

	/// Returns `true` when this snapshot is older than `ttl_secs` at `now_secs`.
	pub fn is_stale(&self, now_secs: u64) -> bool {
		now_secs.saturating_sub(self.updated_at_secs) >= self.ttl_secs
	}
}

/// Immutable runtime context passed to [`crate::Engine::eval_with_context`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EvalContext {
	/// Default unit for dimensionless trig arguments (default: radians).
	pub angle_unit: AngleUnit,
	/// Optional cached exchange-rate snapshot for currency arithmetic.
	pub exchange_rates: Option<ExchangeRates>,
	/// Current Unix timestamp in seconds for staleness checks (`0` disables staleness checks).
	pub now_secs: u64,
}
