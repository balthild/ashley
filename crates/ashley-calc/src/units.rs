//! Unit registry with SI decimal, IEC binary, and dynamic currency resolution.
//!
//! Maps physical unit symbols and names (such as `MiB`, `Mbps`, `km`, `deg`,
//! `°`, `s`) to their canonical [`Dimension`] and linear scale factor, and
//! recognizes ISO-4217 currency codes/aliases (`usd`, `cny`, `rmb`, `$`, `€`,
//! `£`, etc.) whose runtime scale factors come from [`crate::context::EvalContext`].

use std::f64::consts::PI;

use crate::context::ExchangeRates;
use crate::dimension::Dimension;

/// Resolved unit entry returned by [`UnitRegistry::lookup`].
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedUnit {
	/// Static physical/informational unit with a known constant scale factor.
	Fixed(UnitDef),
	/// Dynamic currency unit identified by its canonical ISO-4217 code (e.g. `"CNY"`).
	Currency {
		/// Canonical uppercase currency code used for display and rate lookup.
		code: String,
	},
}

/// Resolved linear physical unit definition.
#[derive(Debug, Clone, PartialEq)]
pub struct UnitDef {
	/// Display symbol used when formatting results (for example, `"MiB"`, `"s"`).
	pub symbol: String,
	/// Physical dimension of this unit.
	pub dimension: Dimension,
	/// Multiplier converting one unit into canonical base units.
	pub to_base: f64,
}

#[derive(Debug, Clone, Copy)]
enum PrefixPolicy {
	None,
	/// Full SI metric prefixes (`n` through `P`).
	SiAll,
	/// Large SI decimal prefixes (`k`/`K`, `M`, `G`, `T`, `P`).
	SiLarge,
	/// Large SI decimal prefixes (`k`/`K`, `M`, `G`, `T`, `P`) plus IEC binary prefixes (`Ki`..`Pi`).
	SiLargeAndIec,
}

#[derive(Debug, Clone, Copy)]
struct BaseUnitSpec {
	names: &'static [&'static str],
	symbol: &'static str,
	dimension: Dimension,
	to_base: f64,
	prefixes: PrefixPolicy,
}

const SI_ALL_PREFIXES: &[(&str, f64)] = &[
	("n", 1e-9),
	("u", 1e-6),
	("µ", 1e-6),
	("μ", 1e-6),
	("m", 1e-3),
	("c", 1e-2),
	("d", 1e-1),
	("k", 1e3),
	("M", 1e6),
	("G", 1e9),
	("T", 1e12),
	("P", 1e15),
];

const SI_LARGE_PREFIXES: &[(&str, f64)] = &[
	("k", 1e3),
	("K", 1e3),
	("M", 1e6),
	("G", 1e9),
	("T", 1e12),
	("P", 1e15),
];

const IEC_PREFIXES: &[(&str, f64)] = &[
	("Ki", 1024.0),
	("Mi", 1_048_576.0),
	("Gi", 1_073_741_824.0),
	("Ti", 1_099_511_627_776.0),
	("Pi", 1_125_899_906_842_624.0),
];

