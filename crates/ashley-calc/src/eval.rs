//! Dimensional quantity evaluator, math function library, and gamma factorial.
//!
//! Evaluates parsed [`Expr`] trees against an immutable [`EvalContext`] and
//! [`UnitRegistry`], propagating physical/monetary [`Dimension`]s, tracking
//! display units, and reporting missing or stale external data without
//! performing any I/O.

use std::f64::consts::{E, PI, TAU};

use crate::CalcError;
use crate::context::{AngleUnit, EvalContext, ExternalDataKind};
use crate::dimension::Dimension;
use crate::format::format_scalar;
use crate::parser::{BinaryOp, ConstantKind, Expr, PostfixOp, UnaryOp};
use crate::units::{ResolvedUnit, UnitRegistry};

/// Threshold below which trigonometric values near zero (like `sin(pi)`) snap to `0.0`.
const TRIG_ZERO_EPS: f64 = 1e-12;

/// Display unit attached to a [`Quantity`] so formatting preserves user units.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayUnit {
	/// Formatted symbol (for example, `"MiB"`, `"km"`, `"CNY"`, `"m/s"`).
	pub symbol: String,
	/// Multiplier converting one displayed unit into canonical base units.
	pub to_base: f64,
}

/// Runtime value combining a canonical-unit scalar, dimension, and display hint.
#[derive(Debug, Clone, PartialEq)]
pub struct Quantity {
	/// Numeric magnitude in canonical base units (`s`, `m`, `kg`, `bit`, `A`, `rad`, base currency).
	pub base_value: f64,
	/// Physical or monetary dimension exponent vector.
	pub dim: Dimension,
	/// Optional display unit preserved across additions, scalar scaling, and conversions.
	pub display_unit: Option<DisplayUnit>,
}

impl Quantity {
	/// Constructs a dimensionless scalar quantity.
	pub const fn scalar(value: f64) -> Self {
		Self {
			base_value: value,
			dim: Dimension::DIMENSIONLESS,
			display_unit: None,
		}
	}

	/// Resolves the numeric value and optional unit label for human display.
	pub fn display_parts(&self, currency_base: &str) -> (f64, Option<String>) {
		if self.dim.is_dimensionless() {
			return (self.base_value, None);
		}
		if let Some(unit) = &self.display_unit {
			return (self.base_value / unit.to_base, Some(unit.symbol.clone()));
		}
		if let Some((sym, scale)) = self.dim.canonical_unit(currency_base) {
			return (self.base_value / scale, Some(sym));
		}
		(self.base_value, None)
	}

	/// Formats this quantity as `(display_text, numeric_only_text, unit_symbol)`.
	pub fn format(&self, currency_base: &str) -> (String, String, Option<String>) {
		let (val, unit) = self.display_parts(currency_base);
		let numeric = format_scalar(val);
		match unit {
			Some(sym) => (format!("{numeric} {sym}"), numeric, Some(sym)),
			None => (numeric.clone(), numeric, None),
		}
	}
}

/// Internal evaluation output carrying both the computed quantity and any stale
/// external data dependencies touched along the way.
#[derive(Debug, Clone, PartialEq)]
pub struct Evaluated {
	/// Evaluated quantity.
	pub quantity: Quantity,
	/// External data kinds whose cached snapshots were stale during evaluation.
	pub stale_data: Vec<ExternalDataKind>,
}

/// Evaluates `expr` purely against `units` and `ctx`.
pub fn eval_expr(
	expr: &Expr,
	units: &UnitRegistry,
	ctx: &EvalContext,
) -> Result<Evaluated, CalcError> {
	let mut state = EvalState {
		units,
		ctx,
		stale_data: Vec::new(),
	};
	let quantity = state.eval(expr)?;
	Ok(Evaluated {
		quantity,
		stale_data: state.stale_data,
	})
}

struct EvalState<'a> {
	units: &'a UnitRegistry,
	ctx: &'a EvalContext,
	stale_data: Vec<ExternalDataKind>,
}

