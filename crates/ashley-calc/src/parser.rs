//! Whitespace-sensitive Pratt parser for mathematical and dimensional expressions.
//!
//! Binding power hierarchy (lowest to highest):
//!
//! | Construct | Binding power | Example |
//! | - | - | - |
//! | Conversion (`in` / `to` / `as`) | `(5, 6)` | `5000 MiB / 50 Mbps in min` |
//! | Addition / subtraction (`+`, `-`) | `(10, 11)` | `1 + 2 * 3` |
//! | Spaced `*` / `/` and spaced implicit mul | `(20, 21)` | `sin 2 pi` -> `sin(2) * pi` |
//! | Prefix unary `+` / `-` | `r_bp = 30` | `-2^2` -> `-(2^2)` |
//! | Prefix function operator (`sin`, `ln`, ...) | `r_bp = 35` | `sin 2pi` -> `sin(2 * pi)` |
//! | Tight `*` / `/` (no surrounding spaces) | `(38, 39)` | `sin pi/2`, `5000 MiB / 50 MiB/s` |
//! | Tight implicit multiplication (no space) | `(42, 43)` | `2pi`, `1/2pi`, `$100` |
//! | Unit attachment (spaced or tight) | `(45, 46)` | `5000 MiB / 50 Mbps`, `sin 90 deg` |
//! | Exponentiation (`^`, `**`, right-assoc) | `(51, 50)` | `2^3^2`, `2 m^2` |
//! | Postfix factorial (`!`) | `l_bp = 60` | `2^3!`, `-3!`, `sin 3!` |

use crate::CalcError;
use crate::context::ExchangeRates;
use crate::lexer::{Token, TokenKind};
use crate::units::UnitRegistry;

const BP_CONVERSION: (u8, u8) = (5, 6);
const BP_ADD: (u8, u8) = (10, 11);
const BP_MUL_SPACED: (u8, u8) = (20, 21);
const BP_PREFIX_UNARY: u8 = 30;
const BP_PREFIX_FUNC: u8 = 35;
const BP_MUL_TIGHT: (u8, u8) = (38, 39);
const BP_IMPLICIT_TIGHT: (u8, u8) = (42, 43);
const BP_UNIT_ATTACH: (u8, u8) = (45, 46);
const BP_POW: (u8, u8) = (51, 50);
const BP_POSTFIX: u8 = 60;

/// Built-in mathematical constants recognized by the parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstantKind {
	/// Archimedes' constant `π`.
	Pi,
	/// Circle constant `τ = 2π`.
	Tau,
	/// Euler's number `e`.
	E,
}

/// Prefix unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
	/// Unary `+`.
	Plus,
	/// Unary `-`.
	Minus,
}

/// Postfix operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostfixOp {
	/// Factorial `!`.
	Factorial,
}

/// Binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
	/// Addition `+`.
	Add,
	/// Subtraction `-`.
	Sub,
	/// Multiplication `*` (explicit or implicit).
	Mul,
	/// Division `/`.
	Div,
	/// Exponentiation `^` / `**`.
	Pow,
}

/// Abstract syntax tree node.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
	/// Literal numeric value.
	Number(f64),
	/// Named mathematical constant (`pi`, `π`, `tau`, `τ`, `e`).
	Constant {
		/// Which constant was referenced.
		kind: ConstantKind,
		/// Source spelling (for classifying bare ASCII vs symbol input).
		raw: String,
	},
	/// Unit identifier resolved during evaluation via [`UnitRegistry`].
	Unit(String),
	/// Prefix unary operation.
	Unary {
		/// Operator kind.
		op: UnaryOp,
		/// Inner operand.
		expr: Box<Expr>,
	},
	/// Postfix unary operation.
	Postfix {
		/// Operator kind.
		op: PostfixOp,
		/// Inner operand.
		expr: Box<Expr>,
	},
	/// Binary arithmetic operation.
	Binary {
		/// Operator kind.
		op: BinaryOp,
		/// Left operand.
		lhs: Box<Expr>,
		/// Right operand.
		rhs: Box<Expr>,
	},
	/// Function invocation (`sin(x)`, `sin x`, `log(2, 8)`).
	Call {
		/// Canonical lowercase function name.
		name: String,
		/// Evaluated argument expressions.
		args: Vec<Expr>,
	},
	/// Explicit unit conversion (`<expr> in <target>` / `<expr> to <target>`).
	Convert {
		/// Expression being converted.
		expr: Box<Expr>,
		/// Target unit expression.
		target: Box<Expr>,
	},
}

