use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
	name = "ashley",
	version,
	about = "Cross-platform terminal launcher and CLI for Ashley"
)]
pub(crate) struct Cli {
	#[command(subcommand)]
	pub(crate) command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
	/// Evaluate mathematical, unit, and currency expressions.
	Calc(CalcArgs),
	/// Filter candidates using bilingual polyphone-aware pinyin fuzzy matching.
	#[command(name = "match")]
	Match(MatchArgs),
	/// Interactively pick one or more candidates from stdin using bilingual fuzzy matching.
	Pick(PickArgs),
}

#[derive(Debug, Args)]
pub(crate) struct CalcArgs {
	/// Interpret dimensionless trigonometric arguments as degrees instead of radians.
	#[arg(short = 'd', long)]
	pub(crate) degrees: bool,

	/// Print only the numeric portion of the result without unit symbols.
	#[arg(short = 'n', long)]
	pub(crate) number_only: bool,

	/// Do not fetch exchange rates over the network; use locally cached rates only.
	#[arg(long)]
	pub(crate) offline: bool,

	/// Force refreshing the shared exchange-rate cache before evaluating.
	#[arg(long, conflicts_with = "offline")]
	pub(crate) refresh_rates: bool,

	/// Expression to evaluate. Reads from stdin or starts a REPL when omitted.
	#[arg(trailing_var_arg = true, allow_hyphen_values = true)]
	pub(crate) expression: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum ColorChoice {
	/// Highlight matches when stdout is a terminal and NO_COLOR is unset.
	#[default]
	Auto,
	/// Always emit ANSI highlight sequences.
	Always,
	/// Never emit ANSI highlight sequences.
	Never,
}

/// Shared matching profile and fuzzy-pinyin configuration flags for `match` and `pick`.
#[derive(Debug, Clone, Args)]
pub(crate) struct MatchFilterArgs {
	/// Use the path-oriented scoring profile (boosts path separator boundaries).
	#[arg(short = 'p', long)]
	pub(crate) path: bool,

	/// Enable all Mandarin fuzzy-sound (zh/z, ch/c, sh/s, l/n, f/h, an/ang, en/eng, in/ing) rules.
	#[arg(short = 'f', long, conflicts_with = "no_fuzzy")]
	pub(crate) fuzzy: bool,

	/// Disable all fuzzy-sound rules even if enabled in config.toml.
	#[arg(long)]
	pub(crate) no_fuzzy: bool,

	/// Ignore Ashley's shared config.toml and use built-in matching defaults.
	#[arg(long, conflicts_with = "config")]
	pub(crate) no_config: bool,

	/// Read matching preferences from an explicit config.toml path.
	#[arg(long, value_name = "PATH")]
	pub(crate) config: Option<PathBuf>,

	/// Read and write NUL-delimited records instead of newline-delimited lines.
	#[arg(short = '0', long)]
	pub(crate) zero: bool,
}

#[derive(Debug, Args)]
pub(crate) struct MatchArgs {
	/// Query string used to filter and rank candidates from stdin.
	pub(crate) query: String,

	#[command(flatten)]
	pub(crate) filter: MatchFilterArgs,

	/// Return at most N top-ranked matches.
	#[arg(short = 'l', long, value_name = "N")]
	pub(crate) limit: Option<usize>,

	/// Prefix each matched line with its numeric score and a tab.
	#[arg(short = 's', long)]
	pub(crate) scores: bool,

	/// Control ANSI highlighting of matched spans.
	#[arg(long, value_enum, default_value_t = ColorChoice::Auto)]
	pub(crate) color: ColorChoice,
}

#[derive(Debug, Args)]
pub(crate) struct PickArgs {
	/// Allow selecting multiple items with Tab / Shift+Tab / Alt+A.
	#[arg(short = 'm', long)]
	pub(crate) multi: bool,

	/// Initial query string pre-filled in the search input.
	#[arg(short = 'q', long, default_value = "")]
	pub(crate) query: String,

	/// Prompt prefix displayed before the search input.
	#[arg(long, default_value = "> ")]
	pub(crate) prompt: String,

	#[command(flatten)]
	pub(crate) filter: MatchFilterArgs,
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_calc_flags_before_negative_expression() {
		let cli = Cli::try_parse_from(["ashley", "calc", "-n", "-d", "--offline", "-2^2"]).unwrap();
		match cli.command {
			Some(Command::Calc(args)) => {
				assert!(args.number_only);
				assert!(args.degrees);
				assert!(args.offline);
				assert!(!args.refresh_rates);
				assert_eq!(args.expression, vec!["-2^2"]);
			}
			_ => panic!("expected calc subcommand"),
		}
	}

	#[test]
	fn rejects_conflicting_offline_and_refresh_rates_flags() {
		assert!(
			Cli::try_parse_from([
				"ashley",
				"calc",
				"--offline",
				"--refresh-rates",
				"10 usd in cny"
			])
			.is_err()
		);
	}

	#[test]
	fn parses_match_options() {
		let cli = Cli::try_parse_from([
			"ashley", "match", "--path", "--fuzzy", "--scores", "--limit", "5", "--color", "never", "-0",
			"zhongwen",
		])
		.unwrap();
		match cli.command {
			Some(Command::Match(args)) => {
				assert_eq!(args.query, "zhongwen");
				assert!(args.filter.path);
				assert!(args.filter.fuzzy);
				assert!(args.scores);
				assert_eq!(args.limit, Some(5));
				assert_eq!(args.color, ColorChoice::Never);
				assert!(args.filter.zero);
			}
			_ => panic!("expected match subcommand"),
		}
	}

	#[test]
	fn parses_pick_options_and_rejects_conflicts() {
		let cli = Cli::try_parse_from([
			"ashley", "pick", "-m", "-p", "-q", "zw", "--prompt", "λ ", "-0",
		])
		.unwrap();
		match cli.command {
			Some(Command::Pick(args)) => {
				assert!(args.multi);
				assert!(args.filter.path);
				assert_eq!(args.query, "zw");
				assert_eq!(args.prompt, "λ ");
				assert!(args.filter.zero);
			}
			_ => panic!("expected pick subcommand"),
		}

		let bare = Cli::try_parse_from(["ashley"]).unwrap();
		assert!(bare.command.is_none());

		assert!(Cli::try_parse_from(["ashley", "pick", "--fuzzy", "--no-fuzzy"]).is_err());
		assert!(
			Cli::try_parse_from(["ashley", "pick", "--no-config", "--config", "config.toml"]).is_err()
		);
	}

	#[test]
	fn rejects_conflicting_match_flags() {
		assert!(Cli::try_parse_from(["ashley", "match", "--fuzzy", "--no-fuzzy", "zw"]).is_err());
		assert!(
			Cli::try_parse_from([
				"ashley",
				"match",
				"--no-config",
				"--config",
				"config.toml",
				"zw"
			])
			.is_err()
		);
	}
}
