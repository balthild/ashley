//! Whitespace-preserving tokenizer for mathematical and unit expressions.
//!
//! Instead of emitting explicit whitespace tokens into the grammar, every
//! [`Token`] records whether whitespace appeared immediately before it
//! (`preceded_by_space`). That single bit gives the Pratt parser everything it
//! needs to distinguish tight juxtaposition (`sin 2pi`, `sin pi/2`, `50 MiB/s`)
//! from spaced juxtaposition (`sin 2 pi`, `sin pi / 2`).

use std::ops::Range;

use crate::CalcError;

/// Lexical token category.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
	/// Numeric literal (integer, decimal, or scientific notation).
	Number(f64),
	/// Identifier or standalone math/unit/currency symbol (`sin`, `pi`, `π`, `MiB`, `°`, `$`).
	Ident(String),
	/// `+`
	Plus,
	/// `-` or Unicode minus `−`
	Minus,
	/// `*`, `×`, or `·`
	Star,
	/// `/` or `÷`
	Slash,
	/// `^` or `**`
	Caret,
	/// `!`
	Bang,
	/// `(`
	LParen,
	/// `)`
	RParen,
	/// `,`
	Comma,
}

/// One token with its source byte span and leading-whitespace flag.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
	/// Token classification and payload.
	pub kind: TokenKind,
	/// UTF-8 byte range in the original input string.
	pub span: Range<usize>,
	/// `true` when at least one whitespace character separated this token from the previous one.
	pub preceded_by_space: bool,
}

/// Tokenizes `input` into a sequence of [`Token`]s.
pub fn tokenize(input: &str) -> Result<Vec<Token>, CalcError> {
	let bytes = input.as_bytes();
	let mut pos = 0;
	let mut tokens = Vec::new();
	let mut had_space = false;

	while pos < bytes.len() {
		let ch = next_char(input, pos);
		if ch.is_whitespace() {
			had_space = true;
			pos += ch.len_utf8();
			continue;
		}

		let preceded_by_space = !tokens.is_empty() && had_space;
		had_space = false;
		let start = pos;

		// Numbers: digits or `.` followed by an ASCII digit.
		if ch.is_ascii_digit()
			|| (ch == '.' && pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_digit())
		{
			let (num, end) = lex_number(input, start)?;
			tokens.push(Token {
				kind: TokenKind::Number(num),
				span: start..end,
				preceded_by_space,
			});
			pos = end;
			continue;
		}

		// Operators and punctuation.
		match ch {
			'+' => {
				pos += 1;
				tokens.push(Token {
					kind: TokenKind::Plus,
					span: start..pos,
					preceded_by_space,
				});
				continue;
			}
			'-' | '−' => {
				pos += ch.len_utf8();
				tokens.push(Token {
					kind: TokenKind::Minus,
					span: start..pos,
					preceded_by_space,
				});
				continue;
			}
			'*' => {
				if pos + 1 < bytes.len() && bytes[pos + 1] == b'*' {
					pos += 2;
					tokens.push(Token {
						kind: TokenKind::Caret,
						span: start..pos,
						preceded_by_space,
					});
				} else {
					pos += 1;
					tokens.push(Token {
						kind: TokenKind::Star,
						span: start..pos,
						preceded_by_space,
					});
				}
				continue;
			}
			'×' | '·' => {
				pos += ch.len_utf8();
				tokens.push(Token {
					kind: TokenKind::Star,
					span: start..pos,
					preceded_by_space,
				});
				continue;
			}
			'/' | '÷' => {
				pos += ch.len_utf8();
				tokens.push(Token {
					kind: TokenKind::Slash,
					span: start..pos,
					preceded_by_space,
				});
				continue;
			}
			'^' => {
				pos += 1;
				tokens.push(Token {
					kind: TokenKind::Caret,
					span: start..pos,
					preceded_by_space,
				});
				continue;
			}
			'!' => {
				pos += 1;
				tokens.push(Token {
					kind: TokenKind::Bang,
					span: start..pos,
					preceded_by_space,
				});
				continue;
			}
			'(' => {
				pos += 1;
				tokens.push(Token {
					kind: TokenKind::LParen,
					span: start..pos,
					preceded_by_space,
				});
				continue;
			}
			')' => {
				pos += 1;
				tokens.push(Token {
					kind: TokenKind::RParen,
					span: start..pos,
					preceded_by_space,
				});
				continue;
			}
			',' => {
				pos += 1;
				tokens.push(Token {
					kind: TokenKind::Comma,
					span: start..pos,
					preceded_by_space,
				});
				continue;
			}
			_ => {}
		}

		// Standalone math, angle, electrical, and currency symbols.
		if is_standalone_symbol(ch) {
			pos += ch.len_utf8();
			tokens.push(Token {
				kind: TokenKind::Ident(ch.to_string()),
				span: start..pos,
				preceded_by_space,
			});
			continue;
		}

		// Alphabetic / unit / function identifiers (including `µs`, `μm`, `log2`, `log10`, `atan2`).
		if is_ident_start(ch) {
			pos += ch.len_utf8();
			while pos < bytes.len() {
				let c = next_char(input, pos);
				if is_ident_continue(c) {
					pos += c.len_utf8();
				} else {
					break;
				}
			}
			tokens.push(Token {
				kind: TokenKind::Ident(input[start..pos].to_owned()),
				span: start..pos,
				preceded_by_space,
			});
			continue;
		}

		return Err(CalcError::UnexpectedChar { ch, offset: start });
	}

	Ok(tokens)
}

