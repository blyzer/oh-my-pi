//! Completion estimator for a running subagent (ADR 0056 D6 and D7, slice P2).
//!
//! Pure pieces only. [`parse_reply`] turns one probe reply into an
//! [`Estimate`], [`probe_delay`] is the backoff schedule, and [`run_probe`]
//! races one probe against an abort. Nothing here spawns a probe, opens a
//! journal or shows an estimate to anyone; P3 wires it. The probe is off unless
//! the `sv_task_completion_probe` convar is true (default false), and the P3
//! caller checks it before it starts one.
//!
//! A probe reply is data (D7). It is parsed by [`parse_reply`] and never
//! displayed unparsed: a reply that does not parse is dropped.

use std::{future::Future, time::Duration};

use omp_core::Str;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

/// Longest probe reply accepted, in bytes.
///
/// A stage of [`MAX_STAGE_CHARS`] plus a watch of [`MAX_WATCH_CHARS`]
/// characters is at most 1,680 bytes even when every character is a six-byte
/// JSON escape, which leaves room for the keys and the percentage.
pub const MAX_REPLY_BYTES: usize = 2048;

/// Longest `stage`, in characters (D7).
pub const MAX_STAGE_CHARS: usize = 80;

/// Longest `watch`, in characters (D7).
pub const MAX_WATCH_CHARS: usize = 200;

/// Largest `pct` (D7 allows 0 to 100).
pub const MAX_PCT: u8 = 100;

/// Delay before the first probe attempt, and the unit of the schedule.
pub const FIRST_DELAY: Duration = Duration::from_secs(30);

/// Longest delay between probe attempts.
pub const MAX_DELAY: Duration = Duration::from_secs(300);

/// One accepted probe reply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Estimate {
	/// Estimated completion, 0 to [`MAX_PCT`].
	pub pct:   u8,
	/// What the child is doing now: non-empty, at most [`MAX_STAGE_CHARS`]
	/// characters.
	pub stage: Str,
	/// What to watch for: at most [`MAX_WATCH_CHARS`] characters, possibly
	/// empty.
	pub watch: Str,
}

/// Why a probe reply was dropped.
#[derive(Debug, thiserror::Error)]
pub enum EstimateError {
	/// The reply held no text.
	#[error("probe reply is empty")]
	Empty,
	/// The reply is longer than [`MAX_REPLY_BYTES`].
	#[error("probe reply is {len} bytes, over the {MAX_REPLY_BYTES}-byte limit")]
	Oversized {
		/// The reply length in bytes.
		len: usize,
	},
	/// The reply has more than one line.
	#[error("probe reply spans more than one line")]
	NotOneLine,
	/// The line is not a JSON object with exactly `pct`, `stage` and `watch`.
	#[error("probe reply is not the expected JSON object")]
	Malformed {
		/// The decoder's error.
		#[source]
		source: serde_json::Error,
	},
	/// `pct` is outside 0 to [`MAX_PCT`].
	#[error("pct {pct} is outside 0..={MAX_PCT}")]
	PctOutOfRange {
		/// The rejected value.
		pct: i64,
	},
	/// `stage` is empty after trimming.
	#[error("stage is empty")]
	EmptyStage,
	/// A text field is over its length limit.
	#[error("{field} is {chars} characters, over the {max}-character limit")]
	TooLong {
		/// The field name.
		field: &'static str,
		/// Its length in characters.
		chars: usize,
		/// The limit it broke.
		max:   usize,
	},
	/// A text field holds a control character.
	#[error("{field} contains a control character")]
	ControlChar {
		/// The field name.
		field: &'static str,
	},
}

/// What the probe asked for, exactly: unknown keys are refused.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
	pct:   i64,
	stage: String,
	watch: String,
}

/// Parse one probe reply: a single JSON line
/// `{"pct":42,"stage":"…","watch":"…"}`.
///
/// Surrounding whitespace is ignored. Everything else is refused rather than
/// repaired: prose or a code fence around the object, a second line, a missing
/// or extra key, a non-integer or out-of-range `pct`, an over-long or
/// control-character field. Lengths count characters, not bytes.
///
/// # Errors
///
/// Returns the first [`EstimateError`] the reply earns.
pub fn parse_reply(reply: &str) -> Result<Estimate, EstimateError> {
	if reply.len() > MAX_REPLY_BYTES {
		return Err(EstimateError::Oversized { len: reply.len() });
	}
	let line = reply.trim();
	if line.is_empty() {
		return Err(EstimateError::Empty);
	}
	if line.contains(['\n', '\r']) {
		return Err(EstimateError::NotOneLine);
	}
	// A derived struct also accepts a JSON array (by position), so the object shape
	// is checked first; a map rejects arrays, scalars and null with the decoder's
	// own error.
	serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(line)
		.map_err(|source| EstimateError::Malformed { source })?;
	let raw: Reply =
		serde_json::from_str(line).map_err(|source| EstimateError::Malformed { source })?;
	let pct = u8::try_from(raw.pct)
		.ok()
		.filter(|pct| *pct <= MAX_PCT)
		.ok_or(EstimateError::PctOutOfRange { pct: raw.pct })?;
	let stage = raw.stage.trim();
	if stage.is_empty() {
		return Err(EstimateError::EmptyStage);
	}
	check_text("stage", stage, MAX_STAGE_CHARS)?;
	let watch = raw.watch.trim();
	check_text("watch", watch, MAX_WATCH_CHARS)?;
	Ok(Estimate { pct, stage: Str::from(stage), watch: Str::from(watch) })
}