impl EvalState<'_> {
	fn mark_stale(&mut self, kind: ExternalDataKind) {
		if !self.stale_data.contains(&kind) {
			self.stale_data.push(kind);
		}
	}

	fn eval(&mut self, expr: &Expr) -> Result<Quantity, CalcError> {
		match expr {
			Expr::Number(n) => Ok(Quantity::scalar(*n)),
			Expr::Constant { kind, .. } => {
				let val = match kind {
					ConstantKind::Pi => PI,
					ConstantKind::Tau => TAU,
					ConstantKind::E => E,
				};
				Ok(Quantity::scalar(val))
			}
			Expr::Unit(ident) => self.eval_unit(ident),
			Expr::Unary { op, expr } => {
				let mut q = self.eval(expr)?;
				if matches!(op, UnaryOp::Minus) {
					q.base_value = -q.base_value;
				}
				Ok(q)
			}
			Expr::Postfix {
				op: PostfixOp::Factorial,
				expr,
			} => {
				let q = self.eval(expr)?;
				require_dimensionless(&q, "factorial")?;
				let value = factorial(q.base_value)?;
				Ok(Quantity::scalar(value))
			}
			Expr::Binary { op, lhs, rhs } => {
				let l = self.eval(lhs)?;
				let r = self.eval(rhs)?;
				self.eval_binary(*op, l, r)
			}
			Expr::Call { name, args } => {
				let mut evaluated_args = Vec::with_capacity(args.len());
				for arg in args {
					evaluated_args.push(self.eval(arg)?);
				}
				self.eval_call(name, &evaluated_args)
			}
			Expr::Convert { expr, target } => {
				let lhs = self.eval(expr)?;
				let target_qty = self.eval(target)?;
				let target_label = format_target_unit(target, self.units, self.ctx.exchange_rates.as_ref());
				self.eval_convert(lhs, target_qty, target_label)
			}
		}
	}

	fn eval_unit(&mut self, ident: &str) -> Result<Quantity, CalcError> {
		let resolved = self
			.units
			.lookup_with_rates(ident, self.ctx.exchange_rates.as_ref())
			.ok_or_else(|| CalcError::UnknownIdentifier(ident.to_owned()))?;
		match resolved {
			ResolvedUnit::Fixed(def) => Ok(Quantity {
				base_value: def.to_base,
				dim: def.dimension,
				display_unit: Some(DisplayUnit {
					symbol: def.symbol,
					to_base: def.to_base,
				}),
			}),
			ResolvedUnit::Currency { code } => {
				let Some(rates) = &self.ctx.exchange_rates else {
					return Err(CalcError::MissingExternalData(
						ExternalDataKind::ExchangeRates,
					));
				};
				if self.ctx.now_secs > 0 && rates.is_stale(self.ctx.now_secs) {
					self.mark_stale(ExternalDataKind::ExchangeRates);
				}
				let to_base = rates.to_base(&code).ok_or(CalcError::MissingExternalData(
					ExternalDataKind::ExchangeRates,
				))?;
				Ok(Quantity {
					base_value: to_base,
					dim: Dimension::CURRENCY,
					display_unit: Some(DisplayUnit {
						symbol: code,
						to_base,
					}),
				})
			}
		}
	}

	fn eval_binary(&self, op: BinaryOp, lhs: Quantity, rhs: Quantity) -> Result<Quantity, CalcError> {
		match op {
			BinaryOp::Add => {
				if lhs.dim != rhs.dim {
					return Err(CalcError::IncompatibleDimension {
						detail: "cannot add quantities with different dimensions".into(),
					});
				}
				let value = check_finite(lhs.base_value + rhs.base_value)?;
				Ok(Quantity {
					base_value: value,
					dim: lhs.dim,
					display_unit: lhs.display_unit.or(rhs.display_unit),
				})
			}
			BinaryOp::Sub => {
				if lhs.dim != rhs.dim {
					return Err(CalcError::IncompatibleDimension {
						detail: "cannot subtract quantities with different dimensions".into(),
					});
				}
				let value = check_finite(lhs.base_value - rhs.base_value)?;
				Ok(Quantity {
					base_value: value,
					dim: lhs.dim,
					display_unit: lhs.display_unit.or(rhs.display_unit),
				})
			}
			BinaryOp::Mul => {
				let dim = lhs
					.dim
					.checked_mul(rhs.dim)
					.ok_or_else(|| CalcError::IncompatibleDimension {
						detail: "dimension exponent overflow".into(),
					})?;
				let value = check_finite(lhs.base_value * rhs.base_value)?;
				let display_unit = if lhs.dim.is_dimensionless() {
					rhs.display_unit
				} else if rhs.dim.is_dimensionless() {
					lhs.display_unit
				} else {
					None
				};
				Ok(Quantity {
					base_value: value,
					dim,
					display_unit,
				})
			}
			BinaryOp::Div => {
				if rhs.base_value == 0.0 {
					return Err(CalcError::DivisionByZero);
				}
				let dim = lhs
					.dim
					.checked_div(rhs.dim)
					.ok_or_else(|| CalcError::IncompatibleDimension {
						detail: "dimension exponent overflow".into(),
					})?;
				let value = check_finite(lhs.base_value / rhs.base_value)?;
				let display_unit = if rhs.dim.is_dimensionless() {
					lhs.display_unit
				} else {
					None
				};
				Ok(Quantity {
					base_value: value,
					dim,
					display_unit,
				})
			}
			BinaryOp::Pow => {
				require_dimensionless(&rhs, "exponent")?;
				let exp = rhs.base_value;
				if lhs.dim.is_dimensionless() {
					let value = check_finite(lhs.base_value.powf(exp))?;
					return Ok(Quantity::scalar(value));
				}

				// Integer power of a dimensional quantity (for example, `m^2`, `(10 m)^2`).
				if exp.fract() == 0.0 && (-127.0..=127.0).contains(&exp) {
					let exp_i8 = exp as i8;
					let dim = lhs
						.dim
						.powi(exp_i8)
						.ok_or_else(|| CalcError::IncompatibleDimension {
							detail: "dimension exponent overflow".into(),
						})?;
					let value = check_finite(lhs.base_value.powi(i32::from(exp_i8)))?;
					return Ok(Quantity {
						base_value: value,
						dim,
						display_unit: None,
					});
				}

				// Reciprocal integer root (for example, `(9 m^2)^0.5`).
				if exp != 0.0 {
					let inv = 1.0 / exp;
					let rounded = inv.round();
					if (inv - rounded).abs() < 1e-12 && (2.0..=127.0).contains(&rounded) {
						let n = rounded as i8;
						if let Some(dim) = lhs.dim.root(n) {
							let value = check_finite(lhs.base_value.powf(exp))?;
							return Ok(Quantity {
								base_value: value,
								dim,
								display_unit: None,
							});
						}
					}
				}

				Err(CalcError::IncompatibleDimension {
					detail: "fractional exponent does not yield integer dimension exponents".into(),
				})
			}
		}
	}

	fn eval_convert(
		&self,
		lhs: Quantity,
		target: Quantity,
		target_label: Option<String>,
	) -> Result<Quantity, CalcError> {
		if target.base_value == 0.0 {
			return Err(CalcError::DivisionByZero);
		}
		if lhs.dim != target.dim {
			// Allow converting a dimensionless radian value to an angle unit (e.g. `asin(1) in deg`).
			if !(lhs.dim.is_dimensionless() && target.dim == Dimension::ANGLE) {
				return Err(CalcError::IncompatibleDimension {
					detail: "cannot convert between incompatible dimensions".into(),
				});
			}
		}
		let symbol = target_label
			.or_else(|| target.display_unit.map(|u| u.symbol))
			.unwrap_or_else(|| target.dim.to_string());
		Ok(Quantity {
			base_value: lhs.base_value,
			dim: target.dim,
			display_unit: Some(DisplayUnit {
				symbol,
				to_base: target.base_value,
			}),
		})
	}

	fn eval_call(&self, name: &str, args: &[Quantity]) -> Result<Quantity, CalcError> {
		match name {
			// Trigonometric functions accept dimensionless (per AngleUnit) or Angle.
			"sin" => {
				let x = self.angle_arg(name, args)?;
				Ok(Quantity::scalar(snap_trig_zero(x.sin())))
			}
			"cos" => {
				let x = self.angle_arg(name, args)?;
				Ok(Quantity::scalar(snap_trig_zero(x.cos())))
			}
			"tan" => {
				let x = self.angle_arg(name, args)?;
				let c = x.cos();
				if c.abs() < TRIG_ZERO_EPS {
					return Err(CalcError::DomainError("tangent is undefined".into()));
				}
				Ok(Quantity::scalar(snap_trig_zero(x.sin() / c)))
			}
			"csc" => {
				let x = self.angle_arg(name, args)?;
				let s = x.sin();
				if s.abs() < TRIG_ZERO_EPS {
					return Err(CalcError::DomainError("cosecant is undefined".into()));
				}
				Ok(Quantity::scalar(check_finite(1.0 / s)?))
			}
			"sec" => {
				let x = self.angle_arg(name, args)?;
				let c = x.cos();
				if c.abs() < TRIG_ZERO_EPS {
					return Err(CalcError::DomainError("secant is undefined".into()));
				}
				Ok(Quantity::scalar(check_finite(1.0 / c)?))
			}
			"cot" => {
				let x = self.angle_arg(name, args)?;
				let s = x.sin();
				if s.abs() < TRIG_ZERO_EPS {
					return Err(CalcError::DomainError("cotangent is undefined".into()));
				}
				Ok(Quantity::scalar(snap_trig_zero(x.cos() / s)))
			}

			// Inverse trigonometric functions (return radians as dimensionless scalar).
			"asin" | "arcsin" => {
				let x = one_scalar_arg(name, args)?;
				if !(-1.0..=1.0).contains(&x) {
					return Err(CalcError::DomainError(
						"asin expects input in [-1, 1]".into(),
					));
				}
				Ok(Quantity::scalar(self.rad_to_output_angle(x.asin())))
			}
			"acos" | "arccos" => {
				let x = one_scalar_arg(name, args)?;
				if !(-1.0..=1.0).contains(&x) {
					return Err(CalcError::DomainError(
						"acos expects input in [-1, 1]".into(),
					));
				}
				Ok(Quantity::scalar(self.rad_to_output_angle(x.acos())))
			}
			"atan" | "arctan" => {
				let x = one_scalar_arg(name, args)?;
				Ok(Quantity::scalar(self.rad_to_output_angle(x.atan())))
			}
			"atan2" => {
				let (y, x) = two_scalar_args(name, args)?;
				Ok(Quantity::scalar(self.rad_to_output_angle(y.atan2(x))))
			}

			// Hyperbolic functions.
			"sinh" => Ok(Quantity::scalar(check_finite(
				one_scalar_arg(name, args)?.sinh(),
			)?)),
			"cosh" => Ok(Quantity::scalar(check_finite(
				one_scalar_arg(name, args)?.cosh(),
			)?)),
			"tanh" => Ok(Quantity::scalar(one_scalar_arg(name, args)?.tanh())),
			"asinh" => Ok(Quantity::scalar(one_scalar_arg(name, args)?.asinh())),
			"acosh" => {
				let x = one_scalar_arg(name, args)?;
				if x < 1.0 {
					return Err(CalcError::DomainError("acosh expects input >= 1".into()));
				}
				Ok(Quantity::scalar(x.acosh()))
			}
			"atanh" => {
				let x = one_scalar_arg(name, args)?;
				if x <= -1.0 || x >= 1.0 {
					return Err(CalcError::DomainError(
						"atanh expects input in (-1, 1)".into(),
					));
				}
				Ok(Quantity::scalar(x.atanh()))
			}

			// Exponential & logarithmic functions.
			"exp" => Ok(Quantity::scalar(check_finite(
				one_scalar_arg(name, args)?.exp(),
			)?)),
			"ln" => {
				let x = one_scalar_arg(name, args)?;
				if x <= 0.0 {
					return Err(CalcError::DomainError("ln expects positive input".into()));
				}
				Ok(Quantity::scalar(x.ln()))
			}
			"log10" => {
				let x = one_scalar_arg(name, args)?;
				if x <= 0.0 {
					return Err(CalcError::DomainError(
						"log10 expects positive input".into(),
					));
				}
				Ok(Quantity::scalar(x.log10()))
			}
			"log2" => {
				let x = one_scalar_arg(name, args)?;
				if x <= 0.0 {
					return Err(CalcError::DomainError("log2 expects positive input".into()));
				}
				Ok(Quantity::scalar(x.log2()))
			}
			"log" => match args.len() {
				1 => {
					let x = one_scalar_arg(name, args)?;
					if x <= 0.0 {
						return Err(CalcError::DomainError("log expects positive input".into()));
					}
					Ok(Quantity::scalar(x.log10()))
				}
				2 => {
					let (base, x) = two_scalar_args(name, args)?;
					if base <= 0.0 || base == 1.0 || x <= 0.0 {
						return Err(CalcError::DomainError(
							"log(base, x) requires base > 0, base != 1, x > 0".into(),
						));
					}
					Ok(Quantity::scalar(x.log(base)))
				}
				got => Err(CalcError::WrongArity {
					name: name.to_owned(),
					expected: "1 or 2",
					got,
				}),
			},

			// Roots (dimension-aware when exponents divide evenly).
			"sqrt" => {
				let q = one_arg(name, args)?;
				if q.base_value < 0.0 {
					return Err(CalcError::DomainError(
						"sqrt expects non-negative input".into(),
					));
				}
				let dim = q
					.dim
					.root(2)
					.ok_or_else(|| CalcError::IncompatibleDimension {
						detail: "sqrt requires even dimension exponents".into(),
					})?;
				Ok(Quantity {
					base_value: q.base_value.sqrt(),
					dim,
					display_unit: None,
				})
			}
			"cbrt" => {
				let q = one_arg(name, args)?;
				let dim = q
					.dim
					.root(3)
					.ok_or_else(|| CalcError::IncompatibleDimension {
						detail: "cbrt requires dimension exponents divisible by 3".into(),
					})?;
				Ok(Quantity {
					base_value: q.base_value.cbrt(),
					dim,
					display_unit: None,
				})
			}

			// Rounding & magnitude.
			"abs" => {
				let mut q = one_arg(name, args)?.clone();
				q.base_value = q.base_value.abs();
				Ok(q)
			}
			"floor" => Ok(Quantity::scalar(one_scalar_arg(name, args)?.floor())),
			"ceil" => Ok(Quantity::scalar(one_scalar_arg(name, args)?.ceil())),
			"round" => Ok(Quantity::scalar(one_scalar_arg(name, args)?.round())),
			"trunc" => Ok(Quantity::scalar(one_scalar_arg(name, args)?.trunc())),
			"sign" => {
				let x = one_scalar_arg(name, args)?;
				let s = if x > 0.0 {
					1.0
				} else if x < 0.0 {
					-1.0
				} else {
					0.0
				};
				Ok(Quantity::scalar(s))
			}

			// Combinatorics & multi-arg helpers.
			"factorial" => {
				let x = one_scalar_arg(name, args)?;
				Ok(Quantity::scalar(factorial(x)?))
			}
			"pow" => {
				if args.len() != 2 {
					return Err(CalcError::WrongArity {
						name: name.to_owned(),
						expected: "2",
						got: args.len(),
					});
				}
				self.eval_binary(BinaryOp::Pow, args[0].clone(), args[1].clone())
			}
			"hypot" => {
				if args.len() != 2 {
					return Err(CalcError::WrongArity {
						name: name.to_owned(),
						expected: "2",
						got: args.len(),
					});
				}
				if args[0].dim != args[1].dim {
					return Err(CalcError::IncompatibleDimension {
						detail: "hypot arguments must share the same dimension".into(),
					});
				}
				Ok(Quantity {
					base_value: check_finite(args[0].base_value.hypot(args[1].base_value))?,
					dim: args[0].dim,
					display_unit: args[0]
						.display_unit
						.clone()
						.or_else(|| args[1].display_unit.clone()),
				})
			}
			"min" | "max" => {
				if args.is_empty() {
					return Err(CalcError::WrongArity {
						name: name.to_owned(),
						expected: "at least 1",
						got: 0,
					});
				}
				let first_dim = args[0].dim;
				let mut best = args[0].clone();
				for item in &args[1..] {
					if item.dim != first_dim {
						return Err(CalcError::IncompatibleDimension {
							detail: format!("{name} arguments must share the same dimension"),
						});
					}
					let replace = if name == "min" {
						item.base_value < best.base_value
					} else {
						item.base_value > best.base_value
					};
					if replace {
						best.base_value = item.base_value;
					}
				}
				Ok(best)
			}
			"mod" => {
				let (a, b) = two_scalar_args(name, args)?;
				if b == 0.0 {
					return Err(CalcError::DivisionByZero);
				}
				Ok(Quantity::scalar(a.rem_euclid(b)))
			}
			"gcd" => {
				let (a, b) = two_int_args(name, args)?;
				Ok(Quantity::scalar(
					gcd_u64(a.unsigned_abs(), b.unsigned_abs()) as f64,
				))
			}
			"lcm" => {
				let (a, b) = two_int_args(name, args)?;
				let ua = a.unsigned_abs();
				let ub = b.unsigned_abs();
				if ua == 0 || ub == 0 {
					return Ok(Quantity::scalar(0.0));
				}
				let g = gcd_u64(ua, ub);
				let res = (ua / g) as f64 * ub as f64;
				Ok(Quantity::scalar(check_finite(res)?))
			}
			"ncr" | "choose" => {
				let (n, k) = two_int_args(name, args)?;
				if n < 0 || k < 0 || k > n {
					return Err(CalcError::DomainError("nCr requires 0 <= k <= n".into()));
				}
				Ok(Quantity::scalar(combinations(n as u64, k as u64)?))
			}
			"npr" => {
				let (n, k) = two_int_args(name, args)?;
				if n < 0 || k < 0 || k > n {
					return Err(CalcError::DomainError("nPr requires 0 <= k <= n".into()));
				}
				Ok(Quantity::scalar(permutations(n as u64, k as u64)?))
			}

			_ => Err(CalcError::UnknownIdentifier(name.to_owned())),
		}
	}

	fn angle_arg(&self, name: &str, args: &[Quantity]) -> Result<f64, CalcError> {
		let q = one_arg(name, args)?;
		if q.dim == Dimension::ANGLE {
			// Angle quantities are already normalized to radians in `base_value`.
			Ok(q.base_value)
		} else if q.dim.is_dimensionless() {
			match self.ctx.angle_unit {
				AngleUnit::Radians => Ok(q.base_value),
				AngleUnit::Degrees => Ok(q.base_value * PI / 180.0),
			}
		} else {
			Err(CalcError::IncompatibleDimension {
				detail: format!("{name} expects an angle or dimensionless number"),
			})
		}
	}

	fn rad_to_output_angle(&self, rad: f64) -> f64 {
		match self.ctx.angle_unit {
			AngleUnit::Radians => rad,
			AngleUnit::Degrees => rad * 180.0 / PI,
		}
	}
}

