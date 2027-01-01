//! Newest-line model of one shell job's output for the `/hub` inspector
//! (ADR 0066 D5).
//!
//! Folds supplied bytes by absolute offset; callers read
//! [`OutputWindow::line`]. This model does no I/O and owns no task,
//! subscription, or cancellation handle. History is supplied by the caller, not
//! fetched or attached here.
//!
//! UTF-8 carry: `xutf` 1.6 has no chunk-carry decoder (its `read` module is
//! a strict `BufRead` decoder), so an incomplete trailing sequence is carried
//! as `OutputStream::decode` in `omp-agent` does, with the standard library.

use omp_tui::{RichSink, Style, decompose};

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

/// Escape-free text of one decomposed line; control characters are dropped.
#[derive(Default)]
struct PlainText(String);

impl RichSink for PlainText {
	fn run(&mut self, _style: Style, text: &str) {
		for character in text.chars() {
			match character {
				'\t' => self.0.push(' '),
				character if character.is_control() => {},
				character => self.0.push(character),
			}
		}
	}

	fn newline(&mut self) {}
}

/// Decomposes one raw line once; `None` when it holds no visible text.
fn plain(raw: &str) -> Option<String> {
	let mut sink = PlainText::default();
	decompose(raw, &mut sink);
	let text = sink.0.trim();
	(!text.is_empty()).then(|| text.to_owned())
}

/// Decodes `bytes` after the pending `carry`, appending to `out`. An
/// incomplete trailing sequence stays in `carry`; an invalid one is U+FFFD.
fn decode_into(carry: &mut Vec<u8>, bytes: &[u8], out: &mut String) {
	let mut buffer = std::mem::take(carry);
	buffer.extend_from_slice(bytes);
	let mut rest: &[u8] = &buffer;
	loop {
		match std::str::from_utf8(rest) {
			Ok(text) => {
				append_newest(out, text);
				break;
			},
			Err(error) => {
				let valid = error.valid_up_to();
				append_newest(out, &String::from_utf8_lossy(&rest[..valid]));
				match error.error_len() {
					Some(len) => {
						append_newest(out, "\u{fffd}");
						rest = &rest[valid + len..];
					},
					None => {
						carry.extend_from_slice(&rest[valid..]);
						break;
					},
				}
			},
		}
	}
}

/// Cuts `text` to its newest `max` bytes on a character boundary.
fn keep_newest(text: &mut String, max: usize) {
	if text.len() <= max {
		return;
	}
	let mut start = text.len() - max;
	while !text.is_char_boundary(start) {
		start += 1;
	}
	text.drain(..start);
}

/// Appends text without growing the retained line beyond its byte budget.
fn append_newest(out: &mut String, text: &str) {
	let mut start = text.len().saturating_sub(OPEN_LINE_MAX_BYTES);
	while !text.is_char_boundary(start) {
		start += 1;
	}
	let text = &text[start..];
	keep_newest(out, OPEN_LINE_MAX_BYTES - text.len());
	if out.capacity() < OPEN_LINE_MAX_BYTES {
		out.reserve_exact(OPEN_LINE_MAX_BYTES - out.len());
	}
	out.push_str(text);
}

/// The newest non-empty line of a job's output, folded by absolute offset.
#[derive(Debug, Default)]
pub struct OutputWindow {
	/// Offset of the next expected byte; `None` before any chunk.
	next:       Option<u64>,
	/// Bytes of an incomplete trailing UTF-8 sequence.
	carry:      Vec<u8>,
	/// The still-open line, raw; decomposed whenever it changes.
	open:       String,
	/// The open line decomposed, when it has visible text.
	open_plain: Option<String>,
	/// The newest completed non-empty line, decomposed.
	last:       Option<String>,
	/// The open line began before the window's knowledge; its bytes are dropped.
	dropping:   bool,
	/// The previous byte was a CR, so a following LF belongs to the same break.
	after_cr:   bool,
	skipped:    bool,
	state:      JobOutputState,
	error:      Option<ServiceError>,
	revision:   u64,
}

type Visible = (Option<String>, JobOutputState, bool, Option<ServiceError>);

impl OutputWindow {
	/// An empty window in the `Starting` state.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// Folds the history read once before live output (ADR 0066 D3 step 2).
	///
	/// `data` starts at `offset`, the byte before the history's start unless
	/// `aligned_at_start`. That byte only says whether the first line is whole.
	pub fn history(&mut self, offset: u64, data: &[u8], aligned_at_start: bool) {
		let before = self.visible();
		self.next = Some(offset);
		self.reset_line();
		let boundary_terminates = matches!(data.first(), Some(b'\n' | b'\r'));
		self.dropping = !aligned_at_start && !boundary_terminates;
		self.fold(data);
		self.finish(before);
	}

