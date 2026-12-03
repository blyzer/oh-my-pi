//! Newest-line model of one shell job's output for the `/hub` inspector
//! (ADR 0066 D5).
//!
//! The application folds a named process's log into an [`OutputWindow`] by
//! absolute byte offset; the inspector reads [`OutputWindow::line`]. The
//! window does no I/O, so these tests feed chunks directly.

use super::services::ServiceError;

/// The newest open line keeps at most this many raw bytes.
pub const OPEN_LINE_MAX_BYTES: usize = 4 * 1024;

/// Lifecycle of the job's named process as the window shows it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum JobOutputState {
	/// The process is starting.
	#[default]
	Starting,
	/// The process is ready or running.
	Running,
	/// The process exited, with its exit code when it had one.
	Exited {
		/// Exit code reported by envd.
		code: Option<i32>,
	},
	/// The process was stopped.
	Stopped,
	/// The process failed.
	Failed,
	/// The process or its generation no longer exists.
	Gone,
}

/// The newest non-empty line of a job's output, folded by absolute offset.
#[derive(Debug, Default)]
pub struct OutputWindow {
	next:     Option<u64>,
	state:    JobOutputState,
	error:    Option<ServiceError>,
	revision: u64,
}

impl OutputWindow {
	/// An empty window in the `Starting` state.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// Folds the history read once before live output (ADR 0066 D3 step 2).
	pub fn history(&mut self, _offset: u64, _data: &[u8], _aligned_at_start: bool) {
		unimplemented!("ADR 0066 S1: history is not implemented yet")
	}

	/// Folds one live chunk starting at absolute `offset`.
	pub fn push(&mut self, _offset: u64, _data: &[u8]) {
		unimplemented!("ADR 0066 S1: push is not implemented yet")
	}

	/// Records the process lifecycle.
	pub fn set_state(&mut self, state: JobOutputState) {
		self.state = state;
	}

	/// Records a feed failure, shown once in the inspector heading.
	pub fn fail(&mut self, error: ServiceError) {
		self.error = Some(error);
	}

	/// The newest non-empty line, escape-free.
	#[must_use]
	pub fn line(&self) -> Option<&str> {
		let _ = self.next;
		unimplemented!("ADR 0066 S1: line is not implemented yet")
	}

	/// Changes only when the line, the state or `skipped` changes.
	#[must_use]
	pub const fn revision(&self) -> u64 {
		self.revision
	}

	/// The process lifecycle last recorded.
	#[must_use]
	pub const fn state(&self) -> JobOutputState {
		self.state
	}

	/// The feed failure, if any.
	#[must_use]
	pub const fn error(&self) -> Option<&ServiceError> {
		self.error.as_ref()
	}

	/// Whether a gap in the offsets dropped output.
	#[must_use]
	pub fn skipped(&self) -> bool {
		unimplemented!("ADR 0066 S1: skipped is not implemented yet")
	}

	/// Whether the window is inside a line whose start it never saw.
	#[must_use]
	pub fn inside_dropped_line(&self) -> bool {
		unimplemented!("ADR 0066 S1: inside_dropped_line is not implemented yet")
	}
}

/// Formats the state suffix of the inspector's Output heading; `None` while
/// plainly running.
#[must_use]
pub fn state_label(window: &OutputWindow) -> Option<String> {
	let _ = window;
	unimplemented!("ADR 0066 S1: state_label is not implemented yet")
}

#[cfg(test)]
mod tests {
	use super::*;

	fn window_with(chunks: &[(u64, &[u8])]) -> OutputWindow {
		let mut window = OutputWindow::new();
		window.history(0, b"", true);
		for (offset, data) in chunks {
			window.push(*offset, data);
		}
		window
	}

	#[test]
	fn overlap_below_next_is_dropped() {
		let window = window_with(&[(0, b"one\ntwo\n"), (4, b"two\nthree\n"), (0, b"one\n")]);
		assert_eq!(window.line(), Some("three"));
		assert!(!window.skipped());
	}

	#[test]
	fn gap_marks_skipped_and_joins_mid_line() {
		let mut window = window_with(&[(0, b"one\npart")]);
		window.push(20, b"tail-of-unseen\nnext");
		assert!(window.skipped());
		assert_eq!(window.line(), Some("next"));
		let mut quiet = window_with(&[(0, b"one\n")]);
		quiet.push(20, b"no terminator yet");
		assert!(quiet.inside_dropped_line());
		assert_eq!(quiet.line(), Some("one"));
	}

	#[test]
	fn history_starting_after_a_terminator_keeps_its_first_line() {
		let mut window = OutputWindow::new();
		window.history(9, b"\nfirst\n", false);
		assert_eq!(window.line(), Some("first"));
		let mut cr = OutputWindow::new();
		cr.history(9, b"\rfirst", false);
		assert_eq!(cr.line(), Some("first"));
	}