fn one_arg<'a>(name: &str, args: &'a [Quantity]) -> Result<&'a Quantity, CalcError> {
	if args.len() != 1 {
		return Err(CalcError::WrongArity {
			name: name.to_owned(),
			expected: "1",
			got: args.len(),
		});
	}
	Ok(&args[0])
}

fn one_scalar_arg(name: &str, args: &[Quantity]) -> Result<f64, CalcError> {
	let q = one_arg(name, args)?;
	require_dimensionless(q, name)?;
	Ok(q.base_value)
}

fn two_scalar_args(name: &str, args: &[Quantity]) -> Result<(f64, f64), CalcError> {
	if args.len() != 2 {
		return Err(CalcError::WrongArity {
			name: name.to_owned(),
			expected: "2",
			got: args.len(),
		});
	}
	require_dimensionless(&args[0], name)?;
	require_dimensionless(&args[1], name)?;
	Ok((args[0].base_value, args[1].base_value))
}

fn two_int_args(name: &str, args: &[Quantity]) -> Result<(i64, i64), CalcError> {
	let (a, b) = two_scalar_args(name, args)?;
	if a.fract() != 0.0 || b.fract() != 0.0 || a.abs() > 1e15 || b.abs() > 1e15 {
		return Err(CalcError::DomainError(format!(
			"{name} expects integer arguments"
		)));
	}
	Ok((a as i64, b as i64))
}

