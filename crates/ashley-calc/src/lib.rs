//! Whitespace-sensitive mathematical expression evaluator and dimensional engine.
//!
//! Pure, zero-I/O leaf crate designed for real-time launcher evaluation:
//!
//! - Standard arithmetic (`+`, `-`, `*`, `/`, `^`, `**`, parentheses) and Unicode operators.
//! - Postfix factorial (`!`) with highest operator precedence (`2^3! = 2^(3!)`, `-3! = -(3!)`).
//! - Mathematical constants (`pi`, `π`, `tau`, `τ`, `e`).
//! - Common functions (`sin`, `cos`, `tan`, `ln`, `log`, `exp`, `sqrt`, ...) callable both with
//!   parentheses and as prefix operators, with whitespace-sensitive binding precedence
//!   (`sin 2 pi == sin(2) * pi` vs `sin 2pi == sin(2 * pi)`).
//! - Dimensional arithmetic with SI decimal prefixes, IEC binary prefixes, compound units,
//!   and explicit conversions (`5000 MiB / 50 Mbps == 838.8608 s`, `100 km/h in m/s`).
//! - Currency dimension and pure [`EvalContext`] / [`ExternalDataKind`] dependency contract so
//!   callers can feed cached exchange rates and trigger background refreshes without embedding
//!   async I/O inside the calculator.

#![forbid(unsafe_code)]

pub mod context;
pub mod dimension;
pub mod eval;
pub mod format;
pub mod lexer;
pub mod parser;
pub mod units;

use std::fmt;

pub use context::{
	AngleUnit, DEFAULT_EXCHANGE_RATE_TTL_SECS, EvalContext, ExchangeRates, ExternalDataKind,
};
pub use dimension::Dimension;
pub use eval::{DisplayUnit, Quantity};
pub use parser::InputTriviality;
pub use units::{ResolvedUnit, UnitDef, UnitRegistry};

/// Structured evaluation error returned by [`Engine::eval`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalcError {
	/// Input contained only whitespace.
	EmptyInput,
	/// Input contained an unrecognized character.
	UnexpectedChar {
		/// Offending character.
		ch: char,
		/// UTF-8 byte offset in the source string.
		offset: usize,
	},
	/// Numeric literal could not be parsed.
	InvalidNumber {
		/// UTF-8 byte offset in the source string.
		offset: usize,
	},
	/// Unexpected token at `offset`.
	UnexpectedToken {
		/// UTF-8 byte offset in the source string.
		offset: usize,
	},
	/// Reached end of input while expecting an operand.
	UnexpectedEndOfInput,
	/// Opening `(` was not closed by `)`.
	UnclosedParen,
	/// Identifier did not match any known function, constant, or unit.
	UnknownIdentifier(String),
	/// Function called with an invalid number of arguments.
	WrongArity {
		/// Function name.
		name: String,
		/// Human-readable expected arity description.
		expected: &'static str,
		/// Actual argument count supplied.
		got: usize,
	},
	/// Division or modulo by zero.
	DivisionByZero,
	/// Numerical overflow or non-finite intermediate value.
	Overflow,
	/// Argument outside a function's mathematical domain (for example, `ln(-1)`).
	DomainError(String),
	/// Operation combined or converted incompatible physical dimensions.
	IncompatibleDimension {
		/// Human-readable explanation.
		detail: String,
	},
	/// Expression requires external data (such as currency exchange rates) absent from [`EvalContext`].
	MissingExternalData(ExternalDataKind),
}

impl fmt::Display for CalcError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::EmptyInput => write!(f, "empty expression"),
			Self::UnexpectedChar { ch, offset } => {
				write!(f, "unexpected character '{ch}' at byte {offset}")
			}
			Self::InvalidNumber { offset } => write!(f, "invalid number at byte {offset}"),
			Self::UnexpectedToken { offset } => write!(f, "unexpected token at byte {offset}"),
			Self::UnexpectedEndOfInput => write!(f, "unexpected end of expression"),
			Self::UnclosedParen => write!(f, "unclosed parenthesis"),
			Self::UnknownIdentifier(name) => write!(f, "unknown identifier '{name}'"),
			Self::WrongArity {
				name,
				expected,
				got,
			} => write!(f, "{name} expects {expected} argument(s), got {got}"),
			Self::DivisionByZero => write!(f, "division by zero"),
			Self::Overflow => write!(f, "numeric overflow"),
			Self::DomainError(msg) => write!(f, "{msg}"),
			Self::IncompatibleDimension { detail } => write!(f, "{detail}"),
			Self::MissingExternalData(ExternalDataKind::ExchangeRates) => {
				write!(f, "exchange rates are not loaded")
			}
		}
	}
}

