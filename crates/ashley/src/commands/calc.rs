use std::io::{self, BufRead, BufWriter, IsTerminal, Write};
use std::path::PathBuf;

use ashley_calc::{
	AngleUnit, CalcError, Engine, EvalContext, EvalResult, ExchangeRates, ExternalDataKind,
};

use crate::cli::CalcArgs;
use crate::exchange_rates;

struct CalcSession<F> {
	engine: Engine,
	ctx: EvalContext,
	cache_path: Option<PathBuf>,
	offline: bool,
	refresh_attempted: bool,
	fetch_rates: F,
}

impl<F> CalcSession<F>
where
	F: FnMut(u64) -> Result<ExchangeRates, String>,
{
	fn new(
		angle_unit: AngleUnit,
		now_secs: u64,
		cache_path: Option<PathBuf>,
		offline: bool,
		fetch_rates: F,
	) -> Self {
		let cached_rates = cache_path.as_deref().and_then(exchange_rates::load_cached);
		Self {
			engine: Engine::new(),
			ctx: EvalContext {
				angle_unit,
				exchange_rates: cached_rates,
				now_secs,
			},
			cache_path,
			offline,
			refresh_attempted: false,
			fetch_rates,
		}
	}

	fn refresh_rates(&mut self) -> Result<&ExchangeRates, String> {
		self.refresh_attempted = true;
		let rates = (self.fetch_rates)(self.ctx.now_secs)?;
		if let Some(path) = self.cache_path.as_deref() {
			let _ = exchange_rates::save_cached(path, &rates);
		}
		self.ctx.exchange_rates = Some(rates);
		Ok(
			self
				.ctx
				.exchange_rates
				.as_ref()
				.expect("exchange rates just populated"),
		)
	}

	fn eval<E: Write>(&mut self, input: &str, err_out: &mut E) -> Result<EvalResult, String> {
		match self.engine.eval_with_context(input, &self.ctx) {
			Ok(result) => {
				if !self.offline
					&& !self.refresh_attempted
					&& result
						.needs_refresh
						.contains(&ExternalDataKind::ExchangeRates)
				{
					match self.refresh_rates() {
						Ok(_) => {
							return self
								.engine
								.eval_with_context(input, &self.ctx)
								.map_err(|err| err.to_string());
						}
						Err(err) => {
							let _ = writeln!(
								err_out,
								"warning: failed to refresh exchange rates, using cached rates ({err})"
							);
						}
					}
				}
				Ok(result)
			}
			Err(CalcError::MissingExternalData(ExternalDataKind::ExchangeRates)) => {
				if self.offline {
					return Err(
						"currency exchange rates are not cached locally (re-run without --offline to fetch)"
							.to_owned(),
					);
				}
				if !self.refresh_attempted {
					self.refresh_rates()?;
					return self
						.engine
						.eval_with_context(input, &self.ctx)
						.map_err(|err| err.to_string());
				}
				Err("currency exchange rates are unavailable".to_owned())
			}
			Err(other) => Err(other.to_string()),
		}
	}
}

pub(crate) fn run(args: CalcArgs) -> Result<(), String> {
	let angle_unit = if args.degrees {
		AngleUnit::Degrees
	} else {
		AngleUnit::Radians
	};
	let now_secs = exchange_rates::now_unix_secs();
	let cache_path = exchange_rates::default_cache_path();

	let mut session = CalcSession::new(
		angle_unit,
		now_secs,
		cache_path,
		args.offline,
		exchange_rates::fetch_latest,
	);

	let stdout = io::stdout();
	let stderr = io::stderr();

	if args.refresh_rates {
		let rates = session.refresh_rates()?;
		if args.expression.is_empty() {
			let mut out = stdout.lock();
			return write_line(
				&mut out,
				&format!(
					"Updated {} exchange rates (base {})",
					rates.rates.len(),
					rates.base
				),
			);
		}
	}

	if !args.expression.is_empty() {
		let expr = args.expression.join(" ");
		let mut err_out = stderr.lock();
		let result = session.eval(&expr, &mut err_out)?;
		let mut out = stdout.lock();
		return write_line(&mut out, format_output(&result, args.number_only));
	}

	let stdin = io::stdin();
	let is_tty = stdin.is_terminal();

	let mut reader = stdin.lock();
	let mut out = BufWriter::new(stdout.lock());
	let mut err_out = stderr.lock();
	run_stream(
		&mut session,
		args.number_only,
		is_tty,
		&mut reader,
		&mut out,
		&mut err_out,
	)
}

fn format_output(result: &EvalResult, number_only: bool) -> &str {
	if number_only {
		&result.numeric_text
	} else {
		&result.formatted
	}
}