const BUILTIN_UNITS: &[BaseUnitSpec] = &[
	// Data (base: bit = 1.0)
	BaseUnitSpec {
		names: &["b", "bit", "bits"],
		symbol: "bit",
		dimension: Dimension::DATA,
		to_base: 1.0,
		prefixes: PrefixPolicy::SiLargeAndIec,
	},
	BaseUnitSpec {
		names: &["B", "byte", "bytes"],
		symbol: "B",
		dimension: Dimension::DATA,
		to_base: 8.0,
		prefixes: PrefixPolicy::SiLargeAndIec,
	},
	// Data transfer rates (base: bit/s = 1.0)
	BaseUnitSpec {
		names: &["bps"],
		symbol: "bps",
		dimension: Dimension::DATA_RATE,
		to_base: 1.0,
		prefixes: PrefixPolicy::SiLargeAndIec,
	},
	BaseUnitSpec {
		names: &["Bps"],
		symbol: "Bps",
		dimension: Dimension::DATA_RATE,
		to_base: 8.0,
		prefixes: PrefixPolicy::SiLargeAndIec,
	},
	// Time (base: s = 1.0)
	BaseUnitSpec {
		names: &["s", "sec", "secs", "second", "seconds"],
		symbol: "s",
		dimension: Dimension::TIME,
		to_base: 1.0,
		prefixes: PrefixPolicy::SiAll,
	},
	BaseUnitSpec {
		names: &["min", "mins", "minute", "minutes"],
		symbol: "min",
		dimension: Dimension::TIME,
		to_base: 60.0,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["h", "hr", "hrs", "hour", "hours"],
		symbol: "h",
		dimension: Dimension::TIME,
		to_base: 3600.0,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["day", "days"],
		symbol: "day",
		dimension: Dimension::TIME,
		to_base: 86_400.0,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["wk", "week", "weeks"],
		symbol: "wk",
		dimension: Dimension::TIME,
		to_base: 604_800.0,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["yr", "year", "years"],
		symbol: "yr",
		dimension: Dimension::TIME,
		to_base: 31_536_000.0,
		prefixes: PrefixPolicy::None,
	},
	// Length (base: m = 1.0)
	BaseUnitSpec {
		names: &["m", "meter", "meters", "metre", "metres"],
		symbol: "m",
		dimension: Dimension::LENGTH,
		to_base: 1.0,
		prefixes: PrefixPolicy::SiAll,
	},
	BaseUnitSpec {
		names: &["in", "inch", "inches"],
		symbol: "in",
		dimension: Dimension::LENGTH,
		to_base: 0.0254,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["ft", "foot", "feet"],
		symbol: "ft",
		dimension: Dimension::LENGTH,
		to_base: 0.3048,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["yd", "yard", "yards"],
		symbol: "yd",
		dimension: Dimension::LENGTH,
		to_base: 0.9144,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["mi", "mile", "miles"],
		symbol: "mi",
		dimension: Dimension::LENGTH,
		to_base: 1609.344,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["nmi"],
		symbol: "nmi",
		dimension: Dimension::LENGTH,
		to_base: 1852.0,
		prefixes: PrefixPolicy::None,
	},
	// Mass (base: kg = 1.0)
	BaseUnitSpec {
		names: &["g", "gram", "grams"],
		symbol: "g",
		dimension: Dimension::MASS,
		to_base: 1e-3,
		prefixes: PrefixPolicy::SiAll,
	},
	BaseUnitSpec {
		names: &["ton", "tons", "tonne", "tonnes"],
		symbol: "t",
		dimension: Dimension::MASS,
		to_base: 1000.0,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["oz", "ounce", "ounces"],
		symbol: "oz",
		dimension: Dimension::MASS,
		to_base: 0.028_349_523_125,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["lb", "lbs", "pound", "pounds"],
		symbol: "lb",
		dimension: Dimension::MASS,
		to_base: 0.453_592_37,
		prefixes: PrefixPolicy::None,
	},
	// Angle (base: rad = 1.0)
	BaseUnitSpec {
		names: &["rad", "radian", "radians"],
		symbol: "rad",
		dimension: Dimension::ANGLE,
		to_base: 1.0,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["deg", "degree", "degrees", "°"],
		symbol: "deg",
		dimension: Dimension::ANGLE,
		to_base: PI / 180.0,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["turn", "turns"],
		symbol: "turn",
		dimension: Dimension::ANGLE,
		to_base: 2.0 * PI,
		prefixes: PrefixPolicy::None,
	},
	// Frequency (base: Hz = 1/s)
	BaseUnitSpec {
		names: &["Hz", "hz", "hertz"],
		symbol: "Hz",
		dimension: Dimension::FREQUENCY,
		to_base: 1.0,
		prefixes: PrefixPolicy::SiLarge,
	},
	// Speed
	BaseUnitSpec {
		names: &["mph"],
		symbol: "mph",
		dimension: Dimension::SPEED,
		to_base: 1609.344 / 3600.0,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["kph", "kmh"],
		symbol: "km/h",
		dimension: Dimension::SPEED,
		to_base: 1000.0 / 3600.0,
		prefixes: PrefixPolicy::None,
	},
	BaseUnitSpec {
		names: &["knot", "knots", "kn"],
		symbol: "kn",
		dimension: Dimension::SPEED,
		to_base: 1852.0 / 3600.0,
		prefixes: PrefixPolicy::None,
	},
	// Volume
	BaseUnitSpec {
		names: &["L", "l", "liter", "liters", "litre", "litres"],
		symbol: "L",
		dimension: Dimension::VOLUME,
		to_base: 1e-3,
		prefixes: PrefixPolicy::SiAll,
	},
	// Force, energy, power, electrical
	BaseUnitSpec {
		names: &["N", "newton", "newtons"],
		symbol: "N",
		dimension: Dimension::FORCE,
		to_base: 1.0,
		prefixes: PrefixPolicy::SiAll,
	},
	BaseUnitSpec {
		names: &["J", "joule", "joules"],
		symbol: "J",
		dimension: Dimension::ENERGY,
		to_base: 1.0,
		prefixes: PrefixPolicy::SiAll,
	},
	BaseUnitSpec {
		names: &["Wh"],
		symbol: "Wh",
		dimension: Dimension::ENERGY,
		to_base: 3600.0,
		prefixes: PrefixPolicy::SiLarge,
	},
	BaseUnitSpec {
		names: &["cal"],
		symbol: "cal",
		dimension: Dimension::ENERGY,
		to_base: 4.184,
		prefixes: PrefixPolicy::SiLarge,
	},
	BaseUnitSpec {
		names: &["W", "watt", "watts"],
		symbol: "W",
		dimension: Dimension::POWER,
		to_base: 1.0,
		prefixes: PrefixPolicy::SiAll,
	},
	BaseUnitSpec {
		names: &["A", "amp", "amps", "ampere", "amperes"],
		symbol: "A",
		dimension: Dimension::CURRENT,
		to_base: 1.0,
		prefixes: PrefixPolicy::SiAll,
	},
	BaseUnitSpec {
		names: &["V", "volt", "volts"],
		symbol: "V",
		dimension: Dimension::VOLTAGE,
		to_base: 1.0,
		prefixes: PrefixPolicy::SiAll,
	},
	BaseUnitSpec {
		names: &["ohm", "ohms", "Ω"],
		symbol: "Ω",
		dimension: Dimension::RESISTANCE,
		to_base: 1.0,
		prefixes: PrefixPolicy::SiAll,
	},
];