impl std::error::Error for CalcError {}

/// Structured output returned by [`Engine::eval`] for UI presentation and clipboard actions.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalResult {
	/// Trimmed source expression.
	pub expression: String,
	/// Human-readable formatted result including any unit (for example, `"838.8608 s"`, `"6.71 CNY"`).
	pub formatted: String,
	/// Numeric portion without trailing unit (for example, `"838.8608"`).
	pub numeric_text: String,
	/// Optional displayed unit symbol (for example, `Some("s")`, `Some("CNY")`).
	pub unit_symbol: Option<String>,
	/// Evaluated quantity in canonical units.
	pub quantity: Quantity,
	/// Short category label suitable for UI badges (for example, `"Calculator"`, `"Time"`, `"Currency"`).
	pub category: &'static str,
	/// Triviality classification so callers can suppress bare numbers/letters in launcher search.
	pub triviality: InputTriviality,
	/// External data dependencies that were usable from cache but stale (callers should refresh).
	pub needs_refresh: Vec<ExternalDataKind>,
}

/// Configurable, pure synchronous calculator engine.
#[derive(Debug, Clone)]
pub struct Engine {
	units: UnitRegistry,
}

impl Default for Engine {
	fn default() -> Self {
		Self::new()
	}
}

impl Engine {
	/// Creates an engine loaded with built-in physical units, prefixes, and currency aliases.
	pub fn new() -> Self {
		Self {
			units: UnitRegistry::builtin(),
		}
	}

	/// Returns a mutable reference to the unit registry for registering custom units.
	pub fn units_mut(&mut self) -> &mut UnitRegistry {
		&mut self.units
	}

	/// Evaluates `input` using default options (radians, no external exchange rates).
	pub fn eval(&self, input: &str) -> Result<EvalResult, CalcError> {
		self.eval_with_context(input, &EvalContext::default())
	}

	/// Evaluates `input` against an explicit [`EvalContext`].
	pub fn eval_with_context(&self, input: &str, ctx: &EvalContext) -> Result<EvalResult, CalcError> {
		let trimmed = input.trim();
		if trimmed.is_empty() {
			return Err(CalcError::EmptyInput);
		}
		let tokens = lexer::tokenize(trimmed)?;
		let parsed = parser::parse(&tokens, &self.units, ctx.exchange_rates.as_ref())?;
		self.finish_eval(trimmed, parsed, ctx)
	}

	/// Evaluates `input` for inline launcher search, returning `None` before
	/// evaluation when the parsed input is trivial (bare number, bare single-letter
	/// constant, or bare unit) so queries like `"usd"` or `"2025"` never trigger
	/// external data fetches or hijack app search.
	pub fn eval_inline(
		&self,
		input: &str,
		ctx: &EvalContext,
	) -> Option<Result<EvalResult, CalcError>> {
		let trimmed = input.trim();
		if trimmed.is_empty() {
			return None;
		}
		let tokens = lexer::tokenize(trimmed).ok()?;
		let parsed = parser::parse(&tokens, &self.units, ctx.exchange_rates.as_ref()).ok()?;
		match parsed.triviality {
			InputTriviality::BareNumber
			| InputTriviality::BareSingleLetterConstant
			| InputTriviality::BareUnit => return None,
			InputTriviality::NonTrivial | InputTriviality::BareWordConstant => {}
		}
		Some(self.finish_eval(trimmed, parsed, ctx))
	}