fn require_dimensionless(q: &Quantity, context: &str) -> Result<(), CalcError> {
	if q.dim.is_dimensionless() {
		Ok(())
	} else {
		Err(CalcError::IncompatibleDimension {
			detail: format!("{context} requires a dimensionless value"),
		})
	}
}

fn snap_trig_zero(v: f64) -> f64 {
	if v.abs() < TRIG_ZERO_EPS { 0.0 } else { v }
}

fn check_finite(v: f64) -> Result<f64, CalcError> {
	if v.is_nan() {
		Err(CalcError::DomainError("result is undefined".into()))
	} else if !v.is_finite() {
		Err(CalcError::Overflow)
	} else {
		Ok(v)
	}
}

/// Computes `x!`: exact iterative product for integers `0..=170`, and Lanczos
/// approximation of `Γ(x + 1)` for non-integer reals.
fn factorial(x: f64) -> Result<f64, CalcError> {
	if !x.is_finite() {
		return Err(CalcError::Overflow);
	}
	if x.fract() == 0.0 {
		if x < 0.0 {
			return Err(CalcError::DomainError(
				"factorial is undefined for negative integers".into(),
			));
		}
		if x > 170.0 {
			return Err(CalcError::Overflow);
		}
		let n = x as u32;
		let mut acc = 1.0_f64;
		for i in 2..=n {
			acc *= f64::from(i);
		}
		return check_finite(acc);
	}

	check_finite(gamma(x + 1.0)?)
}

