//! Cross-platform CLI for Ashley's core engines.

#![forbid(unsafe_code)]

mod cli;
mod commands;
mod config;
mod exchange_rates;
mod tui;

use std::process::ExitCode;

use clap::Parser;

use crate::cli::{Cli, Command};

fn main() -> ExitCode {
	let cli = Cli::parse();
	let result = match cli.command {
		Command::Calc(args) => commands::calc::run(args).map(|()| ExitCode::SUCCESS),
		Command::Match(args) => commands::matcher::run(args).map(|()| ExitCode::SUCCESS),
		Command::Pick(args) => commands::pick::run(args),
	};

	match result {
		Ok(code) => code,
		Err(err) => {
			eprintln!("error: {err}");
			ExitCode::FAILURE
		}
	}
}
