//! Physical and monetary dimension exponent vectors and algebraic operations.
//!
//! Each [`Quantity`](crate::eval::Quantity) carries a stack-allocated
//! [`Dimension`] vector tracking integer exponents for independent base
//! dimensions (time, length, mass, data, current, angle, currency). Dimensions
//! combine algebraically under multiplication, division, and integer
//! powers/roots, so compound expressions like `5000 MiB / 50 Mbps` or
//! `25 USD/h * 8 h in rmb` evaluate uniformly without special-case syntax.

use std::fmt;

/// Number of orthogonal base dimensions tracked by [`Dimension`].
const BASE_COUNT: usize = 7;

const IDX_TIME: usize = 0;
const IDX_LENGTH: usize = 1;
const IDX_MASS: usize = 2;
const IDX_DATA: usize = 3;
const IDX_CURRENT: usize = 4;
const IDX_ANGLE: usize = 5;
const IDX_CURRENCY: usize = 6;

const BASE_SYMBOLS: [&str; BASE_COUNT] = ["s", "m", "kg", "bit", "A", "rad", "USD"];

/// Exponent vector representing a physical, informational, or monetary dimension.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Dimension([i8; BASE_COUNT]);

impl Dimension {
	/// Pure scalar with no physical dimension.
	pub const DIMENSIONLESS: Self = Self([0; BASE_COUNT]);
	/// Time (`s`).
	pub const TIME: Self = Self::single(IDX_TIME, 1);
	/// Length (`m`).
	pub const LENGTH: Self = Self::single(IDX_LENGTH, 1);
	/// Mass (`kg`).
	pub const MASS: Self = Self::single(IDX_MASS, 1);
	/// Information / digital storage (`bit`).
	pub const DATA: Self = Self::single(IDX_DATA, 1);
	/// Electric current (`A`).
	pub const CURRENT: Self = Self::single(IDX_CURRENT, 1);
	/// Plane angle (`rad`).
	pub const ANGLE: Self = Self::single(IDX_ANGLE, 1);
	/// Monetary value (base normalized to the exchange-rate table's base currency).
	pub const CURRENCY: Self = Self::single(IDX_CURRENCY, 1);

	/// Frequency (`1 / s`).
	pub const FREQUENCY: Self = Self::single(IDX_TIME, -1);
	/// Speed (`m / s`).
	pub const SPEED: Self = Self([-1, 1, 0, 0, 0, 0, 0]);
	/// Acceleration (`m / s^2`).
	pub const ACCELERATION: Self = Self([-2, 1, 0, 0, 0, 0, 0]);
	/// Area (`m^2`).
	pub const AREA: Self = Self::single(IDX_LENGTH, 2);
	/// Volume (`m^3`).
	pub const VOLUME: Self = Self::single(IDX_LENGTH, 3);
	/// Data transfer rate (`bit / s`).
	pub const DATA_RATE: Self = Self([-1, 0, 0, 1, 0, 0, 0]);
	/// Force (`kg * m / s^2`).
	pub const FORCE: Self = Self([-2, 1, 1, 0, 0, 0, 0]);
	/// Energy (`kg * m^2 / s^2`).
	pub const ENERGY: Self = Self([-2, 2, 1, 0, 0, 0, 0]);
	/// Power (`kg * m^2 / s^3`).
	pub const POWER: Self = Self([-3, 2, 1, 0, 0, 0, 0]);
	/// Electric potential (`kg * m^2 / (s^3 * A)`).
	pub const VOLTAGE: Self = Self([-3, 2, 1, 0, -1, 0, 0]);
	/// Electric resistance (`kg * m^2 / (s^3 * A^2)`).
	pub const RESISTANCE: Self = Self([-3, 2, 1, 0, -2, 0, 0]);

	const fn single(idx: usize, exp: i8) -> Self {
		let mut arr = [0; BASE_COUNT];
		arr[idx] = exp;
		Self(arr)
	}

	/// Returns `true` when all dimension exponents are zero.
	pub const fn is_dimensionless(self) -> bool {
		let mut i = 0;
		while i < BASE_COUNT {
			if self.0[i] != 0 {
				return false;
			}
			i += 1;
		}
		true
	}

	/// Returns `true` when this dimension involves currency (exponent non-zero).
	pub const fn involves_currency(self) -> bool {
		self.0[IDX_CURRENCY] != 0
	}

	/// Multiplies two dimensions by summing exponents.
	pub fn checked_mul(self, rhs: Self) -> Option<Self> {
		let mut out = [0; BASE_COUNT];
		for i in 0..BASE_COUNT {
			out[i] = self.0[i].checked_add(rhs.0[i])?;
		}
		Some(Self(out))
	}