/// Built-in currency aliases (lowercase ASCII or currency symbols) mapped to
/// canonical ISO-4217 uppercase codes.
const BUILTIN_CURRENCIES: &[(&str, &str)] = &[
	("$", "USD"),
	("usd", "USD"),
	("dollar", "USD"),
	("dollars", "USD"),
	("¥", "CNY"),
	("￥", "CNY"),
	("cny", "CNY"),
	("rmb", "CNY"),
	("yuan", "CNY"),
	("€", "EUR"),
	("eur", "EUR"),
	("euro", "EUR"),
	("euros", "EUR"),
	("£", "GBP"),
	("gbp", "GBP"),
	("jpy", "JPY"),
	("yen", "JPY"),
	("hkd", "HKD"),
	("twd", "TWD"),
	("krw", "KRW"),
	("aud", "AUD"),
	("cad", "CAD"),
	("chf", "CHF"),
	("sgd", "SGD"),
	("nzd", "NZD"),
	("inr", "INR"),
	("rub", "RUB"),
	("brl", "BRL"),
	("mxn", "MXN"),
	("sek", "SEK"),
	("nok", "NOK"),
	("dkk", "DKK"),
	("pln", "PLN"),
	("thb", "THB"),
	("vnd", "VND"),
	("myr", "MYR"),
	("idr", "IDR"),
	("php", "PHP"),
	("aed", "AED"),
	("sar", "SAR"),
	("zar", "ZAR"),
	("czk", "CZK"),
	("huf", "HUF"),
	("ils", "ILS"),
	("ars", "ARS"),
	("clp", "CLP"),
	("cop", "COP"),
	("uah", "UAH"),
	("btc", "BTC"),
	("bitcoin", "BTC"),
	("eth", "ETH"),
	("ethereum", "ETH"),
	("sol", "SOL"),
	("usdc", "USDC"),
	("usdt", "USDT"),
	("xau", "XAU"),
	("xag", "XAG"),
];