	/// Folds one live chunk starting at absolute `offset`.
	pub fn push(&mut self, offset: u64, data: &[u8]) {
		let before = self.visible();
		match self.next {
			None => {
				self.next = Some(offset);
				self.dropping = offset != 0;
				self.fold(data);
			},
			Some(next) => {
				let end = offset.saturating_add(data.len() as u64);
				if end <= next {
					return;
				}
				if offset > next {
					self.skipped = true;
					self.next = Some(offset);
					self.reset_line();
					self.dropping = true;
					self.fold(data);
				} else {
					let skip = usize::try_from(next - offset).unwrap_or(data.len());
					self.fold(&data[skip..]);
				}
			},
		}
		self.finish(before);
	}

	/// Records the process lifecycle.
	pub fn set_state(&mut self, state: JobOutputState) {
		let before = self.visible();
		self.state = state;
		self.finish(before);
	}

	/// Records a feed failure, shown once in the inspector heading.
	pub fn fail(&mut self, error: ServiceError) {
		let before = self.visible();
		self.error = Some(error);
		self.finish(before);
	}

	/// The newest non-empty line, escape-free. While inside a dropped line the
	/// open line is not shown, so the last complete line stands.
	#[must_use]
	pub fn line(&self) -> Option<&str> {
		if !self.dropping
			&& let Some(open) = &self.open_plain
		{
			return Some(open.as_str());
		}
		self.last.as_deref()
	}

	/// Changes only when [`Self::line`], the state, the error or
	/// [`Self::skipped`] changes.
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
	pub const fn skipped(&self) -> bool {
		self.skipped
	}

	/// Whether the window is inside a line whose start it never saw.
	#[must_use]
	pub const fn inside_dropped_line(&self) -> bool {
		self.dropping
	}

	fn visible(&self) -> Visible {
		(self.line().map(str::to_owned), self.state, self.skipped, self.error.clone())
	}

	fn finish(&mut self, before: Visible) {
		if before != self.visible() {
			self.revision = self.revision.wrapping_add(1);
		}
	}

	fn reset_line(&mut self) {
		self.carry.clear();
		self.open.clear();
		self.open_plain = None;
		self.after_cr = false;
	}

	/// Folds contiguous bytes that start at the expected offset.
	fn fold(&mut self, data: &[u8]) {
		if let Some(next) = self.next.as_mut() {
			*next = next.saturating_add(data.len() as u64);
		}
		let mut start = 0;
		for (index, &byte) in data.iter().enumerate() {
			match byte {
				b'\n' | b'\r' => {
					let swallowed = byte == b'\n' && self.after_cr;
					self.after_cr = byte == b'\r';
					if !swallowed {
						if !self.dropping {
							self.append(&data[start..index]);
						}
						self.end_line();
					}
					start = index + 1;
				},
				_ => self.after_cr = false,
			}
		}
		if !self.dropping {
			self.append(&data[start..]);
		}
		self.open_plain = if self.dropping {
			None
		} else {
			plain(&self.open)
		};
	}

	/// Decodes bytes onto the open line, keeping its newest bytes bounded.
	fn append(&mut self, bytes: &[u8]) {
		// Bound decoder scratch space even when a caller supplies a very large chunk.
		for bytes in bytes.chunks(1024) {
			decode_into(&mut self.carry, bytes, &mut self.open);
		}
	}