fn run_stream<F, R, W, E>(
	session: &mut CalcSession<F>,
	number_only: bool,
	interactive: bool,
	reader: &mut R,
	out: &mut W,
	err_out: &mut E,
) -> Result<(), String>
where
	F: FnMut(u64) -> Result<ExchangeRates, String>,
	R: BufRead,
	W: Write,
	E: Write,
{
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

		match session.eval(trimmed, err_out) {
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
	use std::fs;
	use std::io::Cursor;
	use std::sync::atomic::{AtomicU64, Ordering};

	use ashley_calc::DEFAULT_EXCHANGE_RATE_TTL_SECS;

	use super::*;

	static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

	fn unique_cache_path(name: &str) -> PathBuf {
		let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
		let dir = std::env::temp_dir().join(format!(
			"ashley-calc-cmd-{name}-{}-{seq}",
			std::process::id()
		));
		fs::create_dir_all(&dir).unwrap();
		dir.join("exchange_rates.json")
	}

	fn offline_session(
		angle_unit: AngleUnit,
	) -> CalcSession<fn(u64) -> Result<ExchangeRates, String>> {
		CalcSession::new(angle_unit, 1_700_000_000, None, true, |_| {
			Err("network disabled in test".to_owned())
		})
	}

	#[test]
	fn evaluates_dimensional_and_whitespace_sensitive_expressions() {
		let mut session = offline_session(AngleUnit::Radians);
		let mut err = Vec::new();

		let transfer = session.eval("5000 MiB / 50 Mbps", &mut err).unwrap();
		assert_eq!(format_output(&transfer, false), "838.8608 s");
		assert_eq!(format_output(&transfer, true), "838.8608");

		let tight = session.eval("sin 2pi", &mut err).unwrap();
		assert_eq!(format_output(&tight, false), "0");
	}

	#[test]
	fn respects_degree_mode_option() {
		let mut session = offline_session(AngleUnit::Degrees);
		let mut err = Vec::new();
		let result = session.eval("sin 90", &mut err).unwrap();
		assert_eq!(format_output(&result, false), "1");
	}

	#[test]
	fn evaluates_piped_lines_and_skips_blank_lines() {
		let mut session = offline_session(AngleUnit::Radians);
		let mut input = Cursor::new(b"\n1 + 2 * 3\n\n100 km/h in m/s\n");
		let mut out = Vec::new();
		let mut err = Vec::new();

		run_stream(&mut session, true, false, &mut input, &mut out, &mut err).unwrap();
		assert!(err.is_empty());
		assert_eq!(String::from_utf8(out).unwrap(), "7\n27.7777777778\n");
	}

	#[test]
	fn repl_recovers_from_errors_and_exits_on_quit() {
		let mut session = offline_session(AngleUnit::Radians);
		let mut input = Cursor::new(b"1 / 0\n2 + 3\nquit\n99\n");
		let mut out = Vec::new();
		let mut err = Vec::new();

		run_stream(&mut session, false, true, &mut input, &mut out, &mut err).unwrap();
		assert!(String::from_utf8(err).unwrap().contains("division by zero"));
		assert_eq!(String::from_utf8(out).unwrap(), "> > 5\n> ");
	}

	#[test]
	fn fetches_caches_and_reuses_shared_exchange_rates() {
		let cache_path = unique_cache_path("fetch-cache");
		let fetch_calls = std::cell::Cell::new(0usize);
		let now = 1_700_000_000;

		let mut session = CalcSession::new(
			AngleUnit::Radians,
			now,
			Some(cache_path.clone()),
			false,
			|ts| {
				fetch_calls.set(fetch_calls.get() + 1);
				Ok(ExchangeRates::new("USD", [("CNY".to_owned(), 7.0)], ts))
			},
		);
		let mut err = Vec::new();

		// Non-currency math never triggers network fetches.
		assert_eq!(session.eval("2 + 2", &mut err).unwrap().formatted, "4");
		assert_eq!(fetch_calls.get(), 0);

		// First currency expression fetches once and writes to shared cache.
		let res = session.eval("10 usd in cny", &mut err).unwrap();
		assert_eq!(res.formatted, "70 CNY");
		assert_eq!(fetch_calls.get(), 1);
		assert!(cache_path.exists());

		// A fresh offline session reads the shared cache without network access.
		let mut offline = CalcSession::new(
			AngleUnit::Radians,
			now + 60,
			Some(cache_path.clone()),
			true,
			|_| panic!("offline session must not fetch"),
		);
		assert_eq!(
			offline.eval("10 usd in cny", &mut err).unwrap().formatted,
			"70 CNY"
		);

		let _ = fs::remove_dir_all(cache_path.parent().unwrap());
	}

	#[test]
	fn refreshes_stale_cache_and_falls_back_when_network_fails() {
		let cache_path = unique_cache_path("stale-fallback");
		let old_ts = 1_700_000_000;
		let stale = ExchangeRates::new("USD", [("CNY".to_owned(), 7.0)], old_ts);
		exchange_rates::save_cached(&cache_path, &stale).unwrap();

		let later = old_ts + DEFAULT_EXCHANGE_RATE_TTL_SECS + 10;
		let mut err = Vec::new();

		// When refresh fails, gracefully falls back to stale cache with a warning.
		let mut failing = CalcSession::new(
			AngleUnit::Radians,
			later,
			Some(cache_path.clone()),
			false,
			|_| Err("simulated timeout".to_owned()),
		);
		let fallback = failing.eval("10 usd in cny", &mut err).unwrap();
		assert_eq!(fallback.formatted, "70 CNY");
		assert!(
			String::from_utf8(err)
				.unwrap()
				.contains("using cached rates")
		);

		// When refresh succeeds, updates cache and returns the fresh rate.
		let mut err = Vec::new();
		let mut succeeding = CalcSession::new(
			AngleUnit::Radians,
			later,
			Some(cache_path.clone()),
			false,
			|ts| Ok(ExchangeRates::new("USD", [("CNY".to_owned(), 6.8)], ts)),
		);
		let fresh = succeeding.eval("10 usd in cny", &mut err).unwrap();
		assert_eq!(fresh.formatted, "68 CNY");
		assert!(err.is_empty());
		assert_eq!(
			exchange_rates::load_cached(&cache_path)
				.unwrap()
				.updated_at_secs,
			later
		);

		let _ = fs::remove_dir_all(cache_path.parent().unwrap());
	}
}