	#[test]
	fn history_starting_mid_line_drops_the_fragment() {
		let mut window = OutputWindow::new();
		window.history(9, b"xfragment\n", false);
		assert_eq!(window.line(), None);
		assert!(!window.inside_dropped_line());
		window.push(19, b"whole\n");
		assert_eq!(window.line(), Some("whole"));
	}

	#[test]
	fn history_without_terminator_stays_inside_the_dropped_line() {
		let mut window = OutputWindow::new();
		window.history(9, b"xno terminator", false);
		assert!(window.inside_dropped_line());
		assert_eq!(window.line(), None);
		window.push(23, b" still the fragment");
		assert_eq!(window.line(), None);
		window.push(42, b"\nfresh");
		assert!(!window.inside_dropped_line());
		assert_eq!(window.line(), Some("fresh"));
	}

	#[test]
	fn crlf_split_across_chunks_counts_once() {
		let mut window = OutputWindow::new();
		window.history(9, b"x", false);
		window.push(10, b"\r");
		window.push(11, b"\nkept");
		assert!(!window.inside_dropped_line());
		assert_eq!(window.line(), Some("kept"));
		let mut whole = window_with(&[(0, b"one\r"), (4, b"\n"), (5, b"two\r\n")]);
		assert_eq!(whole.line(), Some("two"));
		whole.push(10, b"\r\n");
		assert_eq!(whole.line(), Some("two"));
	}

	#[test]
	fn lone_cr_redraw_shows_the_newest_segment() {
		let mut window = window_with(&[(0, b"10%\r"), (4, b"55%")]);
		assert_eq!(window.line(), Some("55%"));
		window.push(7, b"\r90%\r");
		assert_eq!(window.line(), Some("90%"));
	}

	#[test]
	fn utf8_split_across_chunks_decodes_once() {
		let bytes = "a\u{00e9}\u{1f600}\n".as_bytes();
		let mut window = OutputWindow::new();
		window.history(0, &bytes[..2], true);
		window.push(2, &bytes[2..4]);
		assert_eq!(window.line(), Some("a\u{00e9}"));
		window.push(4, &bytes[4..6]);
		assert_eq!(window.line(), Some("a\u{00e9}"));
		window.push(6, &bytes[6..]);
		assert_eq!(window.line(), Some("a\u{00e9}\u{1f600}"));
		let invalid = window_with(&[(0, b"bad\xff\n")]);
		assert_eq!(invalid.line(), Some("bad\u{fffd}"));
	}

	#[test]
	fn escapes_never_reach_the_stored_line() {
		let mut window = window_with(&[(0, b"\x1b[31mred\x1b[0m done\n")]);
		assert_eq!(window.line(), Some("red done"));
		window.push(18, b"\x1b[1mopen\x07");
		assert_eq!(window.line(), Some("open"));
	}

	#[test]
	fn open_line_keeps_its_newest_4_kib_on_a_char_boundary() {
		let mut data = vec![b'a'; 10];
		data.extend("\u{00e9}".repeat(3000).as_bytes());
		data.extend(b"END");
		let window = window_with(&[(0, &data)]);
		let line = window.line().expect("open line");
		assert!(line.len() <= OPEN_LINE_MAX_BYTES);
		assert!(line.ends_with("END"));
		assert!(line.starts_with('\u{00e9}'));
	}

	#[test]
	fn blank_lines_do_not_replace_the_newest_line() {
		let window = window_with(&[(0, b"kept\n\n   \n\x1b[0m\n")]);
		assert_eq!(window.line(), Some("kept"));
	}

	#[test]
	fn revision_changes_only_with_line_state_or_skipped() {
		let mut window = window_with(&[(0, b"one\n")]);
		let first = window.revision();
		window.push(4, b"\n\n");
		assert_eq!(window.revision(), first);
		window.push(6, b"   ");
		assert_eq!(window.revision(), first);
		window.push(9, b"two");
		let second = window.revision();
		assert_ne!(second, first);
		window.set_state(JobOutputState::Starting);
		assert_eq!(window.revision(), second);
		window.set_state(JobOutputState::Running);
		let third = window.revision();
		assert_ne!(third, second);
		window.push(30, b"x");
		assert_ne!(window.revision(), third);
		assert!(window.skipped());
	}

	#[test]
	fn state_label_names_only_non_running_states() {
		let mut window = OutputWindow::new();
		assert_eq!(state_label(&window), None);
		window.set_state(JobOutputState::Exited { code: Some(2) });
		assert_eq!(state_label(&window).as_deref(), Some("exited 2"));
		window.set_state(JobOutputState::Gone);
		assert_eq!(state_label(&window).as_deref(), Some("gone"));
	}
}