/// Lanczos approximation of the Gamma function `Γ(z)` (`g = 7`, 9 coefficients).
fn gamma(z: f64) -> Result<f64, CalcError> {
	const P: [f64; 9] = [
		0.999_999_999_999_809_9,
		676.520_368_121_885_1,
		-1_259.139_216_722_402_8,
		771.323_428_777_653_1,
		-176.615_029_162_140_6,
		12.507_343_278_686_905,
		-0.138_571_095_265_720_12,
		9.984_369_578_019_572e-6,
		1.505_632_735_149_311_6e-7,
	];

	if z < 0.5 {
		let denom = (PI * z).sin();
		if denom.abs() < 1e-15 {
			return Err(CalcError::DomainError(
				"gamma is undefined at non-positive integers".into(),
			));
		}
		return Ok(PI / (denom * gamma(1.0 - z)?));
	}

	let z = z - 1.0;
	let mut x = P[0];
	for (i, &coeff) in P.iter().enumerate().skip(1) {
		x += coeff / (z + i as f64);
	}
	let t = z + 7.5;
	Ok((2.0 * PI).sqrt() * t.powf(z + 0.5) * (-t).exp() * x)
}

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
	while b != 0 {
		let r = a % b;
		a = b;
		b = r;
	}
	a
}

fn combinations(n: u64, k: u64) -> Result<f64, CalcError> {
	let k = k.min(n - k);
	let mut acc = 1.0_f64;
	for i in 1..=k {
		acc = acc * (n - k + i) as f64 / i as f64;
		if !acc.is_finite() {
			return Err(CalcError::Overflow);
		}
	}
	Ok(acc.round())
}