fn check_text(field: &'static str, text: &str, max: usize) -> Result<(), EstimateError> {
	let chars = text.chars().count();
	if chars > max {
		return Err(EstimateError::TooLong { field, chars, max });
	}
	if text.chars().any(char::is_control) {
		return Err(EstimateError::ControlChar { field });
	}
	Ok(())
}

/// Delay before probe attempt `attempt` (0 is the first): [`FIRST_DELAY`]
/// doubled per attempt, capped at [`MAX_DELAY`]. No jitter, so the schedule is
/// a pure function of the attempt number; it never overflows.
#[must_use]
pub const fn probe_delay(attempt: u32) -> Duration {
	let Some(factor) = 1_u32.checked_shl(attempt) else {
		return MAX_DELAY;
	};
	let Some(delay) = FIRST_DELAY.checked_mul(factor) else {
		return MAX_DELAY;
	};
	if delay.as_secs() >= MAX_DELAY.as_secs() {
		MAX_DELAY
	} else {
		delay
	}
}

/// How one probe ended.
#[derive(Debug)]
pub enum ProbeOutcome {
	/// The reply parsed.
	Estimate(Estimate),
	/// The reply did not parse and is dropped, never shown.
	Dropped(EstimateError),
	/// `cancel` fired first; the in-flight probe was dropped.
	Aborted,
}

/// Run one probe and parse its reply, unless `cancel` fires first.
///
/// `probe` builds the probe future and is not called when `cancel` is already
/// cancelled. When `cancel` fires while the probe is in flight, the probe
/// future is dropped at once, which cancels whatever it was awaiting.
pub async fn run_probe<F, Fut>(cancel: &CancellationToken, probe: F) -> ProbeOutcome
where
	F: FnOnce() -> Fut + Send,
	Fut: Future<Output = String> + Send,
{
	if cancel.is_cancelled() {
		return ProbeOutcome::Aborted;
	}
	tokio::select! {
		biased;
		() = cancel.cancelled() => ProbeOutcome::Aborted,
		reply = probe() => match parse_reply(&reply) {
			Ok(estimate) => ProbeOutcome::Estimate(estimate),
			Err(error) => ProbeOutcome::Dropped(error),
		},
	}
}

#[cfg(test)]
mod tests {
	use std::{
		future,
		sync::{
			Arc,
			atomic::{AtomicBool, Ordering},
		},
		time::Duration,
	};

	use omp_con::Ctx;
	use tokio::sync::oneshot;
	use tokio_util::sync::CancellationToken;

	use super::{
		EstimateError, FIRST_DELAY, MAX_DELAY, MAX_REPLY_BYTES, MAX_STAGE_CHARS, MAX_WATCH_CHARS,
		ProbeOutcome, parse_reply, probe_delay, run_probe,
	};
	use crate::subagent::settings::SV_TASK_COMPLETION_PROBE;