/// Classification of whether an expression is trivial on its own.
///
/// Used by launcher integrations to avoid hijacking ordinary application
/// searches like `"2025"`, `"e"`, or `"min"` while still allowing
/// [`crate::Engine::eval`] to evaluate any valid expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputTriviality {
	/// Contains an actual computation, function call, unit expression, or non-ASCII math symbol.
	NonTrivial,
	/// Bare number literal (for example, `42` or `-5`).
	BareNumber,
	/// Bare single-letter ASCII constant (for example, `e`).
	BareSingleLetterConstant,
	/// Bare multi-letter ASCII constant (for example, `pi`, `tau`).
	BareWordConstant,
	/// Bare unit name with no numeric magnitude (for example, `min`, `km`, `usd`).
	BareUnit,
}

/// Parsed expression bundled with its triviality classification.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedExpr {
	/// Root AST node.
	pub expr: Expr,
	/// Whether this input is trivial in an inline launcher search bar.
	pub triviality: InputTriviality,
}

/// Parses a token slice into a [`ParsedExpr`].
pub fn parse(
	tokens: &[Token],
	units: &UnitRegistry,
	rates: Option<&ExchangeRates>,
) -> Result<ParsedExpr, CalcError> {
	if tokens.is_empty() {
		return Err(CalcError::EmptyInput);
	}
	let mut parser = Parser {
		tokens,
		pos: 0,
		units,
		rates,
	};
	let expr = parser.parse_expr(0)?;
	if let Some(extra) = parser.peek() {
		return Err(CalcError::UnexpectedToken {
			offset: extra.span.start,
		});
	}
	let triviality = classify_triviality(&expr);
	Ok(ParsedExpr { expr, triviality })
}

fn classify_triviality(expr: &Expr) -> InputTriviality {
	match expr {
		Expr::Number(_) => InputTriviality::BareNumber,
		Expr::Unary {
			op: UnaryOp::Plus | UnaryOp::Minus,
			expr: inner,
		} if matches!(inner.as_ref(), Expr::Number(_)) => InputTriviality::BareNumber,
		Expr::Constant { raw, .. } => {
			if raw.is_ascii() {
				if raw.len() == 1 {
					InputTriviality::BareSingleLetterConstant
				} else {
					InputTriviality::BareWordConstant
				}
			} else {
				// Non-ASCII symbols like `π` or `τ` are explicit math intent.
				InputTriviality::NonTrivial
			}
		}
		Expr::Unit(_) => InputTriviality::BareUnit,
		_ => InputTriviality::NonTrivial,
	}
}

struct Parser<'a> {
	tokens: &'a [Token],
	pos: usize,
	units: &'a UnitRegistry,
	rates: Option<&'a ExchangeRates>,
}

