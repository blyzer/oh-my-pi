//! Progress bars drawn on a builtin's own stderr (`cp -g`; ADR 0054 D11).
//!
//! indicatif's own targets write to the process's stderr, which belongs to
//! the embedding terminal UI; these bars draw on the command's fd 2 instead,
//! and only when that is a terminal. The command's stderr exposes no window
//! size, so the bar assumes 80 columns.

use std::{
	fmt,
	io::{self, Write},
};

use indicatif::{ProgressDrawTarget, TermLike};
use omp_shell::openfiles::OpenFile;
use parking_lot::Mutex;

use crate::host::Host;

/// The width the bar assumes.
const WIDTH: u16 = 80;

/// A terminal-like indicatif sink backed by the command's stderr.
struct ProgressTerminal {
	writer: Mutex<OpenFile>,
}

impl fmt::Debug for ProgressTerminal {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ProgressTerminal").finish_non_exhaustive()
	}
}

impl ProgressTerminal {
	fn write_control(&self, value: impl fmt::Display) -> io::Result<()> {
		write!(self.writer.lock(), "{value}")
	}

	fn move_cursor(&self, n: usize, direction: char) -> io::Result<()> {
		if n == 0 {
			Ok(())
		} else {
			self.write_control(format_args!("\x1b[{n}{direction}"))
		}
	}
}

impl TermLike for ProgressTerminal {
	fn width(&self) -> u16 {
		WIDTH
	}

	fn move_cursor_up(&self, n: usize) -> io::Result<()> {
		self.move_cursor(n, 'A')
	}

	fn move_cursor_down(&self, n: usize) -> io::Result<()> {
		self.move_cursor(n, 'B')
	}

	fn move_cursor_right(&self, n: usize) -> io::Result<()> {
		self.move_cursor(n, 'C')
	}

	fn move_cursor_left(&self, n: usize) -> io::Result<()> {
		self.move_cursor(n, 'D')
	}

	fn write_line(&self, s: &str) -> io::Result<()> {
		writeln!(self.writer.lock(), "{s}")
	}

	fn write_str(&self, s: &str) -> io::Result<()> {
		self.writer.lock().write_all(s.as_bytes())
	}

	fn clear_line(&self) -> io::Result<()> {
		self.write_control("\r\x1b[2K")
	}

	fn flush(&self) -> io::Result<()> {
		self.writer.lock().flush()
	}
}

/// A draw target on the command's stderr, or `None` when stderr is not a
/// terminal (where indicatif would draw nothing either).
pub(crate) fn stderr_draw_target(host: &Host) -> Option<ProgressDrawTarget> {
	let stderr = host.stderr_clone();
	stderr.is_terminal().then(|| {
		ProgressDrawTarget::term_like(Box::new(ProgressTerminal { writer: Mutex::new(stderr) }))
	})
}