	fn finish_eval(
		&self,
		trimmed: &str,
		parsed: parser::ParsedExpr,
		ctx: &EvalContext,
	) -> Result<EvalResult, CalcError> {
		let evaluated = eval::eval_expr(&parsed.expr, &self.units, ctx)?;

		let currency_base = ctx
			.exchange_rates
			.as_ref()
			.map_or("USD", |r| r.base.as_str());
		let (formatted, numeric_text, unit_symbol) = evaluated.quantity.format(currency_base);

		Ok(EvalResult {
			expression: trimmed.to_owned(),
			formatted,
			numeric_text,
			unit_symbol,
			category: evaluated.quantity.dim.category_label(),
			quantity: evaluated.quantity,
			triviality: parsed.triviality,
			needs_refresh: evaluated.stale_data,
		})
	}
}

/// Convenience helper evaluating `input` with a default [`Engine`] and [`EvalContext`].
pub fn evaluate(input: &str) -> Result<EvalResult, CalcError> {
	Engine::new().eval(input)
}

#[cfg(test)]
mod tests {
	use std::f64::consts::{E, PI};

	use super::*;

	fn approx_eq(actual: f64, expected: f64, eps: f64) {
		assert!(
			(actual - expected).abs() <= eps,
			"expected {expected} (±{eps}), got {actual}"
		);
	}

	#[test]
	fn evaluates_basic_arithmetic_and_precedence() {
		let engine = Engine::new();
		assert_eq!(engine.eval("1 + 2 * 3").unwrap().formatted, "7");
		assert_eq!(engine.eval("(1 + 2) * 3").unwrap().formatted, "9");
		assert_eq!(engine.eval("2^3^2").unwrap().formatted, "512");
		assert_eq!(engine.eval("-2^2").unwrap().formatted, "-4");
		assert_eq!(engine.eval("(-2)^2").unwrap().formatted, "4");
		assert_eq!(engine.eval("0.1 + 0.2").unwrap().formatted, "0.3");
		assert_eq!(engine.eval("2 × 3 ÷ 2 − 1").unwrap().formatted, "2");
	}

	#[test]
	fn evaluates_factorial_with_highest_precedence() {
		let engine = Engine::new();
		assert_eq!(engine.eval("0!").unwrap().formatted, "1");
		assert_eq!(engine.eval("5!").unwrap().formatted, "120");
		assert_eq!(engine.eval("2^3!").unwrap().formatted, "64");
		assert_eq!(engine.eval("-3!").unwrap().formatted, "-6");
		assert_eq!(engine.eval("(1 + 2)!").unwrap().formatted, "6");
		assert_eq!(engine.eval("2 * 3!").unwrap().formatted, "12");
		approx_eq(
			engine.eval("sin 3!").unwrap().quantity.base_value,
			6.0_f64.sin(),
			1e-12,
		);
		// Gamma extension: 0.5! = sqrt(pi) / 2.
		approx_eq(
			engine.eval("0.5!").unwrap().quantity.base_value,
			PI.sqrt() / 2.0,
			1e-10,
		);
		assert!(matches!(
			engine.eval("(-1)!"),
			Err(CalcError::DomainError(_))
		));
	}

	#[test]
	fn evaluates_constants_and_common_functions() {
		let engine = Engine::new();
		approx_eq(engine.eval("pi").unwrap().quantity.base_value, PI, 1e-12);
		approx_eq(engine.eval("π").unwrap().quantity.base_value, PI, 1e-12);
		approx_eq(engine.eval("e").unwrap().quantity.base_value, E, 1e-12);
		assert_eq!(engine.eval("ln e").unwrap().formatted, "1");
		assert_eq!(engine.eval("ln(e^3)").unwrap().formatted, "3");
		assert_eq!(engine.eval("log 100").unwrap().formatted, "2");
		assert_eq!(engine.eval("log(2, 8)").unwrap().formatted, "3");
		assert_eq!(engine.eval("log2 1024").unwrap().formatted, "10");
		approx_eq(engine.eval("exp 1").unwrap().quantity.base_value, E, 1e-12);
		assert_eq!(engine.eval("sqrt 144").unwrap().formatted, "12");
		assert_eq!(engine.eval("sin pi").unwrap().formatted, "0");
		assert_eq!(engine.eval("cos pi").unwrap().formatted, "-1");
		assert_eq!(engine.eval("sin(pi / 2)").unwrap().formatted, "1");
		assert_eq!(engine.eval("min(3, 5, 1)").unwrap().formatted, "1");
		assert_eq!(engine.eval("sec(0)").unwrap().formatted, "1");
		assert_eq!(engine.eval("sec 0").unwrap().formatted, "1");
	}

