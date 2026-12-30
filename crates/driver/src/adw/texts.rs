//! Keeps the free text of a run out of its journal (ADR 0053 D6-G13 item 11).
//!
//! Before a record is appended, its texts are sealed into the evidence store
//! and the record gets references. When a protection is missing the text is not
//! written anywhere, the reference says why, and the run goes on with the text
//! in memory.

use std::{
	error::Error as StdError,
	fmt::Write as _,
	path::PathBuf,
	sync::Arc,
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use omp_adw::{Phase, ReplayEvent, SelectedInput};
use omp_core::{Str, Ulid, sf};
use omp_journal::{
	cleanup::{self, Cleaner},
	evidence::{EvidenceReference, NotStored, TextKind, TextRef, TextState},
	failure::{FEEDBACK_GATES, FEEDBACK_NOT_KEPT, FEEDBACK_STORED, FailureFacts, is_legacy},
	retention::{RetentionError, RetentionRecord, RetentionStart},
	runlog::{CriterionRecord, PhaseSettle, RunLog, RunRecord, SettleStatus},
};
use parking_lot::Mutex;

use super::{
	PhaseResult, PhaseSpec,
	evidence::{EvidenceStore, Resolution, TextPlace, wholly_confined},
	key_provider::KeyProvider,
	records_to_replay_events,
	remote::SV_ADW_EVIDENCE_DAYS,
};

/// How often a host that waits for a phase looks whether the limit has passed.
/// A long timer can stand still while the machine sleeps.
const TICK: Duration = Duration::from_mins(10);

/// The clock in Unix milliseconds, or `None` when it cannot be read.
pub type Clock = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

/// A text of one attempt, in the memory of the process that judged it.
#[derive(Clone)]
pub struct RunText {
	/// The phase.
	pub phase:   Str,
	/// The attempt.
	pub attempt: u32,
	/// What the text is.
	pub kind:    TextKind,
	/// The text. It is not checked for secrets.
	pub text:    Str,
}

/// The texts that a run has judged so far.
pub type TextCollector = Arc<Mutex<Vec<RunText>>>;

/// What a host offers for the evidence of its runs.
#[derive(Clone)]
pub struct EvidenceConfig {
	/// The approved source of the key. Without one no text is stored.
	pub keys:    Option<Arc<dyn KeyProvider>>,
	/// How long the evidence of a new run is kept. `None` when the setting has
	/// no valid value: then no text is stored.
	pub period:  Option<Duration>,
	/// The clock.
	pub clock:   Clock,
	/// Gets a copy of each text that this process judges, for an export at the
	/// end of the run. `None` unless the person asked for one.
	pub judged:  Option<TextCollector>,
	/// Whether something outside the sandbox appeared while the attempt ran
	/// that its dispatch calls confined. Nothing of it is stored then.
	pub exposed: bool,
}

impl Default for EvidenceConfig {
	/// Stores nothing.
	fn default() -> Self {
		Self {
			keys:    None,
			period:  None,
			clock:   Arc::new(system_clock),
			judged:  None,
			exposed: false,
		}
	}
}

/// The clock of the system.
#[must_use]
pub fn system_clock() -> Option<u64> {
	let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
	u64::try_from(elapsed.as_millis()).ok()
}

/// How long `sv_adw_evidence_days` lets the evidence of a new run live, or
/// `None` when it is no whole number from 1 to 30.
#[must_use]
pub fn evidence_period(con: &omp_con::Ctx) -> Option<Duration> {
	let days = SV_ADW_EVIDENCE_DAYS.get(con);
	if (1..=30).contains(&days) {
		return Some(Duration::from_hours(24 * u64::from(days)));
	}
	tracing::warn!(
		target: "omp::adw::evidence",
		"sv_adw_evidence_days must be a whole number from 1 to 30; no feedback is stored"
	);
	None
}

/// A verification phase that has to run again after an attempt whose correction
/// is lost.
#[derive(Clone, Debug)]
pub struct FreshGate {
	/// The phase.
	pub phase:  Phase,
	/// How it runs.
	pub spec:   PhaseSpec,
	/// What it consumed when it passed.
	pub inputs: Vec<SelectedInput>,
}

/// One text on its way into the store.
pub(super) struct Draft {
	pub(super) kind:      TextKind,
	pub(super) criterion: Option<u32>,
	pub(super) index:     u32,
	pub(super) text:      String,
}

impl Draft {
	/// The one text of an error or of a command.
	pub(super) fn detail(text: impl Into<String>) -> Self {
		Self { kind: TextKind::Detail, criterion: None, index: 0, text: text.into() }
	}
}

/// Everything that storing needs, with no borrow of the journal: the credential
/// store can block, so it is asked on a thread of its own.
pub(super) struct Job {
	private: Option<Private>,
	texts:   Vec<(TextPlace, String)>,
}

struct Private {
	runs:      PathBuf,
	run:       Ulid,
	run_start: omp_journal::EntryId,
	start:     Option<RetentionStart>,
	config:    EvidenceConfig,
	records:   Vec<RunRecord>,
	now_ms:    u64,
}

impl Job {
	pub(super) fn new(
		log: &RunLog,
		config: &EvidenceConfig,
		phase: &str,
		attempt: u32,
		drafts: Vec<Draft>,
	) -> Self {
		if let Some(judged) = &config.judged {
			judged.lock().extend(drafts.iter().map(|draft| RunText {
				phase: Str::new(phase),
				attempt,
				kind: draft.kind,
				text: Str::new(&draft.text),
			}));
		}
		let texts: Vec<_> = drafts
			.into_iter()
			.map(|draft| {
				let place = TextPlace {
					phase: Str::new(phase),
					attempt,
					kind: draft.kind,
					criterion: draft.criterion,
					index: draft.index,
				};
				(place, draft.text)
			})
			.collect();
		let private = (!texts.is_empty())
			.then(|| Held::new(log, config))
			.flatten()
			.map(|held| {
				let now_ms = held.now_ms();
				Private {
					runs: held.runs,
					run: held.run,
					run_start: log.start_entry(),
					start: log.retention_start(now_ms),
					config: held.config,
					records: log.records().to_vec(),
					now_ms,
				}
			});
		Self { private, texts }
	}

	/// Stores the texts and gives their references, in order. Every stored text
	/// is on the disk when this returns.
	pub(super) async fn keep(self) -> Vec<TextRef> {
		let Self { private, texts } = self;
		if texts.is_empty() {
			return Vec::new();
		}
		let places: Vec<_> = texts.iter().map(|(place, _)| place.clone()).collect();
		let none = |cause| places.iter().map(|place| place.not_stored(cause)).collect();
		let Some(private) = private else {
			return none(NotStored::NoRetentionRecord);
		};
		let stored = tokio::task::spawn_blocking(move || match private.open() {
			Ok(store) => Ok(texts
				.iter()
				.map(|(place, text)| {
					store
						.put(place, text, &private.records, private.now_ms)
						.unwrap_or_else(|error| place.not_stored(error.cause()))
				})
				.collect()),
			Err(cause) => Err(cause),
		})
		.await;
		match stored {
			Ok(Ok(texts)) => texts,
			Ok(Err(cause)) => none(cause),
			Err(_) => none(NotStored::PutFailed),
		}
	}
}

impl Private {
	/// The store, with the retention record on the disk before the first text.
	fn open(&self) -> Result<EvidenceStore, NotStored> {
		if self.config.exposed || !wholly_confined(&self.records) {
			return Err(NotStored::NotConfined);
		}
		let keys = self.config.keys.clone().ok_or(NotStored::NoKey)?;
		let start = self.start.ok_or(NotStored::NoRetentionRecord)?;
		let record = match RetentionRecord::read(&self.runs, self.run) {
			Err(RetentionError::Missing) => {
				let period = self.config.period.ok_or(NotStored::NoRetentionRecord)?;
				// Asked first, so that no period begins with nothing stored.
				keys.active_key().map_err(|_| NotStored::NoKey)?;
				RetentionRecord::create(&self.runs, self.run, self.run_start, start, period)
			},
			record => record,
		}
		.map_err(|_| NotStored::NoRetentionRecord)?;
		let (RetentionStart::FirstStorage { dispatch, .. }
		| RetentionStart::Dispatch(dispatch)
		| RetentionStart::RunStart(dispatch)) = start;
		if !record.is_anchored_at(dispatch) && !record.is_anchored_at(self.run_start) {
			return Err(NotStored::NoRetentionRecord);
		}
		EvidenceStore::open(&self.runs, self.run, Some(keys)).map_err(|error| error.cause())
	}
}

/// The evidence of a run whose journal this process holds.
pub(super) struct Held {
	runs:    PathBuf,
	run:     Ulid,
	last_ms: u64,
	config:  EvidenceConfig,
}

impl Held {
	pub(super) fn new(log: &RunLog, config: &EvidenceConfig) -> Option<Self> {
		Some(Self {
			runs:    log.path().parent()?.to_path_buf(),
			run:     log.run_id().parse().ok()?,
			last_ms: log.last_ms(),
			config:  config.clone(),
		})
	}

	/// The later of the clock and the last entry, so a clock that steps back
	/// gives no longer period.
	fn now_ms(&self) -> u64 {
		(self.config.clock)().unwrap_or(0).max(self.last_ms)
	}

	fn cleaner(&self) -> Cleaner<'_> {
		Cleaner::new(&self.runs, (self.config.clock)())
	}

	/// Removes the stored texts before a phase that omp does not confine, and
	/// says whether none is left. While one is, no such phase may start.
	#[must_use]
	pub(super) fn remove(&self) -> bool {
		match self.cleaner().remove_held(self.run, self.last_ms) {
			Ok(0) => return true,
			Ok(left) => tracing::warn!(
				target: "omp::adw::evidence",
				run = %self.run,
				left,
				"stored evidence could not be removed"
			),
			Err(error) => tracing::warn!(
				target: "omp::adw::evidence",
				run = %self.run,
				%error,
				"stored evidence could not be removed"
			),
		}
		false
	}

	/// Removes the stored texts when the limit has passed.
	pub(super) fn release(&self) {
		if let Err(error) = self.cleaner().release_held(self.run, self.last_ms) {
			tracing::warn!(
				target: "omp::adw::evidence",
				run = %self.run,
				%error,
				"evidence could not be released at its limit"
			);
		}
	}

	fn wait(&self) -> Duration {
		RetentionRecord::read(&self.runs, self.run)
			.ok()
			.and_then(|record| cleanup::standing(&self.runs, &record).ok())
			.and_then(|standing| standing.limit_ms.checked_sub(self.now_ms()))
			.filter(|left| *left != 0)
			.map_or(TICK, |left| Duration::from_millis(left).min(TICK))
	}

	/// Waits for `work` and releases the evidence at its limit meanwhile.
	pub(super) async fn during<T>(self, work: impl Future<Output = T>) -> T {
		tokio::pin!(work);
		loop {
			tokio::select! {
				biased;
				done = &mut work => return done,
				() = tokio::time::sleep(self.wait()) => self.release(),
			}
		}
	}
}

