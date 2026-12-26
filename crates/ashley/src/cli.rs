use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "ashley", version, about = "Cross-platform CLI for Ashley")]
pub(crate) struct Cli {
	#[command(subcommand)]
	pub(crate) command: Command,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
	/// Evaluate mathematical, unit, and currency expressions.
	Calc(CalcArgs),
	/// Filter candidates using bilingual polyphone-aware pinyin fuzzy matching.
	#[command(name = "match")]
	Match(MatchArgs),
}

#[derive(Debug, Args)]
pub(crate) struct CalcArgs {
	/// Expression to evaluate. Starts an interactive REPL when omitted.
	pub(crate) expression: Vec<String>,
}

#[derive(Debug, Args)]
pub(crate) struct MatchArgs {
	/// Query string used to filter and rank candidates from stdin.
	pub(crate) query: String,
}