	fn reply(pct: &str, stage: &str, watch: &str) -> String {
		format!(r#"{{"pct":{pct},"stage":"{stage}","watch":"{watch}"}}"#)
	}

	#[test]
	fn accepted_replies() {
		let stage_max = "s".repeat(MAX_STAGE_CHARS);
		let watch_max = "w".repeat(MAX_WATCH_CHARS);
		let stage_wide = "\u{1f600}".repeat(MAX_STAGE_CHARS);
		let cases: Vec<(&str, String, u8, &str, &str)> = vec![
			(
				"plain",
				reply("42", "running tests", "a flaky test"),
				42,
				"running tests",
				"a flaky test",
			),
			("zero", reply("0", "starting", ""), 0, "starting", ""),
			("hundred", reply("100", "done", "nothing"), 100, "done", "nothing"),
			("trailing newline", format!("{}\n", reply("7", "reading", "x")), 7, "reading", "x"),
			("surrounding space", format!("  {}\r\n", reply("7", "reading", "x")), 7, "reading", "x"),
			("trimmed fields", reply("7", " reading ", " x "), 7, "reading", "x"),
			("stage at the limit", reply("1", &stage_max, ""), 1, stage_max.as_str(), ""),
			("watch at the limit", reply("1", "s", &watch_max), 1, "s", watch_max.as_str()),
			("multibyte counts characters", reply("1", &stage_wide, ""), 1, stage_wide.as_str(), ""),
			(
				"whitespace around the number",
				r#"{ "pct" : 5 , "stage" : "s" , "watch" : "" }"#.to_owned(),
				5,
				"s",
				"",
			),
		];
		for (name, input, pct, stage, watch) in cases {
			let estimate = parse_reply(&input).unwrap_or_else(|error| panic!("{name}: {error}"));
			assert_eq!(estimate.pct, pct, "{name}: pct");
			assert_eq!(estimate.stage.as_str(), stage, "{name}: stage");
			assert_eq!(estimate.watch.as_str(), watch, "{name}: watch");
		}
	}

	#[test]
	fn dropped_replies() {
		type Check = fn(&EstimateError) -> bool;
		let pad = " ".repeat(MAX_REPLY_BYTES);
		let cases: Vec<(&str, String, Check)> = vec![
			("empty", String::new(), |e| matches!(e, EstimateError::Empty)),
			("blank", " \n\t ".to_owned(), |e| matches!(e, EstimateError::Empty)),
			(
				"oversized garbage",
				"x".repeat(MAX_REPLY_BYTES + 1),
				|e| matches!(e, EstimateError::Oversized { len } if *len == MAX_REPLY_BYTES + 1),
			),
			("oversized valid object", format!("{}{pad}", reply("1", "s", "")), |e| {
				matches!(e, EstimateError::Oversized { .. })
			}),
			("two lines", format!("{}\n{}", reply("1", "s", ""), reply("2", "s", "")), |e| {
				matches!(e, EstimateError::NotOneLine)
			}),
			(
				"pretty printed",
				"{\n\"pct\": 1,\n\"stage\": \"s\",\n\"watch\": \"\"\n}".to_owned(),
				|e| matches!(e, EstimateError::NotOneLine),
			),
			("prose", "I think it is about half done.".to_owned(), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("code fence", format!("```json {} ```", reply("1", "s", "")), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("prose before the object", format!("Sure: {}", reply("1", "s", "")), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("trailing text", format!("{} ok", reply("1", "s", "")), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("truncated", r#"{"pct":1,"stage":"s""#.to_owned(), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("array", "[1,\"s\",\"\"]".to_owned(), |e| matches!(e, EstimateError::Malformed { .. })),
			("null", "null".to_owned(), |e| matches!(e, EstimateError::Malformed { .. })),
			("missing pct", r#"{"stage":"s","watch":""}"#.to_owned(), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("missing watch", r#"{"pct":1,"stage":"s"}"#.to_owned(), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("extra key", r#"{"pct":1,"stage":"s","watch":"","eta":"5m"}"#.to_owned(), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("duplicate key", r#"{"pct":1,"pct":2,"stage":"s","watch":""}"#.to_owned(), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("fractional pct", reply("50.5", "s", ""), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("string pct", reply("\"50\"", "s", ""), |e| matches!(e, EstimateError::Malformed { .. })),
			("null pct", reply("null", "s", ""), |e| matches!(e, EstimateError::Malformed { .. })),
			("pct beyond i64", reply("99999999999999999999", "s", ""), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("numeric stage", r#"{"pct":1,"stage":5,"watch":""}"#.to_owned(), |e| {
				matches!(e, EstimateError::Malformed { .. })
			}),
			("negative pct", reply("-1", "s", ""), |e| {
				matches!(e, EstimateError::PctOutOfRange { pct: -1 })
			}),
			("pct over 100", reply("101", "s", ""), |e| {
				matches!(e, EstimateError::PctOutOfRange { pct: 101 })
			}),
			("huge pct", reply("9999999999999", "s", ""), |e| {
				matches!(e, EstimateError::PctOutOfRange { .. })
			}),
			("empty stage", reply("1", "", ""), |e| matches!(e, EstimateError::EmptyStage)),
			("blank stage", reply("1", "   ", ""), |e| matches!(e, EstimateError::EmptyStage)),
			("stage over the limit", reply("1", &"s".repeat(MAX_STAGE_CHARS + 1), ""), |e| {
				matches!(e, EstimateError::TooLong { field: "stage", chars: 81, max: 80 })
			}),
			("watch over the limit", reply("1", "s", &"w".repeat(MAX_WATCH_CHARS + 1)), |e| {
				matches!(e, EstimateError::TooLong { field: "watch", chars: 201, max: 200 })
			}),
			(
				"multibyte stage over the limit",
				reply("1", &"\u{1f600}".repeat(MAX_STAGE_CHARS + 1), ""),
				|e| matches!(e, EstimateError::TooLong { field: "stage", .. }),
			),
			("escape in stage", reply("1", "\\u001b[31mred", ""), |e| {
				matches!(e, EstimateError::ControlChar { field: "stage" })
			}),
			("newline in watch", reply("1", "s", "a\\nb"), |e| {
				matches!(e, EstimateError::ControlChar { field: "watch" })
			}),
		];
		for (name, input, check) in cases {
			match parse_reply(&input) {
				Ok(estimate) => panic!("{name}: accepted {estimate:?}"),
				Err(error) => assert!(check(&error), "{name}: wrong error {error:?}"),
			}
		}
	}

	#[test]
	fn backoff_schedule() {
		let secs = |attempt| probe_delay(attempt).as_secs();
		let schedule: Vec<u64> = (0..8).map(secs).collect();
		assert_eq!(schedule, [30, 60, 120, 240, 300, 300, 300, 300]);
		assert_eq!(probe_delay(0), FIRST_DELAY);
		assert_eq!(probe_delay(4), MAX_DELAY);
		// Past the shift width and at the integer limit: capped, no overflow.
		assert_eq!(probe_delay(31), MAX_DELAY);
		assert_eq!(probe_delay(32), MAX_DELAY);
		assert_eq!(probe_delay(u32::MAX), MAX_DELAY);
		// Never shrinks.
		let mut last = Duration::ZERO;
		for attempt in 0..70 {
			let delay = probe_delay(attempt);
			assert!(delay >= last, "attempt {attempt} shrank the delay");
			assert!(delay <= MAX_DELAY, "attempt {attempt} passed the cap");
			last = delay;
		}
	}

	#[tokio::test]
	async fn a_good_reply_is_an_estimate() {
		let cancel = CancellationToken::new();
		let outcome = run_probe(&cancel, || async { reply("55", "writing tests", "lint") }).await;
		match outcome {
			ProbeOutcome::Estimate(estimate) => {
				assert_eq!(estimate.pct, 55);
				assert_eq!(estimate.stage.as_str(), "writing tests");
			},
			other => panic!("expected an estimate, got {other:?}"),
		}
	}

	#[tokio::test]
	async fn a_bad_reply_is_dropped() {
		let cancel = CancellationToken::new();
		let outcome = run_probe(&cancel, || async { "about half".to_owned() }).await;
		assert!(
			matches!(outcome, ProbeOutcome::Dropped(EstimateError::Malformed { .. })),
			"got {outcome:?}"
		);
	}

	#[tokio::test]
	async fn a_cancelled_token_never_starts_the_probe() {
		let cancel = CancellationToken::new();
		cancel.cancel();
		let started = Arc::new(AtomicBool::new(false));
		let flag = Arc::clone(&started);
		let outcome = run_probe(&cancel, move || {
			flag.store(true, Ordering::SeqCst);
			async { reply("1", "s", "") }
		})
		.await;
		assert!(matches!(outcome, ProbeOutcome::Aborted), "got {outcome:?}");
		assert!(!started.load(Ordering::SeqCst), "the probe was built after the abort");
	}

	/// Sets its flag when the probe future that owns it is dropped.
	struct DropFlag(Arc<AtomicBool>);

	impl Drop for DropFlag {
		fn drop(&mut self) {
			self.0.store(true, Ordering::SeqCst);
		}
	}

	#[tokio::test]
	async fn abort_cancels_an_in_flight_probe() {
		let cancel = CancellationToken::new();
		let dropped = Arc::new(AtomicBool::new(false));
		let (started_tx, started_rx) = oneshot::channel();
		let guard = DropFlag(Arc::clone(&dropped));
		let token = cancel.clone();
		let task = tokio::spawn(async move {
			run_probe(&token, move || async move {
				let _guard = guard;
				started_tx.send(()).expect("test holds the receiver");
				// A probe that never answers: only the abort can end it.
				future::pending::<String>().await
			})
			.await
		});
		started_rx.await.expect("the probe started");
		assert!(!dropped.load(Ordering::SeqCst), "the probe is still in flight");
		cancel.cancel();
		let outcome = tokio::time::timeout(Duration::from_secs(5), task)
			.await
			.expect("the abort ended the run")
			.expect("the run did not panic");
		assert!(matches!(outcome, ProbeOutcome::Aborted), "got {outcome:?}");
		assert!(dropped.load(Ordering::SeqCst), "the in-flight probe future was dropped");
	}

	#[test]
	fn the_probe_convar_is_off_by_default() {
		assert!(!SV_TASK_COMPLETION_PROBE.get(&Ctx::new()));
	}
}