/// The settle of `result` without its texts, and the texts.
pub(super) fn settle(phase: &str, attempt: u32, result: &PhaseResult) -> (PhaseSettle, Vec<Draft>) {
	let mut drafts = Vec::new();
	let facts = result.facts.as_deref();
	let typed = facts.is_some_and(|facts| facts.correction().is_some());
	let feedback = if result.reason.is_some() || result.feedback.is_empty() {
		result.feedback.clone()
	} else if typed {
		Str::new_static(
			facts
				.and_then(|facts| facts.host)
				.map_or(FEEDBACK_GATES, |host| host.sentence()),
		)
	} else {
		drafts.push(Draft {
			kind:      TextKind::Feedback,
			criterion: None,
			index:     0,
			text:      result.feedback.to_string(),
		});
		Str::new_static(FEEDBACK_NOT_KEPT)
	};
	let criteria = result
		.criteria
		.clone()
		.map(|criteria| without_texts(criteria, &[], &mut drafts));
	let settle = PhaseSettle {
		phase: Str::new(phase),
		attempt,
		status: if result.accepted {
			SettleStatus::Accepted
		} else {
			SettleStatus::Rejected
		},
		feedback,
		verdict: result.verdict.clone(),
		independent: result.independent,
		independence: result.independence,
		reason: result.reason.clone(),
		criteria,
		confidence: result.confidence,
		probability: result.probability,
		texts: Vec::new(),
		facts: result.facts.clone(),
	};
	(settle, drafts)
}