/// Extensible unit lookup registry covering physical units and currencies.
#[derive(Debug, Default, Clone)]
pub struct UnitRegistry {
	custom: Vec<UnitDef>,
}

impl UnitRegistry {
	/// Creates a registry populated with all built-in units, prefixes, and currencies.
	pub fn builtin() -> Self {
		Self { custom: Vec::new() }
	}

	/// Registers an additional custom physical unit definition (checked before built-ins).
	pub fn register(&mut self, unit: UnitDef) {
		self.custom.push(unit);
	}

	/// Returns `true` when `ident` resolves to any known physical or currency unit.
	pub fn is_unit(&self, ident: &str) -> bool {
		self.lookup(ident).is_some()
	}

	/// Returns `true` when `ident` resolves to a built-in unit or any currency
	/// code present in `rates`.
	pub fn is_unit_with_rates(&self, ident: &str, rates: Option<&ExchangeRates>) -> bool {
		self.lookup_with_rates(ident, rates).is_some()
	}

	/// Resolves an identifier token to a [`ResolvedUnit`] without dynamic exchange-rate codes.
	pub fn lookup(&self, ident: &str) -> Option<ResolvedUnit> {
		self.lookup_with_rates(ident, None)
	}

	/// Resolves an identifier token to a [`ResolvedUnit`], checking custom units,
	/// exact physical units, `(prefix, physical_symbol)` combinations, built-in
	/// currency aliases, and finally any 3-5 letter code loaded in `rates`.
	pub fn lookup_with_rates(
		&self,
		ident: &str,
		rates: Option<&ExchangeRates>,
	) -> Option<ResolvedUnit> {
		if let Some(custom) = self.custom.iter().find(|u| u.symbol == ident) {
			return Some(ResolvedUnit::Fixed(custom.clone()));
		}

		// 1. Exact unprefixed physical match first so names like `min` or `mi`
		// are never split into a prefix plus a shorter symbol.
		for spec in BUILTIN_UNITS {
			if spec.names.contains(&ident) {
				return Some(ResolvedUnit::Fixed(UnitDef {
					symbol: spec.symbol.to_owned(),
					dimension: spec.dimension,
					to_base: spec.to_base,
				}));
			}
		}

		// 2. Prefix + short physical symbol match (restricted to short aliases up
		// to 4 ASCII bytes so prefixes combine with `B`, `b`, `bps`, `m`, `s`, `Hz`, etc.).
		for spec in BUILTIN_UNITS {
			let prefix_tables: &[&[(&str, f64)]] = match spec.prefixes {
				PrefixPolicy::None => &[],
				PrefixPolicy::SiAll => &[SI_ALL_PREFIXES],
				PrefixPolicy::SiLarge => &[SI_LARGE_PREFIXES],
				PrefixPolicy::SiLargeAndIec => &[IEC_PREFIXES, SI_LARGE_PREFIXES],
			};
			for table in prefix_tables {
				for &(prefix, factor) in *table {
					let Some(rest) = ident.strip_prefix(prefix) else {
						continue;
					};
					if rest.len() <= 4 && spec.names.contains(&rest) {
						let display_prefix = if prefix == "u" { "µ" } else { prefix };
						let display_base = match rest {
							"b" => "b",
							"B" => "B",
							_ => spec.symbol,
						};
						return Some(ResolvedUnit::Fixed(UnitDef {
							symbol: format!("{display_prefix}{display_base}"),
							dimension: spec.dimension,
							to_base: spec.to_base * factor,
						}));
					}
				}
			}
		}

		// 3. Currency symbols and case-insensitive ISO-4217 codes / aliases.
		let lower = ident.to_ascii_lowercase();
		for &(alias, code) in BUILTIN_CURRENCIES {
			if ident == alias || lower == alias {
				return Some(ResolvedUnit::Currency {
					code: code.to_owned(),
				});
			}
		}

		// 4. Any additional asset/currency code present in the loaded rate table.
		if let Some(table) = rates
			&& (3..=5).contains(&ident.len())
			&& ident.bytes().all(|b| b.is_ascii_alphabetic())
		{
			let upper = ident.to_ascii_uppercase();
			if table.rates.contains_key(&upper) {
				return Some(ResolvedUnit::Currency { code: upper });
			}
		}

		None
	}
}