fn lex_number(input: &str, start: usize) -> Result<(f64, usize), CalcError> {
	let bytes = input.as_bytes();
	let mut pos = start;
	let mut cleaned = String::new();
	let mut has_dot = false;

	while pos < bytes.len() {
		let b = bytes[pos];
		if b.is_ascii_digit() {
			cleaned.push(b as char);
			pos += 1;
		} else if b == b'_' && pos > start && pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_digit() {
			pos += 1;
		} else if b == b'.' && !has_dot {
			has_dot = true;
			cleaned.push('.');
			pos += 1;
		} else {
			break;
		}
	}

	// Only consume `e`/`E` as scientific notation when directly followed by digits
	// or `[+-]<digit>`, so `2e`, `2e^3`, `2e + 1`, and `2exp(1)` split into a
	// number followed by an identifier.
	if pos < bytes.len() && (bytes[pos] == b'e' || bytes[pos] == b'E') {
		let mut exp_pos = pos + 1;
		if exp_pos < bytes.len() && (bytes[exp_pos] == b'+' || bytes[exp_pos] == b'-') {
			exp_pos += 1;
		}
		if exp_pos < bytes.len() && bytes[exp_pos].is_ascii_digit() {
			cleaned.push('e');
			pos += 1;
			if bytes[pos] == b'+' || bytes[pos] == b'-' {
				cleaned.push(bytes[pos] as char);
				pos += 1;
			}
			while pos < bytes.len() {
				let b = bytes[pos];
				if b.is_ascii_digit() {
					cleaned.push(b as char);
					pos += 1;
				} else if b == b'_' && pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_digit() {
					pos += 1;
				} else {
					break;
				}
			}
		}
	}

	let value = cleaned
		.parse::<f64>()
		.map_err(|_| CalcError::InvalidNumber { offset: start })?;
	if !value.is_finite() {
		return Err(CalcError::Overflow);
	}
	Ok((value, pos))
}

fn next_char(input: &str, byte_offset: usize) -> char {
	input[byte_offset..]
		.chars()
		.next()
		.expect("offset within string bounds")
}

fn is_standalone_symbol(ch: char) -> bool {
	matches!(ch, 'π' | 'τ' | '°' | 'Ω' | '$' | '€' | '£' | '¥' | '￥')
}

fn is_ident_start(ch: char) -> bool {
	ch.is_ascii_alphabetic() || matches!(ch, 'µ' | 'μ')
}

fn is_ident_continue(ch: char) -> bool {
	ch.is_ascii_alphanumeric()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn tracks_leading_whitespace_precisely() {
		let spaced = tokenize("sin 2 pi").unwrap();
		assert_eq!(spaced.len(), 3);
		assert!(!spaced[0].preceded_by_space);
		assert!(spaced[1].preceded_by_space);
		assert!(spaced[2].preceded_by_space);

		let tight = tokenize("sin 2pi").unwrap();
		assert_eq!(tight.len(), 3);
		assert!(!tight[0].preceded_by_space);
		assert!(tight[1].preceded_by_space);
		assert!(!tight[2].preceded_by_space);
	}

	#[test]
	fn distinguishes_scientific_notation_from_euler_e() {
		let sci = tokenize("1.5e-3").unwrap();
		assert_eq!(sci.len(), 1);
		assert_eq!(sci[0].kind, TokenKind::Number(1.5e-3));

		let mul_e = tokenize("2e").unwrap();
		assert_eq!(mul_e.len(), 2);
		assert_eq!(mul_e[0].kind, TokenKind::Number(2.0));
		assert_eq!(mul_e[1].kind, TokenKind::Ident("e".into()));
		assert!(!mul_e[1].preceded_by_space);

		let exp_call = tokenize("2exp(1)").unwrap();
		assert_eq!(exp_call[0].kind, TokenKind::Number(2.0));
		assert_eq!(exp_call[1].kind, TokenKind::Ident("exp".into()));
	}
}