/// Puts the references into `settle`.
pub(super) fn refer(settle: &mut PhaseSettle, texts: Vec<TextRef>) {
	if texts
		.iter()
		.any(|text| text.kind == TextKind::Feedback && matches!(text.state, TextState::Stored { .. }))
	{
		settle.feedback = Str::new_static(FEEDBACK_STORED);
	}
	settle.texts = texts;
}

/// Takes out of `criteria` what a judge wrote: every id that is not in
/// `declared` and every reference that the host did not resolve.
pub fn without_texts(
	criteria: Vec<CriterionRecord>,
	declared: &[Str],
	drafts: &mut Vec<Draft>,
) -> Vec<CriterionRecord> {
	criteria
		.into_iter()
		.zip(0..)
		.map(|(mut criterion, place)| {
			if !criterion.id.is_empty() && !declared.contains(&criterion.id) {
				let id = std::mem::take(&mut criterion.id);
				drafts.push(Draft {
					kind:      TextKind::CriterionId,
					criterion: Some(place),
					index:     0,
					text:      id.to_string(),
				});
			}
			for (evidence, index) in criterion.evidence.iter_mut().zip(0..) {
				if !evidence.resolved && !evidence.reference.is_empty() {
					let reference = std::mem::take(&mut evidence.reference);
					drafts.push(Draft {
						kind: TextKind::Reference,
						criterion: Some(place),
						index,
						text: reference.to_string(),
					});
				}
			}
			criterion
		})
		.collect()
}