	#[test]
	fn respects_whitespace_sensitive_binding_precedence() {
		let engine = Engine::new();

		// Core distinction: `sin 2 pi` = sin(2) * pi, whereas `sin 2pi` = sin(2 * pi) = 0.
		let spaced = engine.eval("sin 2 pi").unwrap();
		approx_eq(spaced.quantity.base_value, 2.0_f64.sin() * PI, 1e-12);

		let tight = engine.eval("sin 2pi").unwrap();
		assert_eq!(tight.formatted, "0");

		// Tight vs spaced slash.
		assert_eq!(engine.eval("sin pi/2").unwrap().formatted, "1");
		assert_eq!(engine.eval("sin pi / 2").unwrap().formatted, "0");
		approx_eq(
			engine.eval("sin 2pi/3").unwrap().quantity.base_value,
			(2.0 * PI / 3.0).sin(),
			1e-12,
		);
		approx_eq(
			engine.eval("sin 2 pi/3").unwrap().quantity.base_value,
			2.0_f64.sin() * (PI / 3.0),
			1e-12,
		);

		// Tight vs spaced with unary minus and implicit multiplication.
		assert_eq!(engine.eval("sin -2pi").unwrap().formatted, "0");
		approx_eq(
			engine.eval("sin -2 pi").unwrap().quantity.base_value,
			(-2.0_f64).sin() * PI,
			1e-12,
		);
		assert_eq!(engine.eval("sin -pi/2").unwrap().formatted, "-1");
		assert_eq!(engine.eval("sin -pi / 2").unwrap().formatted, "0");

		// Tight implicit multiplication binds tighter than tight division.
		approx_eq(
			engine.eval("1/2pi").unwrap().quantity.base_value,
			1.0 / (2.0 * PI),
			1e-12,
		);
		approx_eq(
			engine.eval("1 / 2 pi").unwrap().quantity.base_value,
			0.5 * PI,
			1e-12,
		);

		// Parenthesized function call completes before trailing juxtaposition.
		approx_eq(
			engine.eval("sin(2)pi").unwrap().quantity.base_value,
			2.0_f64.sin() * PI,
			1e-12,
		);
		approx_eq(
			engine.eval("2sin 2pi").unwrap().quantity.base_value,
			0.0,
			1e-12,
		);
		approx_eq(
			engine.eval("2sin 2 pi").unwrap().quantity.base_value,
			2.0 * 2.0_f64.sin() * PI,
			1e-12,
		);
	}

	#[test]
	fn evaluates_dimensional_arithmetic_and_conversions() {
		let engine = Engine::new();

		let transfer = engine.eval("5000 MiB / 50 Mbps").unwrap();
		assert_eq!(transfer.formatted, "838.8608 s");
		assert_eq!(transfer.category, "Time");

		let tight_rate = engine.eval("5000 MiB / 50 MiB/s").unwrap();
		assert_eq!(tight_rate.formatted, "100 s");

		let in_min = engine.eval("5000 MiB / 50 Mbps in min").unwrap();
		approx_eq(in_min.quantity.base_value, 838.8608, 1e-9);
		assert_eq!(in_min.unit_symbol.as_deref(), Some("min"));

		assert_eq!(engine.eval("1 GiB in MiB").unwrap().formatted, "1024 MiB");
		assert_eq!(engine.eval("1 GiB / 1 MiB").unwrap().formatted, "1024");
		assert_eq!(engine.eval("1 km + 500 m").unwrap().formatted, "1.5 km");
		assert_eq!(engine.eval("500 m + 1 km").unwrap().formatted, "1500 m");
		assert_eq!(engine.eval("1 h + 30 min").unwrap().formatted, "1.5 h");
		assert_eq!(engine.eval("sin 90 deg").unwrap().formatted, "1");
		assert_eq!(engine.eval("sin 90°").unwrap().formatted, "1");
		assert_eq!(engine.eval("pi in deg").unwrap().formatted, "180 deg");
		assert_eq!(engine.eval("asin(1) in deg").unwrap().formatted, "90 deg");
		assert_eq!(engine.eval("10 in to cm").unwrap().formatted, "25.4 cm");
		assert_eq!(engine.eval("100 m / 10 s^2").unwrap().formatted, "10 m/s^2");
		assert_eq!(engine.eval("sqrt(9 m^2)").unwrap().formatted, "3 m");
		assert_eq!(engine.eval("100 ms in sec").unwrap().formatted, "0.1 s");

		// Incompatible dimensions fail cleanly.
		assert!(matches!(
			engine.eval("1 m + 2 s"),
			Err(CalcError::IncompatibleDimension { .. })
		));
		assert!(matches!(
			engine.eval("sin 5 m"),
			Err(CalcError::IncompatibleDimension { .. })
		));
	}

