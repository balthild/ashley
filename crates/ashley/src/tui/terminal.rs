#[cfg(unix)]
use std::fs::{File, OpenOptions};
use std::io::{self, Write};

use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::execute;
use crossterm::terminal::{
	EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

/// Output sink attached to the interactive terminal rather than `stdout`,
/// so `stdout` stays reserved for structured picker results.
pub(crate) enum TtyWriter {
	#[cfg(unix)]
	DevTty(File),
	Stderr(io::Stderr),
}

impl TtyWriter {
	/// Opens the controlling terminal for TUI rendering.
	///
	/// On Unix this prefers `/dev/tty` (falling back to `stderr`) so pipelines like
	/// `fd | ashley pick 2>/dev/null` still render cleanly. On Windows this uses `stderr`.
	pub(crate) fn open() -> io::Result<Self> {
		#[cfg(unix)]
		{
			if let Ok(file) = OpenOptions::new().read(true).write(true).open("/dev/tty") {
				return Ok(Self::DevTty(file));
			}
		}
		Ok(Self::Stderr(io::stderr()))
	}
}

impl Write for TtyWriter {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		match self {
			#[cfg(unix)]
			Self::DevTty(file) => file.write(buf),
			Self::Stderr(stderr) => stderr.write(buf),
		}
	}

	fn flush(&mut self) -> io::Result<()> {
		match self {
			#[cfg(unix)]
			Self::DevTty(file) => file.flush(),
			Self::Stderr(stderr) => stderr.flush(),
		}
	}
}

/// RAII wrapper around a Ratatui terminal in raw alternate-screen mode.
///
/// Restores terminal state cleanly on drop and installs a panic hook so an
/// unexpected panic never leaves the user's shell stuck in raw mode.
pub(crate) struct TuiTerminal {
	terminal: Terminal<CrosstermBackend<TtyWriter>>,
	active: bool,
}

impl TuiTerminal {
	/// Enters raw mode, switches to the alternate screen, and enables bracketed paste.
	pub(crate) fn enter() -> Result<Self, String> {
		install_panic_hook();

		let mut writer = TtyWriter::open().map_err(|err| format!("failed to open terminal: {err}"))?;
		enable_raw_mode().map_err(|err| format!("failed to enable raw mode: {err}"))?;
		if let Err(err) = execute!(writer, EnterAlternateScreen, EnableBracketedPaste) {
			let _ = disable_raw_mode();
			return Err(format!("failed to enter alternate screen: {err}"));
		}

		let backend = CrosstermBackend::new(writer);
		let mut terminal = match Terminal::new(backend) {
			Ok(terminal) => terminal,
			Err(err) => {
				let _ = restore_tty_best_effort();
				return Err(format!("failed to initialize terminal backend: {err}"));
			}
		};
		let _ = terminal.clear();

		Ok(Self {
			terminal,
			active: true,
		})
	}

	/// Draws a single UI frame.
	pub(crate) fn draw<F>(&mut self, render: F) -> Result<(), String>
	where
		F: FnOnce(&mut ratatui::Frame<'_>),
	{
		self
			.terminal
			.draw(render)
			.map(|_| ())
			.map_err(|err| format!("failed to draw terminal frame: {err}"))
	}

	/// Explicitly restores the terminal before returning output on `stdout`.
	pub(crate) fn restore(&mut self) {
		if !self.active {
			return;
		}
		self.active = false;
		let _ = execute!(
			self.terminal.backend_mut(),
			DisableBracketedPaste,
			LeaveAlternateScreen
		);
		let _ = disable_raw_mode();
		let _ = self.terminal.show_cursor();
	}
}

impl Drop for TuiTerminal {
	fn drop(&mut self) {
		self.restore();
	}
}

fn install_panic_hook() {
	use std::sync::Once;
	static HOOK: Once = Once::new();
	HOOK.call_once(|| {
		let prev = std::panic::take_hook();
		std::panic::set_hook(Box::new(move |info| {
			let _ = restore_tty_best_effort();
			prev(info);
		}));
	});
}

fn restore_tty_best_effort() -> io::Result<()> {
	let mut writer = TtyWriter::open()?;
	let _ = execute!(writer, DisableBracketedPaste, LeaveAlternateScreen);
	let _ = disable_raw_mode();
	Ok(())
}