/// The text of `error` with its causes.
pub(super) fn error_text(error: &dyn StdError) -> String {
	// lintx-allow: error-format the text goes sealed into the evidence store
	let mut text = error.to_string();
	let mut source = error.source();
	while let Some(cause) = source {
		// lintx-allow: error-format the text goes sealed into the evidence store
		let _ = write!(text, "\n{cause}");
		source = cause.source();
	}
	text
}

/// Why the feedback of a rejection cannot be given to the next attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::Display, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum Lost {
	/// The limit has passed.
	Expired,
	/// The store does not hold it.
	Missing,
	/// It was never stored.
	NotStored,
	/// The key cannot be read now.
	Locked,
	/// The bytes are not the ones that were stored.
	Damaged,
}

/// What takes the place of a correction that is lost. Only words of the host
/// are in it, and nothing about what the lost text could have said.
fn notice(phase: &str, attempt: u32, cause: Lost) -> Str {
	sf!(
		"Notice of omp, written by no reviewer.\nphase: `{phase}`\nrejected attempt: \
		 {attempt}\nprevious feedback: unavailable\ncause: {cause}\nThe reason of the rejection is \
		 not known, so do not assume one. Compare the work with the whole task. Every mandatory \
		 gate runs again after this attempt."
	)
}

/// A rejection whose text cannot be read.
pub(super) struct LostText {
	/// The phase that was rejected.
	pub(super) phase:  Str,
	/// What stands in for the correction.
	pub(super) notice: Str,
	pub(super) cause:  Lost,
}

/// The replay events of a journal with the corrections that they carry.
pub(super) struct Replayed {
	pub(super) events: Vec<ReplayEvent>,
	/// The rejections whose text is lost and whose phase was not accepted since.
	pub(super) lost:   Vec<LostText>,
}