	/// Divides two dimensions by subtracting exponents.
	pub fn checked_div(self, rhs: Self) -> Option<Self> {
		let mut out = [0; BASE_COUNT];
		for i in 0..BASE_COUNT {
			out[i] = self.0[i].checked_sub(rhs.0[i])?;
		}
		Some(Self(out))
	}

	/// Raises a dimension to an integer power.
	pub fn powi(self, exp: i8) -> Option<Self> {
		let mut out = [0; BASE_COUNT];
		for i in 0..BASE_COUNT {
			out[i] = self.0[i].checked_mul(exp)?;
		}
		Some(Self(out))
	}

	/// Takes the `n`-th root of a dimension when every exponent is divisible by `n`.
	pub fn root(self, n: i8) -> Option<Self> {
		if n == 0 {
			return None;
		}
		let mut out = [0; BASE_COUNT];
		for i in 0..BASE_COUNT {
			if self.0[i] % n != 0 {
				return None;
			}
			out[i] = self.0[i] / n;
		}
		Some(Self(out))
	}

	/// Returns a concise human-readable category label for UI badges.
	pub fn category_label(self) -> &'static str {
		match self {
			Self::DIMENSIONLESS => "Calculator",
			Self::TIME => "Time",
			Self::LENGTH => "Length",
			Self::MASS => "Mass",
			Self::DATA => "Data",
			Self::DATA_RATE => "Data Rate",
			Self::ANGLE => "Angle",
			Self::CURRENCY => "Currency",
			Self::FREQUENCY => "Frequency",
			Self::SPEED => "Speed",
			Self::ACCELERATION => "Acceleration",
			Self::AREA => "Area",
			Self::VOLUME => "Volume",
			Self::FORCE => "Force",
			Self::ENERGY => "Energy",
			Self::POWER => "Power",
			Self::CURRENT => "Current",
			Self::VOLTAGE => "Voltage",
			Self::RESISTANCE => "Resistance",
			_ => "Quantity",
		}
	}

	/// Returns the canonical display symbol and scale factor relative to base units.
	///
	/// `currency_base` names the base currency symbol of the active exchange-rate
	/// snapshot (for example, `"USD"`).
	pub fn canonical_unit(self, currency_base: &str) -> Option<(String, f64)> {
		if self.is_dimensionless() {
			return None;
		}
		if self == Self::CURRENCY {
			return Some((currency_base.to_owned(), 1.0));
		}
		let known: Option<(&str, f64)> = match self {
			Self::TIME => Some(("s", 1.0)),
			Self::LENGTH => Some(("m", 1.0)),
			Self::MASS => Some(("kg", 1.0)),
			Self::DATA => Some(("B", 8.0)),
			Self::DATA_RATE => Some(("bps", 1.0)),
			Self::CURRENT => Some(("A", 1.0)),
			Self::ANGLE => Some(("rad", 1.0)),
			Self::FREQUENCY => Some(("Hz", 1.0)),
			Self::SPEED => Some(("m/s", 1.0)),
			Self::ACCELERATION => Some(("m/s^2", 1.0)),
			Self::AREA => Some(("m^2", 1.0)),
			Self::VOLUME => Some(("m^3", 1.0)),
			Self::FORCE => Some(("N", 1.0)),
			Self::ENERGY => Some(("J", 1.0)),
			Self::POWER => Some(("W", 1.0)),
			Self::VOLTAGE => Some(("V", 1.0)),
			Self::RESISTANCE => Some(("Ω", 1.0)),
			_ => None,
		};
		if let Some((sym, scale)) = known {
			return Some((sym.to_owned(), scale));
		}

		Some((self.format_with_currency_base(currency_base), 1.0))
	}

	fn format_with_currency_base(self, currency_base: &str) -> String {
		let mut numer = Vec::new();
		let mut denom = Vec::new();
		for (idx, exp) in self.0.into_iter().enumerate() {
			let sym = if idx == IDX_CURRENCY {
				currency_base
			} else {
				BASE_SYMBOLS[idx]
			};
			if exp > 0 {
				if exp == 1 {
					numer.push(sym.to_owned());
				} else {
					numer.push(format!("{sym}^{exp}"));
				}
			} else if exp < 0 {
				let abs = exp.unsigned_abs();
				if abs == 1 {
					denom.push(sym.to_owned());
				} else {
					denom.push(format!("{sym}^{abs}"));
				}
			}
		}

		match (numer.is_empty(), denom.is_empty()) {
			(true, true) => String::new(),
			(false, true) => numer.join("·"),
			(true, false) => {
				if denom.len() == 1 {
					format!("1/{}", denom[0])
				} else {
					format!("1/({})", denom.join("·"))
				}
			}
			(false, false) => {
				let num = numer.join("·");
				if denom.len() == 1 {
					format!("{num}/{}", denom[0])
				} else {
					format!("{num}/({})", denom.join("·"))
				}
			}
		}
	}
}

impl fmt::Display for Dimension {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.format_with_currency_base("USD"))
	}
}
