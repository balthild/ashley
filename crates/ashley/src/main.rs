//! Cross-platform CLI and interactive terminal launcher for Ashley.

#![forbid(unsafe_code)]

mod cli;
mod commands;
mod config;
mod effects;
mod exchange_rates;
mod files;
mod tui;

use std::process::ExitCode;

use clap::Parser;

use crate::cli::{Cli, Command};

fn main() -> ExitCode {
	let cli = Cli::parse();
	let result = match cli.command {
		None => commands::launcher::run(),
		Some(Command::Calc(args)) => commands::calc::run(args).map(|()| ExitCode::SUCCESS),
		Some(Command::Match(args)) => commands::matcher::run(args).map(|()| ExitCode::SUCCESS),
		Some(Command::Pick(args)) => commands::pick::run(args),
	};

	match result {
		Ok(code) => code,
		Err(err) => {
			eprintln!("error: {err}");
			ExitCode::FAILURE
		}
	}
}
