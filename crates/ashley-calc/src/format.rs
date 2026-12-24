//! Human-readable formatting for numbers and dimensional quantities.
//!
//! Strips IEEE-754 decimal noise (such as `0.1 + 0.2 = 0.30000000000000004`)
//! by rounding non-integer values to 12 significant digits and trimming
//! redundant trailing zeros, while preserving exact integers up to `1e15`.

/// Significant decimal digits preserved for general floating-point display.
const SIGNIFICANT_DIGITS: usize = 12;

/// Formats a finite `f64` cleanly without binary floating-point artifacts.
pub fn format_scalar(raw: f64) -> String {
	if !raw.is_finite() {
		return if raw.is_nan() {
			"NaN".into()
		} else if raw.is_sign_negative() {
			"-∞".into()
		} else {
			"∞".into()
		};
	}

	let value = if raw == 0.0 { 0.0 } else { raw };
	if value == 0.0 {
		return "0".into();
	}

	let abs = value.abs();

	// Render exact integers directly when comfortably inside f64's exact integer range.
	if abs < 1e15 && value.fract() == 0.0 {
		return format!("{value:.0}");
	}

	// Format in scientific notation with fixed precision, then expand back to
	// plain decimal when in the comfortable human-readable magnitude band.
	let sci = format!("{:.prec$e}", value, prec = SIGNIFICANT_DIGITS - 1);
	let (mantissa, exp_str) = sci.split_once('e').expect("scientific format contains 'e'");
	let exp: i32 = exp_str.parse().expect("valid exponent");

	if (-6..15).contains(&exp) {
		expand_decimal(mantissa, exp)
	} else {
		let trimmed = trim_decimal_zeros(mantissa);
		format!("{trimmed}e{exp}")
	}
}

fn expand_decimal(mantissa: &str, exp: i32) -> String {
	let (negative, unsigned) = match mantissa.strip_prefix('-') {
		Some(rest) => (true, rest),
		None => (false, mantissa),
	};
	let digits: String = unsigned.chars().filter(|&c| c != '.').collect();
	let digits_trimmed = digits.trim_end_matches('0');
	let digits_trimmed = if digits_trimmed.is_empty() {
		"0"
	} else {
		digits_trimmed
	};

	let sign = if negative { "-" } else { "" };
	let int_digits = exp + 1;

	if int_digits <= 0 {
		let zeros = "0".repeat((-int_digits) as usize);
		format!("{sign}0.{zeros}{digits_trimmed}")
	} else if (int_digits as usize) >= digits_trimmed.len() {
		let zeros = "0".repeat(int_digits as usize - digits_trimmed.len());
		format!("{sign}{digits_trimmed}{zeros}")
	} else {
		let split = int_digits as usize;
		format!(
			"{sign}{}.{}",
			&digits_trimmed[..split],
			&digits_trimmed[split..]
		)
	}
}

fn trim_decimal_zeros(s: &str) -> &str {
	if !s.contains('.') {
		return s;
	}
	s.trim_end_matches('0').trim_end_matches('.')
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn formats_clean_decimals_and_integers() {
		assert_eq!(format_scalar(0.0), "0");
		assert_eq!(format_scalar(-0.0), "0");
		assert_eq!(format_scalar(0.1 + 0.2), "0.3");
		assert_eq!(format_scalar(838.8608), "838.8608");
		assert_eq!(format_scalar(1_307_674_368_000.0), "1307674368000");
		assert_eq!(format_scalar(1e-8), "1e-8");
		assert_eq!(format_scalar(1e16), "1e16");
	}
}
