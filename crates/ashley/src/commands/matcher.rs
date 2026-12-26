use std::env;
use std::io::{self, BufRead, BufWriter, IsTerminal, Write};
use std::ops::Range;

use ashley_match::{FuzzyPinyin, MatchConfig, MatchProfile, Matcher};

use crate::cli::{ColorChoice, MatchArgs, MatchFilterArgs};
use crate::config;

const HIGHLIGHT_START: &str = "\x1b[1;31m";
const HIGHLIGHT_END: &str = "\x1b[0m";

struct RankedMatch {
	index: usize,
	text: String,
	score: u32,
	spans: Vec<Range<usize>>,
}

pub(crate) fn run(args: MatchArgs) -> Result<(), String> {
	let match_config = resolve_match_config(&args.filter)?;
	let stdin = io::stdin();
	let stdout = io::stdout();
	let use_color = should_colorize(args.color, stdout.is_terminal());

	let mut reader = stdin.lock();
	let mut out = BufWriter::new(stdout.lock());
	run_io(&args, match_config, use_color, &mut reader, &mut out)
}

/// Resolves [`MatchConfig`] from CLI flags and optional read-only `config.toml`.
pub(crate) fn resolve_match_config(filter: &MatchFilterArgs) -> Result<MatchConfig, String> {
	let profile = if filter.path {
		MatchProfile::Path
	} else {
		MatchProfile::Default
	};
	let fuzzy_pinyin = resolve_fuzzy_pinyin(filter)?;
	Ok(MatchConfig {
		profile,
		fuzzy_pinyin,
	})
}

fn resolve_fuzzy_pinyin(filter: &MatchFilterArgs) -> Result<FuzzyPinyin, String> {
	if filter.fuzzy {
		return Ok(FuzzyPinyin {
			zh_z: true,
			ch_c: true,
			sh_s: true,
			l_n: true,
			f_h: true,
			an_ang: true,
			en_eng: true,
			in_ing: true,
		});
	}
	if filter.no_fuzzy || filter.no_config {
		return Ok(FuzzyPinyin::default());
	}
	if let Some(path) = filter.config.as_deref() {
		return Ok(config::load_from(path)?.fuzzy_pinyin.into());
	}
	match config::load_default_if_present() {
		Ok(cfg) => Ok(cfg.fuzzy_pinyin.into()),
		Err(warning) => {
			eprintln!("warning: {warning}; using default matching settings");
			Ok(FuzzyPinyin::default())
		}
	}
}

fn should_colorize(choice: ColorChoice, is_tty: bool) -> bool {
	match choice {
		ColorChoice::Always => true,
		ColorChoice::Never => false,
		ColorChoice::Auto => is_tty && env::var_os("NO_COLOR").is_none(),
	}
}

fn run_io<R: BufRead, W: Write>(
	args: &MatchArgs,
	match_config: MatchConfig,
	use_color: bool,
	reader: &mut R,
	out: &mut W,
) -> Result<(), String> {
	let mut matcher = Matcher::new(match_config);
	let mut matches = Vec::new();
	let mut buf = Vec::new();
	let delimiter = if args.filter.zero { b'\0' } else { b'\n' };

	let mut index = 0usize;
	loop {
		buf.clear();
		let read = reader
			.read_until(delimiter, &mut buf)
			.map_err(|err| err.to_string())?;
		if read == 0 {
			break;
		}

		if buf.last() == Some(&delimiter) {
			buf.pop();
		}
		if !args.filter.zero && buf.last() == Some(&b'\r') {
			buf.pop();
		}
		if buf.is_empty() {
			continue;
		}

		let text = String::from_utf8_lossy(&buf).into_owned();
		if let Some(matched) = matcher.match_text(&args.query, &text) {
			matches.push(RankedMatch {
				index,
				text,
				score: matched.score,
				spans: matched.spans,
			});
		}
		index += 1;
	}

	matches.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.index.cmp(&b.index)));

	let limit = args.limit.unwrap_or(matches.len());
	for item in matches.into_iter().take(limit) {
		if let Err(err) = write_match(out, &item, args.scores, use_color, delimiter) {
			return handle_io_error(err);
		}
	}

	if let Err(err) = out.flush() {
		return handle_io_error(err);
	}
	Ok(())
}