/// Reads the corrections of the rejections in `records` back.
pub(super) async fn replayed(
	log: &RunLog,
	config: &EvidenceConfig,
	records: &[RunRecord],
) -> Replayed {
	let mut events = records_to_replay_events(records);
	let mut lost: Vec<LostText> = Vec::new();
	let held = Held::new(log, config);
	let settles = records.iter().filter_map(|record| match record {
		RunRecord::Settle(settle) => Some(settle),
		_ => None,
	});
	let corrections = events.iter_mut().filter_map(|event| match event {
		ReplayEvent::Settle { feedback, .. } => Some(feedback),
		_ => None,
	});
	for (settle, correction) in settles.zip(corrections) {
		if settle.status == SettleStatus::Accepted {
			lost.retain(|lost| lost.phase != settle.phase);
			continue;
		}
		if settle.reason.is_some() {
			continue;
		}
		if let Some(typed) = settle.facts.as_deref().and_then(FailureFacts::correction) {
			*correction = typed;
			continue;
		}
		let Some(text) = settle
			.texts
			.iter()
			.find(|text| text.kind == TextKind::Feedback)
		else {
			continue;
		};
		let read = match (&held, text.state) {
			(_, TextState::NotStored { cause: NotStored::Expired }) => Err(Lost::Expired),
			(_, TextState::NotStored { .. }) => Err(Lost::NotStored),
			(None, _) => Err(Lost::Missing),
			(Some(held), _) => held.read(&settle.phase, settle.attempt, text.clone()).await,
		};
		match read {
			Ok(text) => *correction = text,
			Err(cause) => {
				*correction = notice(&settle.phase, settle.attempt, cause);
				lost.push(LostText { phase: settle.phase.clone(), notice: correction.clone(), cause });
			},
		}
	}
	Replayed { events, lost }
}

impl Held {
	async fn read(&self, phase: &Str, attempt: u32, text: TextRef) -> Result<Str, Lost> {
		let (runs, run, now_ms) = (self.runs.clone(), self.run, self.now_ms());
		let (keys, phase) = (self.config.keys.clone(), phase.clone());
		tokio::task::spawn_blocking(move || {
			let store = EvidenceStore::open(&runs, run, keys).map_err(|_| Lost::Missing)?;
			let limit_ms = store.record().limit_ms();
			let reference = EvidenceReference::new(run, phase, attempt, limit_ms, text);
			match store.resolve(&reference, now_ms) {
				Ok(Resolution::Text(text)) => Ok(Str::new(text.expose())),
				Ok(Resolution::Expired { .. }) => Err(Lost::Expired),
				Ok(Resolution::Missing) => Err(Lost::Missing),
				Ok(Resolution::NotStored(_)) => Err(Lost::NotStored),
				Ok(Resolution::Locked(_)) => Err(Lost::Locked),
				Ok(Resolution::Damaged) | Err(_) => Err(Lost::Damaged),
			}
		})
		.await
		.unwrap_or(Err(Lost::Missing))
	}
}

/// What the person who resumes is told about a lost correction.
pub(super) fn person_notice(notice: &Str, cause: Lost) -> Str {
	let advice = match cause {
		Lost::Locked => {
			"\nUnlock the credential store of this system and resume again to use the feedback."
		},
		Lost::Damaged => {
			"\nThe stored text was changed. Look at who can write to the data directory."
		},
		Lost::Expired | Lost::Missing | Lost::NotStored => "",
	};
	sf!("{notice}{advice}")
}

/// Gives an old run its retention record when it is resumed, with the time of
/// its first dispatch as the start, so that it gets no new period.
pub(super) fn date_old_run(log: &RunLog, config: &EvidenceConfig, records: &[RunRecord]) {
	if !records.iter().any(is_legacy) {
		return;
	}
	if let Some(held) = Held::new(log, config)
		&& let Some(period) = config.period
		&& let Some(start) = log.retention_start(held.now_ms())
		&& let Err(error) =
			RetentionRecord::create(&held.runs, held.run, log.start_entry(), start, period)
	{
		tracing::warn!(
			target: "omp::adw::evidence",
			run = %held.run,
			%error,
			"an old run has no retention record"
		);
	}
}