	#[test]
	fn evaluates_currency_conversions_and_reports_external_data_state() {
		let engine = Engine::new();

		// Without rates, currency queries surface MissingExternalData cleanly.
		assert_eq!(
			engine.eval("1 usd in rmb"),
			Err(CalcError::MissingExternalData(
				ExternalDataKind::ExchangeRates
			))
		);

		let rates = ExchangeRates::new(
			"USD",
			[("CNY".into(), 6.71), ("EUR".into(), 0.92)],
			1_000_000,
		);
		let fresh_ctx = EvalContext {
			angle_unit: AngleUnit::Radians,
			exchange_rates: Some(rates.clone()),
			now_secs: 1_000_100,
		};

		let usd_to_rmb = engine
			.eval_with_context("1 usd in rmb", &fresh_ctx)
			.unwrap();
		assert_eq!(usd_to_rmb.formatted, "6.71 CNY");
		assert_eq!(usd_to_rmb.category, "Currency");
		assert!(usd_to_rmb.needs_refresh.is_empty());

		let usd_to_rmb_to = engine
			.eval_with_context("1 usd to rmb", &fresh_ctx)
			.unwrap();
		assert_eq!(usd_to_rmb_to.formatted, "6.71 CNY");

		let prefix_dollar = engine.eval_with_context("$100 in rmb", &fresh_ctx).unwrap();
		assert_eq!(prefix_dollar.formatted, "671 CNY");

		// Compound currency + time arithmetic works via standard dimensional algebra.
		let wage = engine
			.eval_with_context("25 usd/h * 8 h in rmb", &fresh_ctx)
			.unwrap();
		assert_eq!(wage.formatted, "1342 CNY");

		// Stale rates still evaluate immediately while flagging background refresh.
		let stale_ctx = EvalContext {
			angle_unit: AngleUnit::Radians,
			exchange_rates: Some(rates),
			now_secs: 1_000_000 + DEFAULT_EXCHANGE_RATE_TTL_SECS + 1,
		};
		let stale_res = engine
			.eval_with_context("1 usd in rmb", &stale_ctx)
			.unwrap();
		assert_eq!(stale_res.formatted, "6.71 CNY");
		assert_eq!(
			stale_res.needs_refresh,
			vec![ExternalDataKind::ExchangeRates]
		);
	}

	#[test]
	fn classifies_trivial_inputs_for_launcher_guardrails() {
		let engine = Engine::new();
		assert_eq!(
			engine.eval("2025").unwrap().triviality,
			InputTriviality::BareNumber
		);
		assert_eq!(
			engine.eval("-42").unwrap().triviality,
			InputTriviality::BareNumber
		);
		assert_eq!(
			engine.eval("e").unwrap().triviality,
			InputTriviality::BareSingleLetterConstant
		);
		assert_eq!(
			engine.eval("pi").unwrap().triviality,
			InputTriviality::BareWordConstant
		);
		assert_eq!(
			engine.eval("π").unwrap().triviality,
			InputTriviality::NonTrivial
		);
		assert_eq!(
			engine.eval("min").unwrap().triviality,
			InputTriviality::BareUnit
		);
		assert_eq!(
			engine.eval("2e").unwrap().triviality,
			InputTriviality::NonTrivial
		);
		assert_eq!(
			engine.eval("1 + 1").unwrap().triviality,
			InputTriviality::NonTrivial
		);
	}
}