fn write_match<W: Write>(
	out: &mut W,
	item: &RankedMatch,
	show_scores: bool,
	use_color: bool,
	delimiter: u8,
) -> io::Result<()> {
	if show_scores {
		write!(out, "{}\t", item.score)?;
	}
	if use_color && !item.spans.is_empty() {
		write_highlighted(out, &item.text, &item.spans)?;
	} else {
		out.write_all(item.text.as_bytes())?;
	}
	out.write_all(&[delimiter])
}

fn write_highlighted<W: Write>(out: &mut W, text: &str, spans: &[Range<usize>]) -> io::Result<()> {
	let mut cursor = 0usize;
	for span in spans {
		let start = span.start.min(text.len());
		let end = span.end.min(text.len());
		if start < cursor
			|| start >= end
			|| !text.is_char_boundary(start)
			|| !text.is_char_boundary(end)
		{
			continue;
		}
		out.write_all(&text.as_bytes()[cursor..start])?;
		out.write_all(HIGHLIGHT_START.as_bytes())?;
		out.write_all(&text.as_bytes()[start..end])?;
		out.write_all(HIGHLIGHT_END.as_bytes())?;
		cursor = end;
	}
	out.write_all(&text.as_bytes()[cursor..])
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

	fn default_args(query: &str) -> MatchArgs {
		MatchArgs {
			query: query.to_owned(),
			filter: MatchFilterArgs {
				path: false,
				fuzzy: false,
				no_fuzzy: false,
				no_config: true,
				config: None,
				zero: false,
			},
			limit: None,
			scores: false,
			color: ColorChoice::Never,
		}
	}

	#[test]
	fn filters_and_ranks_bilingual_and_polyphone_candidates() {
		let args = default_args("chongqi");
		let mut input = Cursor::new("系统设置\n重启电脑\n重要文件\nSafari\n");
		let mut out = Vec::new();

		let config = resolve_match_config(&args.filter).unwrap();
		run_io(&args, config, false, &mut input, &mut out).unwrap();
		assert_eq!(String::from_utf8(out).unwrap(), "重启电脑\n");
	}

	#[test]
	fn supports_fuzzy_pinyin_limit_and_scores() {
		let mut args = default_args("zongwen");
		args.filter.fuzzy = true;
		args.scores = true;
		args.limit = Some(1);

		let mut input = Cursor::new("中文文档\n英文文档\n");
		let mut out = Vec::new();

		let config = resolve_match_config(&args.filter).unwrap();
		run_io(&args, config, false, &mut input, &mut out).unwrap();
		let rendered = String::from_utf8(out).unwrap();
		let lines: Vec<&str> = rendered.lines().collect();
		assert_eq!(lines.len(), 1);
		assert!(lines[0].ends_with("\t中文文档"));
	}

	#[test]
	fn supports_nul_delimited_records_and_ansi_highlighting() {
		let mut args = default_args("wyyy");
		args.filter.zero = true;

		let mut input = Cursor::new("网易云音乐\0微信\0WeChat\0");
		let mut out = Vec::new();

		let config = resolve_match_config(&args.filter).unwrap();
		run_io(&args, config, true, &mut input, &mut out).unwrap();
		let rendered = String::from_utf8(out).unwrap();
		assert!(rendered.ends_with('\0'));
		assert!(rendered.contains(HIGHLIGHT_START));
		assert!(rendered.contains(HIGHLIGHT_END));
		assert!(rendered.contains("网易"));
	}

	#[test]
	fn inherits_fuzzy_pinyin_from_config_toml_unless_overridden() {
		let dir = std::env::temp_dir().join(format!("ashley-cli-cfg-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let cfg_path = dir.join("config.toml");
		std::fs::write(&cfg_path, "[fuzzy_pinyin]\nzh_z = true\n").unwrap();

		let mut args = default_args("zongwen");
		args.filter.no_config = false;
		args.filter.config = Some(cfg_path.clone());

		let config = resolve_match_config(&args.filter).unwrap();
		assert!(config.fuzzy_pinyin.zh_z);
		assert!(!config.fuzzy_pinyin.an_ang);

		let mut input = Cursor::new("中文文档\n英文文档\n");
		let mut out = Vec::new();
		run_io(&args, config, false, &mut input, &mut out).unwrap();
		assert_eq!(String::from_utf8(out).unwrap(), "中文文档\n");

		// `--no-fuzzy` overrides config.toml.
		args.filter.no_fuzzy = true;
		let overridden = resolve_match_config(&args.filter).unwrap();
		assert_eq!(overridden.fuzzy_pinyin, FuzzyPinyin::default());

		let _ = std::fs::remove_dir_all(&dir);
	}
}