impl<'a> Parser<'a> {
	fn peek(&self) -> Option<&'a Token> {
		self.tokens.get(self.pos)
	}

	fn peek_at(&self, offset: usize) -> Option<&'a Token> {
		self.tokens.get(self.pos + offset)
	}

	fn advance(&mut self) -> Option<&'a Token> {
		let tok = self.tokens.get(self.pos)?;
		self.pos += 1;
		Some(tok)
	}

	fn parse_expr(&mut self, min_bp: u8) -> Result<Expr, CalcError> {
		let mut lhs = self.parse_nud()?;

		while let Some(cur) = self.peek() {
			// Postfix factorial has the highest binding power.
			if matches!(cur.kind, TokenKind::Bang) {
				if BP_POSTFIX < min_bp {
					break;
				}
				self.advance();
				lhs = Expr::Postfix {
					op: PostfixOp::Factorial,
					expr: Box::new(lhs),
				};
				continue;
			}

			// Explicit binary operators.
			if let Some((op, l_bp, r_bp)) = self.infix_operator() {
				if l_bp < min_bp {
					break;
				}
				self.advance();
				let rhs = self.parse_expr(r_bp)?;
				lhs = Expr::Binary {
					op,
					lhs: Box::new(lhs),
					rhs: Box::new(rhs),
				};
				continue;
			}

			// Explicit unit conversion (`in`, `to`, `as`).
			if self.is_conversion_keyword_at(self.pos) {
				let (l_bp, r_bp) = BP_CONVERSION;
				if l_bp < min_bp {
					break;
				}
				self.advance();
				let target = self.parse_expr(r_bp)?;
				lhs = Expr::Convert {
					expr: Box::new(lhs),
					target: Box::new(target),
				};
				continue;
			}

			// Implicit multiplication / unit attachment.
			if self.can_start_operand_at(self.pos) {
				let (l_bp, r_bp) = if self.is_unit_attachment_at(self.pos) {
					BP_UNIT_ATTACH
				} else if !cur.preceded_by_space {
					BP_IMPLICIT_TIGHT
				} else {
					BP_MUL_SPACED
				};
				if l_bp < min_bp {
					break;
				}
				let rhs = self.parse_expr(r_bp)?;
				lhs = Expr::Binary {
					op: BinaryOp::Mul,
					lhs: Box::new(lhs),
					rhs: Box::new(rhs),
				};
				continue;
			}

			break;
		}

		Ok(lhs)
	}

	fn parse_nud(&mut self) -> Result<Expr, CalcError> {
		let tok = self.advance().ok_or(CalcError::UnexpectedEndOfInput)?;
		match &tok.kind {
			TokenKind::Number(n) => Ok(Expr::Number(*n)),
			TokenKind::Plus => {
				let expr = self.parse_expr(BP_PREFIX_UNARY)?;
				Ok(Expr::Unary {
					op: UnaryOp::Plus,
					expr: Box::new(expr),
				})
			}
			TokenKind::Minus => {
				let expr = self.parse_expr(BP_PREFIX_UNARY)?;
				Ok(Expr::Unary {
					op: UnaryOp::Minus,
					expr: Box::new(expr),
				})
			}
			TokenKind::LParen => {
				let inner = self.parse_expr(0)?;
				match self.advance() {
					Some(Token {
						kind: TokenKind::RParen,
						..
					}) => Ok(inner),
					Some(other) => Err(CalcError::UnexpectedToken {
						offset: other.span.start,
					}),
					None => Err(CalcError::UnclosedParen),
				}
			}
			TokenKind::Ident(name) => self.parse_ident_nud(name),
			_ => Err(CalcError::UnexpectedToken {
				offset: tok.span.start,
			}),
		}
	}

	fn parse_ident_nud(&mut self, name: &str) -> Result<Expr, CalcError> {
		let lower = name.to_ascii_lowercase();

		// 1. Function call: parenthesized (`fn(...)`) when immediately followed by `(`.
		if is_known_function(&lower)
			&& let Some(next) = self.peek()
			&& matches!(next.kind, TokenKind::LParen)
			&& !next.preceded_by_space
		{
			let args = self.parse_call_args()?;
			return Ok(Expr::Call { name: lower, args });
		}

		// 2. Prefix function operator (`sin pi`, `sin 2pi`, `ln e`, `sec pi`).
		// For `sec` (which doubles as the unit "second"), only interpret as a prefix
		// function when an operand follows (so `10 m/sec` and `100 ms in sec` resolve
		// to the time unit).
		if is_prefix_function(&lower) && (lower != "sec" || self.can_start_operand_at(self.pos)) {
			let arg = self.parse_expr(BP_PREFIX_FUNC)?;
			return Ok(Expr::Call {
				name: lower,
				args: vec![arg],
			});
		}

		// 3. Mathematical constants.
		if let Some(kind) = lookup_constant(name) {
			return Ok(Expr::Constant {
				kind,
				raw: name.to_owned(),
			});
		}

		// 4. Units (physical or currency).
		if self.units.is_unit_with_rates(name, self.rates) {
			return Ok(Expr::Unit(name.to_owned()));
		}

		Err(CalcError::UnknownIdentifier(name.to_owned()))
	}

	fn parse_call_args(&mut self) -> Result<Vec<Expr>, CalcError> {
		// Consume `(`.
		let open = self.advance().ok_or(CalcError::UnexpectedEndOfInput)?;
		debug_assert!(matches!(open.kind, TokenKind::LParen));

		if let Some(Token {
			kind: TokenKind::RParen,
			..
		}) = self.peek()
		{
			self.advance();
			return Ok(Vec::new());
		}

		let mut args = Vec::new();
		loop {
			args.push(self.parse_expr(0)?);
			match self.advance() {
				Some(Token {
					kind: TokenKind::Comma,
					..
				}) => continue,
				Some(Token {
					kind: TokenKind::RParen,
					..
				}) => break,
				Some(other) => {
					return Err(CalcError::UnexpectedToken {
						offset: other.span.start,
					});
				}
				None => return Err(CalcError::UnclosedParen),
			}
		}
		Ok(args)
	}

	fn infix_operator(&self) -> Option<(BinaryOp, u8, u8)> {
		let cur = self.peek()?;
		let next = self.peek_at(1);
		let is_tight = !cur.preceded_by_space && next.is_some_and(|n| !n.preceded_by_space);

		match cur.kind {
			TokenKind::Plus => Some((BinaryOp::Add, BP_ADD.0, BP_ADD.1)),
			TokenKind::Minus => Some((BinaryOp::Sub, BP_ADD.0, BP_ADD.1)),
			TokenKind::Star => {
				let (l, r) = if is_tight {
					BP_MUL_TIGHT
				} else {
					BP_MUL_SPACED
				};
				Some((BinaryOp::Mul, l, r))
			}
			TokenKind::Slash => {
				let (l, r) = if is_tight {
					BP_MUL_TIGHT
				} else {
					BP_MUL_SPACED
				};
				Some((BinaryOp::Div, l, r))
			}
			TokenKind::Caret => Some((BinaryOp::Pow, BP_POW.0, BP_POW.1)),
			_ => None,
		}
	}

	fn is_conversion_keyword_at(&self, index: usize) -> bool {
		let Some(Token {
			kind: TokenKind::Ident(name),
			..
		}) = self.tokens.get(index)
		else {
			return false;
		};
		if name.eq_ignore_ascii_case("to") || name.eq_ignore_ascii_case("as") {
			return true;
		}
		if name.eq_ignore_ascii_case("in") {
			// Treat `in` as conversion when followed by a target unit/expression
			// (e.g. `10 ft in m`, `1 usd in rmb`), and as unit `inch` when followed
			// by EOF, an operator, `)`, `,`, or another conversion keyword (`10 in to cm`).
			let Some(next) = self.tokens.get(index + 1) else {
				return false;
			};
			if let TokenKind::Ident(next_name) = &next.kind
				&& (next_name.eq_ignore_ascii_case("to")
					|| next_name.eq_ignore_ascii_case("as")
					|| next_name.eq_ignore_ascii_case("in"))
			{
				return false;
			}
			return matches!(
				next.kind,
				TokenKind::Ident(_) | TokenKind::LParen | TokenKind::Number(_)
			);
		}
		false
	}

	fn can_start_operand_at(&self, index: usize) -> bool {
		let Some(tok) = self.tokens.get(index) else {
			return false;
		};
		if self.is_conversion_keyword_at(index) {
			return false;
		}
		matches!(
			tok.kind,
			TokenKind::Number(_) | TokenKind::Ident(_) | TokenKind::LParen
		)
	}

	fn is_unit_attachment_at(&self, index: usize) -> bool {
		let Some(Token {
			kind: TokenKind::Ident(name),
			..
		}) = self.tokens.get(index)
		else {
			return false;
		};
		if self.is_conversion_keyword_at(index) {
			return false;
		}
		let lower = name.to_ascii_lowercase();
		// Parenthesized function calls (`2 sin(x)`, `2 min(3, 5)`, `2 sec(0)`) are
		// not unit attachments.
		if is_known_function(&lower)
			&& let Some(next) = self.tokens.get(index + 1)
			&& matches!(next.kind, TokenKind::LParen)
			&& !next.preceded_by_space
		{
			return false;
		}
		// Non-`sec` prefix functions (`2 sin pi`) are function applications, not units.
		if is_prefix_function(&lower) && lower != "sec" {
			return false;
		}
		// Constants (`2 pi`, `sin 2 pi`) follow normal tight-vs-spaced multiplication rules.
		if lookup_constant(name).is_some() {
			return false;
		}
		self.units.is_unit_with_rates(name, self.rates)
	}
}

