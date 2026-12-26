//! Cross-platform CLI for Ashley's core engines.

#![forbid(unsafe_code)]

mod cli;
mod commands;
mod config;
mod exchange_rates;

use std::process::ExitCode;

use clap::Parser;

use crate::cli::{Cli, Command};

fn main() -> ExitCode {
	let cli = Cli::parse();
	let result = match cli.command {
		Command::Calc(args) => commands::calc::run(args),
		Command::Match(args) => commands::matcher::run(args),
	};

	match result {
		Ok(()) => ExitCode::SUCCESS,
		Err(err) => {
			eprintln!("error: {err}");
			ExitCode::FAILURE
		}
	}
}
