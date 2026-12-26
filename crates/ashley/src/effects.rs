use std::env;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crossterm::clipboard::CopyToClipboard;
use crossterm::execute;

use crate::tui::terminal::TtyWriter;

/// Copies `text` to the system clipboard using both the OS clipboard helper (when available)
/// and terminal OSC 52 (for SSH / tmux sessions).
pub(crate) fn copy_to_clipboard(text: &str) -> Result<(), String> {
	let native_ok = copy_with_native_command(text).is_ok();
	let osc52_ok = TtyWriter::open()
		.and_then(|mut tty| execute!(tty, CopyToClipboard::to_clipboard_from(text)))
		.is_ok();

	if native_ok || osc52_ok {
		Ok(())
	} else {
		Err("no clipboard backend available".to_owned())
	}
}

/// Opens a file, directory, application bundle, or URL with the OS default handler.
pub(crate) fn open_target(target: &str) -> Result<(), String> {
	#[cfg(target_os = "macos")]
	let mut cmd = {
		let mut c = Command::new("open");
		c.arg(target);
		c
	};

	#[cfg(target_os = "windows")]
	let mut cmd = {
		let mut c = Command::new("cmd");
		c.args(["/C", "start", "", target]);
		c
	};

	#[cfg(not(any(target_os = "macos", target_os = "windows")))]
	let mut cmd = {
		let mut c = Command::new("xdg-open");
		c.arg(target);
		c
	};

	spawn_detached(&mut cmd, target)
}

/// Reveals `path` in the OS file manager (Finder / Explorer / default file manager).
pub(crate) fn reveal_file(path: &str) -> Result<(), String> {
	#[cfg(target_os = "macos")]
	let mut cmd = {
		let mut c = Command::new("open");
		c.args(["-R", path]);
		c
	};

	#[cfg(target_os = "windows")]
	let mut cmd = {
		let mut c = Command::new("explorer");
		c.arg(format!("/select,{path}"));
		c
	};

	#[cfg(not(any(target_os = "macos", target_os = "windows")))]
	let mut cmd = {
		let target = Path::new(path)
			.parent()
			.and_then(|p| p.to_str())
			.filter(|s| !s.is_empty())
			.unwrap_or(path);
		let mut c = Command::new("xdg-open");
		c.arg(target);
		c
	};

	spawn_detached(&mut cmd, path)
}

/// Launches the user's preferred `$VISUAL` / `$EDITOR` synchronously on `path`
/// and waits for it to exit.
///
/// Callers must restore the terminal from raw mode and pause any background input
/// reader before calling this function.
pub(crate) fn run_editor_on_file(path: &Path) -> Result<String, String> {
	let argv = resolve_editor_command();
	let program = &argv[0];
	let status = Command::new(program)
		.args(&argv[1..])
		.arg(path)
		.status()
		.map_err(|err| format!("failed to launch editor '{program}': {err}"))?;

	if status.success() {
		Ok(program.clone())
	} else {
		Err(format!("editor '{program}' exited with {status}"))
	}
}

fn resolve_editor_command() -> Vec<String> {
	for var in ["VISUAL", "EDITOR"] {
		if let Ok(raw) = env::var(var) {
			let parsed = split_command_line(&raw);
			if !parsed.is_empty() {
				return parsed;
			}
		}
	}

	#[cfg(windows)]
	{
		vec!["notepad".to_owned()]
	}
	#[cfg(not(windows))]
	{
		vec!["vi".to_owned()]
	}
}

/// Splits a shell-style command string (such as `EDITOR="code --wait"`) into argv tokens.
fn split_command_line(input: &str) -> Vec<String> {
	let mut tokens = Vec::new();
	let mut current = String::new();
	let mut in_single = false;
	let mut in_double = false;
	let mut escaped = false;

	for ch in input.chars() {
		if escaped {
			current.push(ch);
			escaped = false;
			continue;
		}
		if in_single {
			if ch == '\'' {
				in_single = false;
			} else {
				current.push(ch);
			}
			continue;
		}
		if in_double {
			match ch {
				'"' => in_double = false,
				'\\' => escaped = true,
				_ => current.push(ch),
			}
			continue;
		}
		match ch {
			'\'' => in_single = true,
			'"' => in_double = true,
			'\\' => escaped = true,
			c if c.is_whitespace() => {
				if !current.is_empty() {
					tokens.push(std::mem::take(&mut current));
				}
			}
			_ => current.push(ch),
		}
	}

	if escaped {
		current.push('\\');
	}
	if !current.is_empty() {
		tokens.push(current);
	}
	tokens
}

fn spawn_detached(cmd: &mut Command, target: &str) -> Result<(), String> {
	cmd
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.spawn()
		.map(|_| ())
		.map_err(|err| format!("failed to open {target}: {err}"))
}

fn copy_with_native_command(text: &str) -> Result<(), String> {
	#[cfg(target_os = "macos")]
	let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];

	#[cfg(target_os = "windows")]
	let candidates: &[(&str, &[&str])] = &[("clip", &[])];

	#[cfg(not(any(target_os = "macos", target_os = "windows")))]
	let candidates: &[(&str, &[&str])] = &[
		("wl-copy", &[]),
		("xclip", &["-selection", "clipboard"]),
		("xsel", &["--clipboard", "--input"]),
	];

	let mut last_err = String::from("no clipboard command configured");
	for &(program, args) in candidates {
		match Command::new(program)
			.args(args)
			.stdin(Stdio::piped())
			.stdout(Stdio::null())
			.stderr(Stdio::null())
			.spawn()
		{
			Ok(mut child) => {
				if let Some(mut stdin) = child.stdin.take() {
					let _ = stdin.write_all(text.as_bytes());
				}
				match child.wait() {
					Ok(status) if status.success() => return Ok(()),
					Ok(status) => last_err = format!("{program} exited with {status}"),
					Err(err) => last_err = format!("{program} failed: {err}"),
				}
			}
			Err(err) => last_err = format!("{program}: {err}"),
		}
	}

	Err(last_err)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn splits_editor_command_lines_with_args_and_quotes() {
		assert_eq!(split_command_line("hx"), vec!["hx"]);
		assert_eq!(
			split_command_line("code --wait --reuse-window"),
			vec!["code", "--wait", "--reuse-window"]
		);
		assert_eq!(
			split_command_line("\"/Applications/Visual Studio Code.app/bin/code\" --wait"),
			vec!["/Applications/Visual Studio Code.app/bin/code", "--wait"]
		);
		assert_eq!(
			split_command_line("nvim -u 'my init.lua'"),
			vec!["nvim", "-u", "my init.lua"]
		);
		assert!(split_command_line("   ").is_empty());
	}
}
