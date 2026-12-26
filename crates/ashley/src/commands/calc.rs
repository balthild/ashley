use std::io::{self, BufRead, BufWriter, IsTerminal, Write};

use ashley_calc::{AngleUnit, CalcError, Engine, EvalContext, EvalResult, ExternalDataKind};

use crate::cli::CalcArgs;

pub(crate) fn run(args: CalcArgs) -> Result<(), String> {
	let engine = Engine::new();
	let ctx = EvalContext {
		angle_unit: if args.degrees {
			AngleUnit::Degrees
		} else {
			AngleUnit::Radians
		},
		..EvalContext::default()
	};

	if !args.expression.is_empty() {
		let expr = args.expression.join(" ");
		let result = eval_line(&engine, &ctx, &expr)?;
		let stdout = io::stdout();
		let mut out = stdout.lock();
		return write_line(&mut out, format_output(&result, args.number_only));
	}

	let stdin = io::stdin();
	let stdout = io::stdout();
	let stderr = io::stderr();
	let is_tty = stdin.is_terminal();

	let mut reader = stdin.lock();
	let mut out = BufWriter::new(stdout.lock());
	let mut err_out = stderr.lock();
	run_stream(
		&engine,
		&ctx,
		args.number_only,
		is_tty,
		&mut reader,
		&mut out,
		&mut err_out,
	)
}

fn eval_line(engine: &Engine, ctx: &EvalContext, input: &str) -> Result<EvalResult, String> {
	engine
		.eval_with_context(input, ctx)
		.map_err(|err| match err {
			CalcError::MissingExternalData(ExternalDataKind::ExchangeRates) => {
				"currency exchange rates are not loaded in CLI mode yet".to_owned()
			}
			other => other.to_string(),
		})
}

fn format_output(result: &EvalResult, number_only: bool) -> &str {
	if number_only {
		&result.numeric_text
	} else {
		&result.formatted
	}
}

fn run_stream<R: BufRead, W: Write, E: Write>(
	engine: &Engine,
	ctx: &EvalContext,
	number_only: bool,
	interactive: bool,
	reader: &mut R,
	out: &mut W,
	err_out: &mut E,
) -> Result<(), String> {
	let mut line = String::new();
	let mut had_error = false;

	loop {
		if interactive && let Err(err) = write!(out, "> ").and_then(|()| out.flush()) {
			return handle_io_error(err);
		}

		line.clear();
		let read = reader.read_line(&mut line).map_err(|err| err.to_string())?;
		if read == 0 {
			break;
		}

		let trimmed = line.trim();
		if trimmed.is_empty() {
			continue;
		}
		if interactive && matches!(trimmed, "exit" | "quit") {
			break;
		}

		match eval_line(engine, ctx, trimmed) {
			Ok(result) => {
				write_line(out, format_output(&result, number_only))?;
				if interactive && let Err(err) = out.flush() {
					return handle_io_error(err);
				}
			}
			Err(message) => {
				let _ = writeln!(err_out, "error: {message}");
				if !interactive {
					had_error = true;
				}
			}
		}
	}

	if let Err(err) = out.flush() {
		return handle_io_error(err);
	}

	if had_error {
		Err("one or more expressions failed to evaluate".to_owned())
	} else {
		Ok(())
	}
}

fn write_line<W: Write>(out: &mut W, text: &str) -> Result<(), String> {
	match writeln!(out, "{text}") {
		Ok(()) => Ok(()),
		Err(err) => handle_io_error(err),
	}
}

fn handle_io_error(err: io::Error) -> Result<(), String> {
	if err.kind() == io::ErrorKind::BrokenPipe {
		Ok(())
	} else {
		Err(err.to_string())
	}
}

#[cfg(test)]
mod tests {
	use std::io::Cursor;

	use super::*;

	#[test]
	fn evaluates_dimensional_and_whitespace_sensitive_expressions() {
		let engine = Engine::new();
		let ctx = EvalContext::default();

		let transfer = eval_line(&engine, &ctx, "5000 MiB / 50 Mbps").unwrap();
		assert_eq!(format_output(&transfer, false), "838.8608 s");
		assert_eq!(format_output(&transfer, true), "838.8608");

		let tight = eval_line(&engine, &ctx, "sin 2pi").unwrap();
		assert_eq!(format_output(&tight, false), "0");
	}

	#[test]
	fn respects_degree_mode_option() {
		let engine = Engine::new();
		let ctx = EvalContext {
			angle_unit: AngleUnit::Degrees,
			..EvalContext::default()
		};
		let result = eval_line(&engine, &ctx, "sin 90").unwrap();
		assert_eq!(format_output(&result, false), "1");
	}

	#[test]
	fn evaluates_piped_lines_and_skips_blank_lines() {
		let engine = Engine::new();
		let ctx = EvalContext::default();
		let mut input = Cursor::new(b"\n1 + 2 * 3\n\n100 km/h in m/s\n");
		let mut out = Vec::new();
		let mut err = Vec::new();

		run_stream(&engine, &ctx, true, false, &mut input, &mut out, &mut err).unwrap();
		assert!(err.is_empty());
		assert_eq!(String::from_utf8(out).unwrap(), "7\n27.7777777778\n");
	}

	#[test]
	fn repl_recovers_from_errors_and_exits_on_quit() {
		let engine = Engine::new();
		let ctx = EvalContext::default();
		let mut input = Cursor::new(b"1 / 0\n2 + 3\nquit\n99\n");
		let mut out = Vec::new();
		let mut err = Vec::new();

		run_stream(&engine, &ctx, false, true, &mut input, &mut out, &mut err).unwrap();
		assert!(String::from_utf8(err).unwrap().contains("division by zero"));
		assert_eq!(String::from_utf8(out).unwrap(), "> > 5\n> ");
	}
}