/// Maps an identifier to a built-in constant if it matches.
pub fn lookup_constant(name: &str) -> Option<ConstantKind> {
	match name {
		"π" | "pi" | "PI" | "Pi" => Some(ConstantKind::Pi),
		"τ" | "tau" | "TAU" | "Tau" => Some(ConstantKind::Tau),
		"e" => Some(ConstantKind::E),
		_ => None,
	}
}

/// Returns `true` when `lower` is any registered built-in function name.
pub fn is_known_function(lower: &str) -> bool {
	is_prefix_function(lower)
		|| matches!(
			lower,
			"pow"
				| "min"
				| "max"
				| "atan2"
				| "hypot"
				| "mod"
				| "gcd"
				| "lcm"
				| "ncr"
				| "choose"
				| "npr"
				| "factorial"
		)
}

/// Returns `true` when `lower` can be invoked as a prefix operator without parentheses.
pub fn is_prefix_function(lower: &str) -> bool {
	matches!(
		lower,
		"sin"
			| "cos"
			| "tan"
			| "csc"
			| "sec"
			| "cot"
			| "asin"
			| "acos"
			| "atan"
			| "arcsin"
			| "arccos"
			| "arctan"
			| "sinh"
			| "cosh"
			| "tanh"
			| "asinh"
			| "acosh"
			| "atanh"
			| "exp"
			| "ln"
			| "log"
			| "log2"
			| "log10"
			| "sqrt"
			| "cbrt"
			| "abs"
			| "floor"
			| "ceil"
			| "round"
			| "trunc"
			| "sign"
	)
}