	/// Ends the open line at a terminator.
	fn end_line(&mut self) {
		if self.dropping {
			self.dropping = false;
		} else {
			if !self.carry.is_empty() {
				let carry = std::mem::take(&mut self.carry);
				append_newest(&mut self.open, &String::from_utf8_lossy(&carry));
			}
			if let Some(text) = plain(&self.open) {
				self.last = Some(text);
			}
		}
		self.open.clear();
		self.carry.clear();
		self.open_plain = None;
	}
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
	fn live_start_without_history_respects_the_absolute_offset() {
		let mut whole = OutputWindow::new();
		whole.push(0, b"first");
		assert_eq!(whole.line(), Some("first"));
		assert!(!whole.inside_dropped_line());

		let mut fragment = OutputWindow::new();
		fragment.push(9, b"unseen tail");
		assert_eq!(fragment.line(), None);
		assert!(fragment.inside_dropped_line());
		assert!(!fragment.skipped());
		fragment.push(20, b"\nfresh");
		assert_eq!(fragment.line(), Some("fresh"));
		assert!(!fragment.inside_dropped_line());
		assert!(!fragment.skipped());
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
	fn large_chunk_does_not_retain_its_allocation() {
		let data = vec![b'x'; OPEN_LINE_MAX_BYTES * 256];
		let mut window = window_with(&[(0, &data)]);
		assert_eq!(window.line().unwrap().len(), OPEN_LINE_MAX_BYTES);
		assert!(window.open.capacity() <= OPEN_LINE_MAX_BYTES * 2);
		window.push(data.len() as u64, b"\n");
		assert!(window.open.capacity() <= OPEN_LINE_MAX_BYTES * 2);
	}

	#[test]
	fn retained_buffers_stay_below_16_kib_after_large_invalid_output() {
		let data = vec![0xff; OPEN_LINE_MAX_BYTES * 256];
		let mut window = window_with(&[(0, &data)]);
		window.push(data.len() as u64, b"\n");
		window.push(data.len() as u64 + 1, &data);
		assert!(window.line().unwrap().len() <= OPEN_LINE_MAX_BYTES);
		let retained = std::mem::size_of::<OutputWindow>()
			+ window.open.capacity()
			+ window.carry.capacity()
			+ window.open_plain.as_ref().map_or(0, String::capacity)
			+ window.last.as_ref().map_or(0, String::capacity);
		assert!(retained < 16 * 1024, "retained {retained} bytes");
	}

	#[test]
	fn bounded_decoding_is_independent_of_chunk_boundaries() {
		let mut data = "é😀".repeat(900).into_bytes();
		data.extend_from_slice(b"\xffEND\xc3\n");
		let expected = window_with(&[(0, &data)]);
		for split in [1, 2, 3, 1023, 1024, 1025, 4095, 4096, data.len() - 1] {
			let window = window_with(&[(0, &data[..split]), (split as u64, &data[split..])]);
			assert_eq!(window.line(), expected.line(), "split at {split}");
			assert!(window.open.capacity() <= OPEN_LINE_MAX_BYTES);
		}
	}

	#[test]
	fn split_escape_sequences_and_controls_never_reach_the_line() {
		let data = b"\x1b]0;hidden title\x1b\\\x1b[31mred\x1b[0m\ttext\0\x07\n";
		for split in 0..=data.len() {
			let window = window_with(&[(0, &data[..split]), (split as u64, &data[split..])]);
			assert_eq!(window.line(), Some("red text"), "split at {split}");
		}
	}

	#[test]
	fn history_and_live_overlap_do_not_repeat_bytes() {
		let mut window = OutputWindow::new();
		window.history(9, b"\nfirst\nopen", false);
		window.push(16, b"open line\n");
		assert_eq!(window.line(), Some("open line"));
		let revision = window.revision();
		window.push(9, b"\nfirst\nopen");
		assert_eq!(window.line(), Some("open line"));
		assert_eq!(window.revision(), revision);
		assert!(!window.skipped());
	}

	#[test]
	fn gap_discards_pending_utf8_and_unterminated_line() {
		let mut window = window_with(&[(0, b"kept\nold\xc3")]);
		window.push(20, b"\xa9fragment\nnew");
		assert_eq!(window.line(), Some("new"));
		assert!(window.skipped());
		assert!(!window.inside_dropped_line());
	}

	#[test]
	fn incomplete_utf8_at_terminator_stays_bounded() {
		let mut data = vec![b'x'; OPEN_LINE_MAX_BYTES];
		data.extend_from_slice(b"\xc3\n");
		let window = window_with(&[(0, &data)]);
		let line = window.line().unwrap();
		assert!(line.len() <= OPEN_LINE_MAX_BYTES);
		assert!(line.ends_with('\u{fffd}'));
	}

	#[test]
	fn lifecycle_and_failure_revisions_change_only_when_visible() {
		let mut window = window_with(&[(0, b"kept\n")]);
		for state in [
			JobOutputState::Running,
			JobOutputState::Exited { code: Some(2) },
			JobOutputState::Exited { code: None },
			JobOutputState::Stopped,
			JobOutputState::Failed,
			JobOutputState::Gone,
		] {
			let revision = window.revision();
			window.set_state(state);
			assert_eq!(window.state(), state);
			assert_eq!(window.revision(), revision + 1);
			window.set_state(state);
			assert_eq!(window.revision(), revision + 1);
		}
		let error = ServiceError::Unavailable { feed: "job output" };
		let revision = window.revision();
		window.fail(error.clone());
		assert_eq!(window.error(), Some(&error));
		assert_eq!(window.revision(), revision + 1);
		window.fail(error);
		assert_eq!(window.revision(), revision + 1);
		assert_eq!(window.line(), Some("kept"));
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
}