fn permutations(n: u64, k: u64) -> Result<f64, CalcError> {
	let mut acc = 1.0_f64;
	for i in 0..k {
		acc *= (n - i) as f64;
		if !acc.is_finite() {
			return Err(CalcError::Overflow);
		}
	}
	Ok(acc)
}

/// Derives a clean unit label from a conversion target AST (e.g. `m/s`, `CNY`, `m^2`).
fn format_target_unit(
	expr: &Expr,
	units: &UnitRegistry,
	rates: Option<&crate::context::ExchangeRates>,
) -> Option<String> {
	match expr {
		Expr::Unit(ident) => match units.lookup_with_rates(ident, rates)? {
			ResolvedUnit::Fixed(def) => Some(def.symbol),
			ResolvedUnit::Currency { code } => Some(code),
		},
		Expr::Binary {
			op: BinaryOp::Mul,
			lhs,
			rhs,
		} => Some(format!(
			"{}·{}",
			format_target_unit(lhs, units, rates)?,
			format_target_unit(rhs, units, rates)?
		)),
		Expr::Binary {
			op: BinaryOp::Div,
			lhs,
			rhs,
		} => Some(format!(
			"{}/{}",
			format_target_unit(lhs, units, rates)?,
			format_target_unit(rhs, units, rates)?
		)),
		Expr::Binary {
			op: BinaryOp::Pow,
			lhs,
			rhs,
		} => {
			if let Expr::Number(n) = rhs.as_ref() {
				Some(format!(
					"{}^{}",
					format_target_unit(lhs, units, rates)?,
					format_scalar(*n)
				))
			} else {
				None
			}
		}
		_ => None,
	}
}
