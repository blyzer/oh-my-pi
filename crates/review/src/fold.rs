//! The fold of review events into sessions (ADR 0082 S4).
//!
//! [`fold`] is pure and deterministic: no clock, no randomness, and the same
//! events give byte-equal sessions after serde. Its only input is the events,
//! in journal order. Before the transition table is consulted it refuses an
//! event for an unknown session or after close, an event bound to other
//! revisions than its session's target, and a conflicting duplicate; an
//! identical duplicate is ignored and counted. [`fold`] documents the order of
//! these checks.
//!
//! Duplicate keys: the session for `opened` and `closed`, the finding id for
//! `finding.recorded`, (finding id, `from`, `to`) for `finding.transitioned`,
//! (session, file path) for `coverage.recorded`, and the whole payload for
//! `disposition.decided`. A decision is a duplicate while its session is open
//! only when it equals the session's latest decision, so Revise, Publish,
//! Revise folds as Revise; once the session is closed, a decision equal to any
//! earlier one of the session is a duplicate.

use thiserror::Error;

use crate::{
	CoverageRecorded, DispositionDecided, Finding, FindingId, FindingPublication, FindingRecorded,
	FindingState, FindingTransitioned, Guard, GuardContext, Recorded, ReviewBinding, ReviewCoverage,
	ReviewDisposition, ReviewEvent, ReviewSession, ReviewSessionId, SessionClosed, SessionOpened,
	SessionOutcome, StateSetter, TransitionError, can_become,
	transition::{predecessor_equal, session_base},
};

/// One session as the fold leaves it.
#[derive(Clone, Debug, PartialEq)]
pub struct FoldedSession {
	/// The session with its findings, coverage and disposition.
	pub session:    ReviewSession,
	/// How it ended, or `None` while it has no `closed`.
	pub outcome:    Option<SessionOutcome>,
	/// Whether the run left it unclosed. [`fold`] always sets `false`; the
	/// driver's read side, which sees the run's other records, sets it.
	pub orphaned:   bool,
	/// How many identical duplicate events were ignored.
	pub duplicates: u32,
}

/// The sessions of a fold input, in the order of their `opened` events.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReviewFold {
	/// One entry per opened session.
	pub sessions:     Vec<FoldedSession>,
	/// The accepted `finding.recorded` events in journal order, with when each
	/// was recorded and moved. Internal: it gives the R5 reads the journal
	/// order across sessions (S4 R5 "Governing record" and "Predecessor").
	pub(crate) order: Vec<RecordOrder>,
}

/// When the fold accepted one finding and its transition, as positions in
/// one count of the accepted `finding.recorded` and `finding.transitioned`
/// events. An ignored duplicate takes no position.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordOrder {
	/// The finding.
	pub finding:      FindingId,
	/// The position of its `finding.recorded`.
	pub recorded:     usize,
	/// The position of its `finding.transitioned`; `None` while it is
	/// `Open`. Every state but `Open` is terminal, so there is at most one.
	pub transitioned: Option<usize>,
}

impl ReviewFold {
	/// The folded session with this id.
	pub fn session(&self, id: &ReviewSessionId) -> Option<&FoldedSession> {
		self.sessions.iter().find(|folded| folded.session.id == *id)
	}
}

/// Why the fold refuses an event.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum FoldError {
	/// The event names a session that has not opened.
	#[error("an event names a session that has not opened")]
	UnknownSession,
	/// The event follows its session's `closed`.
	#[error("an event follows its session's close")]
	AfterClose,
	/// The event is bound to other revisions than its session's target.
	#[error("an event is bound to other revisions than its session's target")]
	BindingMismatch,
	/// The event repeats a key with another payload.
	#[error("an event repeats a key with another payload")]
	Conflict,
	/// A transition's `from` is not the finding's folded state.
	#[error("a transition's from is not the finding's folded state")]
	StaleFrom,
	/// A transition names a finding its session does not hold.
	#[error("a transition names a finding its session does not hold")]
	UnknownFinding,
	/// The transition table forbids the move, or a finding is recorded in a
	/// state other than `Known(Open)`.
	#[error("the transition table forbids the move")]
	IllegalTransition,
	/// A recorded finding is neither fresh nor carried into its session.
	#[error("a recorded finding is neither fresh nor carried into its session")]
	TargetMismatch,
	/// The table allows the move but its guard does not hold.
	#[error("guard {0:?} does not hold")]
	GuardRefused(Guard),
	/// A fresh finding's publication is not `Known(Local)` or `Known(Reviewed)`.
	#[error("a fresh finding's publication is not local or reviewed")]
	FreshPublication,
	/// A carried finding's publication is not its predecessor's, mapped.
	#[error("a carried finding's publication is not its predecessor's")]
	PublicationMismatch,
}

impl From<TransitionError> for FoldError {
	fn from(error: TransitionError) -> Self {
		match error {
			TransitionError::IllegalTransition { .. } => Self::IllegalTransition,
			TransitionError::TargetMismatch => Self::TargetMismatch,
			TransitionError::GuardRefused(guard) => Self::GuardRefused(guard),
		}
	}
}

/// The publication a carried copy must hold: its predecessor's, except that
/// `ApprovedForPublication` becomes `Reviewed`, because an approval is bound
/// to its revision (B6). `Published` and `Unknown` are kept.
pub fn carried_publication(
	predecessor: &Recorded<FindingPublication>,
) -> Recorded<FindingPublication> {
	match predecessor {
		Recorded::Known(FindingPublication::ApprovedForPublication) => {
			Recorded::Known(FindingPublication::Reviewed)
		},
		kept => kept.clone(),
	}
}

/// Folds events, in journal order, into sessions.
///
/// Each event is checked in this order, and the first check that applies
/// decides:
///
/// 1. Unknown session: an event whose session has not opened is refused
///    ([`FoldError::UnknownSession`]).
/// 2. Duplicate: an event identical to a folded one with the same key is
///    ignored and counted, even after close; the same key with another payload
///    is refused ([`FoldError::Conflict`]). A decision repeats only its
///    session's latest decision while the session is open, and any earlier
///    decision of the session once it is closed.
/// 3. After close: any other event for a closed session is refused
///    ([`FoldError::AfterClose`]).
/// 4. Binding: an event bound to other revisions than its session's target is
///    refused ([`FoldError::BindingMismatch`]).
/// 5. A transition's finding must exist ([`FoldError::UnknownFinding`]) and its
///    `from` must be the folded state ([`FoldError::StaleFrom`]).
/// 6. The transition table, its guards and the publication rules.
///
/// # Errors
///
/// [`FoldError`] for the first event the fold refuses.
pub fn fold<'a>(
	events: impl IntoIterator<Item = &'a ReviewEvent>,
) -> Result<ReviewFold, FoldError> {
	let mut folder = Folder::default();
	for event in events {
		folder.apply(event)?;
	}
	Ok(ReviewFold {
		sessions: folder.slots.into_iter().map(|slot| slot.folded).collect(),
		order:    folder.order,
	})
}

/// One session while it is folded, with what its duplicate checks need.
struct Slot {
	folded:  FoldedSession,
	opened:  SessionOpened,
	binding: ReviewBinding,
	closed:  Option<SessionClosed>,
}

/// The fold's state: the sessions in `opened` order, the logs of folded
/// events the duplicate keys are checked against, and the order of the
/// accepted findings and transitions.
#[derive(Default)]
struct Folder {
	slots:        Vec<Slot>,
	recorded:     Vec<FindingRecorded>,
	transitioned: Vec<FindingTransitioned>,
	coverage:     Vec<CoverageRecorded>,
	decided:      Vec<DispositionDecided>,
	order:        Vec<RecordOrder>,
	/// The next position for an accepted `finding.recorded` or
	/// `finding.transitioned`.
	position:     usize,
}

/// The first folded event with the same key: `Ok(true)` when it is the same
/// event, so this one is a duplicate; `Conflict` when its payload differs.
fn repeated<T: PartialEq>(
	log: &[T],
	event: &T,
	same_key: impl Fn(&T) -> bool,
) -> Result<bool, FoldError> {
	match log.iter().find(|earlier| same_key(earlier)) {
		None => Ok(false),
		Some(earlier) if earlier == event => Ok(true),
		Some(_) => Err(FoldError::Conflict),
	}
}

impl Folder {
	fn apply(&mut self, event: &ReviewEvent) -> Result<(), FoldError> {
		match event {
			ReviewEvent::SessionOpened(opened) => self.open(opened),
			ReviewEvent::FindingRecorded(recorded) => self.record(recorded),
			ReviewEvent::FindingTransitioned(moved) => self.transition(moved),
			ReviewEvent::CoverageRecorded(covered) => self.cover(covered),
			ReviewEvent::DispositionDecided(decided) => self.decide(decided),
			ReviewEvent::SessionClosed(closed) => self.close(closed),
		}
	}

	fn index(&self, id: &ReviewSessionId) -> Result<usize, FoldError> {
		self
			.slots
			.iter()
			.position(|slot| slot.opened.session == *id)
			.ok_or(FoldError::UnknownSession)
	}

	/// Takes the next position for an accepted finding event.
	const fn next_position(&mut self) -> usize {
		let position = self.position;
		self.position = position.saturating_add(1);
		position
	}

	/// Counts an ignored duplicate against the session at `at`.
	fn count_duplicate(&mut self, at: usize) {
		let duplicates = &mut self.slots[at].folded.duplicates;
		*duplicates = duplicates.saturating_add(1);
	}

	/// The session at `at` is open and the event is bound to its target.
	fn live(&self, at: usize, binding: &ReviewBinding) -> Result<(), FoldError> {
		let slot = &self.slots[at];
		if slot.closed.is_some() {
			return Err(FoldError::AfterClose);
		}
		if slot.binding != *binding {
			return Err(FoldError::BindingMismatch);
		}
		Ok(())
	}

	/// The guards' view of the session at `at`: the sessions opened before it,
	/// as folded so far, so guard P sees only earlier records.
	fn context(&self, at: usize) -> GuardContext<'_> {
		let earlier = self.slots[..at]
			.iter()
			.map(|slot| &slot.folded.session)
			.collect();
		GuardContext::for_session(&self.slots[at].folded.session, earlier)
	}

	/// The predecessor of a carried copy in the session at `at`: the P-equal
	/// record in the latest earlier session with the same base, the last of
	/// several in journal order (S4 R5 "Predecessor").
	fn predecessor(&self, at: usize, record: &Finding) -> Option<&Finding> {
		let base = session_base(&self.slots[at].folded.session)?;
		self.slots[..at]
			.iter()
			.rev()
			.map(|slot| &slot.folded.session)
			.filter(|session| session_base(session) == Some(base))
			.find_map(|session| {
				session
					.findings
					.iter()
					.rev()
					.find(|held| predecessor_equal(held, record))
			})
	}

	fn open(&mut self, opened: &SessionOpened) -> Result<(), FoldError> {
		if let Ok(at) = self.index(&opened.session) {
			if self.slots[at].opened == *opened {
				self.count_duplicate(at);
				return Ok(());
			}
			return Err(FoldError::Conflict);
		}
		let (base, head) = opened.target.endpoints();
		let binding = ReviewBinding { baseline: base.clone(), candidate: head.clone() };
		let session = ReviewSession::open(
			opened.session.clone(),
			opened.target.clone(),
			opened.reviewers.clone(),
		);
		self.slots.push(Slot {
			folded: FoldedSession { session, outcome: None, orphaned: false, duplicates: 0 },
			opened: opened.clone(),
			binding,
			closed: None,
		});
		Ok(())
	}

	fn record(&mut self, recorded: &FindingRecorded) -> Result<(), FoldError> {
		let at = self.index(&recorded.session)?;
		if repeated(&self.recorded, recorded, |earlier| earlier.finding.id == recorded.finding.id)? {
			self.count_duplicate(at);
			return Ok(());
		}
		self.live(at, &recorded.binding)?;
		let finding = &recorded.finding;
		if !matches!(finding.state, Recorded::Known(FindingState::Open)) {
			return Err(FoldError::IllegalTransition);
		}
		match can_become(None, &FindingState::Open, finding, &self.context(at))? {
			// Fresh: only a local or reviewed value; never an approval.
			StateSetter::Reviewer => {
				if !matches!(
					finding.publication,
					Recorded::Known(FindingPublication::Local | FindingPublication::Reviewed)
				) {
					return Err(FoldError::FreshPublication);
				}
			},
			// Carried: the predecessor's value, mapped.
			StateSetter::Revalidation => {
				let predecessor = self
					.predecessor(at, finding)
					.ok_or(FoldError::TargetMismatch)?;
				if finding.publication != carried_publication(&predecessor.publication) {
					return Err(FoldError::PublicationMismatch);
				}
			},
			StateSetter::HumanOrApproval | StateSetter::ReReview => {
				return Err(FoldError::IllegalTransition);
			},
		}
		self.recorded.push(recorded.clone());
		self.slots[at].folded.session.findings.push(finding.clone());
		let position = self.next_position();
		self.order.push(RecordOrder {
			finding:      finding.id.clone(),
			recorded:     position,
			transitioned: None,
		});
		Ok(())
	}

	fn transition(&mut self, moved: &FindingTransitioned) -> Result<(), FoldError> {
		let at = self.index(&moved.session)?;
		let same_key = |earlier: &FindingTransitioned| {
			earlier.finding == moved.finding && earlier.from == moved.from && earlier.to == moved.to
		};
		if repeated(&self.transitioned, moved, same_key)? {
			self.count_duplicate(at);
			return Ok(());
		}
		self.live(at, &moved.binding)?;
		let findings = &self.slots[at].folded.session.findings;
		let position = findings
			.iter()
			.position(|held| held.id == moved.finding)
			.ok_or(FoldError::UnknownFinding)?;
		// Compare-and-set: `from` must be the folded state.
		if findings[position].state.known() != Some(&moved.from) {
			return Err(FoldError::StaleFrom);
		}
		can_become(Some(&moved.from), &moved.to, &findings[position], &self.context(at))?;
		self.slots[at].folded.session.findings[position].state = Recorded::Known(moved.to.clone());
		self.transitioned.push(moved.clone());
		let moved_at = self.next_position();
		if let Some(order) = self
			.order
			.iter_mut()
			.find(|order| order.finding == moved.finding)
		{
			order.transitioned = Some(moved_at);
		}
		Ok(())
	}

	fn cover(&mut self, covered: &CoverageRecorded) -> Result<(), FoldError> {
		let at = self.index(&covered.session)?;
		let same_key = |earlier: &CoverageRecorded| {
			earlier.session == covered.session && earlier.file.file_path == covered.file.file_path
		};
		if repeated(&self.coverage, covered, same_key)? {
			self.count_duplicate(at);
			return Ok(());
		}
		self.live(at, &covered.binding)?;
		let session = &mut self.slots[at].folded.session;
		if let Recorded::Known(coverage) = &mut session.coverage {
			coverage.files.push(covered.file.clone());
		} else {
			session.coverage = Recorded::Known(ReviewCoverage { files: vec![covered.file.clone()] });
		}
		self.coverage.push(covered.clone());
		Ok(())
	}

	fn decide(&mut self, decided: &DispositionDecided) -> Result<(), FoldError> {
		let at = self.index(&decided.session)?;
		// The payload names the session, so these logs hold this session's
		// decisions only. While the session is open only its latest decision is
		// repeated; after close nothing can change the disposition, so any
		// earlier decision is.
		let mut earlier = self
			.decided
			.iter()
			.filter(|one| one.session == decided.session);
		let duplicate = if self.slots[at].closed.is_some() {
			earlier.any(|one| one == decided)
		} else {
			earlier.next_back() == Some(decided)
		};
		if duplicate {
			self.count_duplicate(at);
			return Ok(());
		}
		self.live(at, &decided.binding)?;
		// The latest decision in journal order governs. It is not a permission
		// and changes no finding's state.
		self.slots[at].folded.session.disposition =
			Recorded::Known(ReviewDisposition::Decided(decided.decision));
		self.decided.push(decided.clone());
		Ok(())
	}

	fn close(&mut self, closed: &SessionClosed) -> Result<(), FoldError> {
		let at = self.index(&closed.session)?;
		if let Some(earlier) = &self.slots[at].closed {
			if earlier == closed {
				self.count_duplicate(at);
				return Ok(());
			}
			return Err(FoldError::Conflict);
		}
		self.live(at, &closed.binding)?;
		let slot = &mut self.slots[at];
		slot.folded.outcome = Some(closed.outcome.clone());
		slot.closed = Some(closed.clone());
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use omp_core::Str;

	use super::*;
	use crate::{
		FileCoverageStatus, FindingId, IncompleteReason, RejectionReason, ReviewDecision,
		test_support::{At, S0, S1, S2, finding},
	};

	const FILE: &str = "src/lib.rs";

	fn reason(text: &str) -> RejectionReason {
		RejectionReason::parse(text).expect("non-blank reason")
	}

	fn rejected() -> FindingState {
		FindingState::RejectedWithReason { reason: reason("not a bug") }
	}

	const REVIEWED: FileCoverageStatus = FileCoverageStatus::Reviewed;

	fn with_publication(record: Finding, publication: Recorded<FindingPublication>) -> Finding {
		Finding { publication, ..record }
	}

	const fn known(publication: FindingPublication) -> Recorded<FindingPublication> {
		Recorded::Known(publication)
	}

	/// A record P-equal to `F-1` under another id.
	fn twin(id: &str) -> Finding {
		Finding { id: FindingId::from(id), ..finding("F-1") }
	}

	/// `S-0` at `a..b` raised `F-1` and closed; `S-1` at `a..c` holds the
	/// carried copy `F-2` (target `a..b`).
	fn history() -> Vec<ReviewEvent> {
		vec![
			S0.opened(),
			S0.recorded(finding("F-1")),
			S0.covered(FILE, REVIEWED),
			S0.closed(),
			S1.opened(),
			S1.recorded(finding("F-2")),
		]
	}

	fn folded(events: &[ReviewEvent]) -> ReviewFold {
		fold(events).expect("the fold accepts the events")
	}

	fn refused(events: &[ReviewEvent]) -> FoldError {
		fold(events).expect_err("the fold refuses the events")
	}

	fn with(mut events: Vec<ReviewEvent>, more: &[ReviewEvent]) -> Vec<ReviewEvent> {
		events.extend_from_slice(more);
		events
	}

	fn session(fold: &ReviewFold, at: At) -> &FoldedSession {
		fold.session(&at.id()).expect("the session folded")
	}

	fn state_of(fold: &ReviewFold, at: At, id: &str) -> Recorded<FindingState> {
		let held = &session(fold, at).session.findings;
		let found = held.iter().find(|record| record.id == id);
		found.expect("the finding folded").state.clone()
	}

	#[test]
	fn fold_is_deterministic_under_replay() {
		let events = with(history(), &[
			S1.moved("F-2", FindingState::Open, FindingState::Waived),
			S1.covered(FILE, REVIEWED),
			S1.decided(ReviewDecision::Revise),
			S1.closed(),
		]);
		let first = folded(&events);
		let second = folded(&events);
		assert_eq!(first, second);
		assert_eq!(first.sessions.len(), 2);
		for (one, two) in first.sessions.iter().zip(&second.sessions) {
			assert_eq!(
				serde_json::to_string(&one.session).expect("serialize"),
				serde_json::to_string(&two.session).expect("serialize")
			);
			assert!(!one.orphaned);
		}

		// Replaying the whole log after itself changes no session; every
		// replayed event is an ignored, counted duplicate.
		let replayed = fold(events.iter().chain(&events)).expect("replay folds");
		for (again, once) in replayed.sessions.iter().zip(&first.sessions) {
			assert_eq!(again.session, once.session);
			assert_eq!(again.outcome, once.outcome);
		}
		assert_eq!(replayed.sessions[0].duplicates, 4);
		assert_eq!(replayed.sessions[1].duplicates, 6);
	}

	#[test]
	fn a_duplicate_event_is_ignored_and_counted() {
		let base = vec![
			S0.opened(),
			S0.recorded(finding("F-1")),
			S0.moved("F-1", FindingState::Open, FindingState::Fixed),
			S0.covered(FILE, REVIEWED),
			S0.decided(ReviewDecision::Accept),
			S0.closed(),
		];
		let clean = folded(&base);
		assert_eq!(clean.sessions[0].duplicates, 0);
		for (index, event) in base.iter().enumerate() {
			let mut events = base.clone();
			events.insert(index + 1, event.clone());
			let mut expected = clean.clone();
			expected.sessions[0].duplicates = 1;
			assert_eq!(folded(&events), expected, "{event:?}");
		}
	}

	#[test]
	fn a_conflicting_duplicate_is_refused() {
		let base = vec![
			S0.opened(),
			S0.recorded(finding("F-1")),
			S0.moved("F-1", FindingState::Open, FindingState::Fixed),
			S0.covered(FILE, REVIEWED),
		];
		let mut retitled = finding("F-1");
		retitled.details.title = Str::new("Another title");
		let truncated = FileCoverageStatus::Incomplete { reason: IncompleteReason::Truncated };
		let conflicts = [
			vec![S0.opened_attempt(2)],
			vec![S0.recorded(retitled)],
			vec![S1.opened(), S1.recorded(finding("F-1"))],
			vec![At("S-0", 'a', 'd').moved("F-1", FindingState::Open, FindingState::Fixed)],
			vec![S0.covered(FILE, truncated)],
			vec![
				S0.closed(),
				S0.closed_with(SessionOutcome::Abandoned { reason: Str::new("superseded") }),
			],
		];
		for more in conflicts {
			assert_eq!(refused(&with(base.clone(), &more)), FoldError::Conflict, "{more:?}");
		}
		// The whole payload is the key of a decision: another decision is no
		// conflict.
		let decisions = [S0.decided(ReviewDecision::Accept), S0.decided(ReviewDecision::Revise)];
		folded(&with(base, &decisions));
	}

	#[test]
	fn a_transition_with_a_stale_from_is_refused() {
		let base = vec![S0.opened(), S0.recorded(finding("F-1"))];
		let twice = [
			S0.moved("F-1", FindingState::Open, FindingState::Fixed),
			S0.moved("F-1", FindingState::Open, FindingState::Waived),
		];
		assert_eq!(refused(&with(base.clone(), &twice)), FoldError::StaleFrom);
		let wrong = [S0.moved("F-1", FindingState::Waived, FindingState::Fixed)];
		assert_eq!(refused(&with(base.clone(), &wrong)), FoldError::StaleFrom);
		let missing = [S0.moved("F-9", FindingState::Open, FindingState::Fixed)];
		assert_eq!(refused(&with(base, &missing)), FoldError::UnknownFinding);
	}

	#[test]
	fn an_illegal_transition_is_refused() {
		let base = vec![S0.opened(), S0.recorded(finding("F-1"))];
		let same = [S0.moved("F-1", FindingState::Open, FindingState::Open)];
		assert_eq!(refused(&with(base.clone(), &same)), FoldError::IllegalTransition);
		let terminal = [
			S0.moved("F-1", FindingState::Open, FindingState::Fixed),
			S0.moved("F-1", FindingState::Fixed, FindingState::Waived),
		];
		assert_eq!(refused(&with(base.clone(), &terminal)), FoldError::IllegalTransition);
		// A finding raised at this head is not carried: guard C refuses it.
		let obsolete = [S0.moved("F-1", FindingState::Open, FindingState::Obsolete)];
		assert_eq!(refused(&with(base, &obsolete)), FoldError::GuardRefused(Guard::Carried));
	}

	#[test]
	fn an_event_bound_to_another_revision_is_refused() {
		let base = vec![S0.opened(), S0.recorded(finding("F-1"))];
		for other in [At("S-0", 'a', 'd'), At("S-0", 'd', 'b')] {
			for event in [
				other.recorded(finding("F-9")),
				other.moved("F-1", FindingState::Open, FindingState::Fixed),
				other.covered(FILE, REVIEWED),
				other.decided(ReviewDecision::Accept),
				other.closed(),
			] {
				let events = with(base.clone(), std::slice::from_ref(&event));
				assert_eq!(refused(&events), FoldError::BindingMismatch, "{event:?}");
			}
		}
	}

	#[test]
	fn an_event_after_close_is_refused() {
		let base = vec![S0.opened(), S0.recorded(finding("F-1")), S0.closed()];
		for event in [
			S0.recorded(finding("F-9")),
			S0.moved("F-1", FindingState::Open, FindingState::Fixed),
			S0.covered(FILE, REVIEWED),
			S0.decided(ReviewDecision::Accept),
		] {
			let events = with(base.clone(), std::slice::from_ref(&event));
			assert_eq!(refused(&events), FoldError::AfterClose, "{event:?}");
		}
		// A decision on a carried copy after its session closed.
		let late = [S1.closed(), S1.moved("F-2", FindingState::Open, FindingState::Waived)];
		assert_eq!(refused(&with(history(), &late)), FoldError::AfterClose);
	}

	#[test]
	fn an_event_for_an_unknown_session_is_refused() {
		let unknown = At("S-9", 'a', 'b');
		for event in [
			unknown.recorded(finding("F-9")),
			unknown.moved("F-1", FindingState::Open, FindingState::Fixed),
			unknown.covered(FILE, REVIEWED),
			unknown.decided(ReviewDecision::Accept),
			unknown.closed(),
		] {
			let events = [S0.opened(), event.clone()];
			assert_eq!(refused(&events), FoldError::UnknownSession, "{event:?}");
		}
		// `opened` comes first: an event before its session's `opened`.
		let early = [unknown.covered(FILE, REVIEWED), unknown.opened()];
		assert_eq!(refused(&early), FoldError::UnknownSession);
	}

	#[test]
	fn a_recorded_finding_whose_state_is_not_open_is_an_illegal_transition() {
		let states = [
			Recorded::Known(FindingState::Fixed),
			Recorded::Known(rejected()),
			Recorded::Known(FindingState::Waived),
			Recorded::Known(FindingState::Obsolete),
			Recorded::Known(FindingState::VerifiedResolved),
			Recorded::Unknown,
		];
		for state in states {
			let record = Finding { state: state.clone(), ..finding("F-1") };
			let events = [S0.opened(), S0.recorded(record)];
			assert_eq!(refused(&events), FoldError::IllegalTransition, "{state:?}");
		}
	}

	#[test]
	fn a_session_with_no_coverage_is_not_complete_and_not_approved() {
		let fold = folded(&[S0.opened(), S0.closed()]);
		let only = session(&fold, S0);
		let coverage = only.session.coverage.known().expect("coverage is recorded");
		assert!(!coverage.is_complete());
		assert_eq!(coverage.file_count(), 0);
		assert!(only.session.findings.is_empty());
		assert_eq!(only.session.disposition, Recorded::Known(ReviewDisposition::Undecided));
		assert_eq!(only.outcome, Some(SessionOutcome::Completed));
	}

	#[test]
	fn the_latest_disposition_in_journal_order_governs() {
		let disposition =
			|events: &[ReviewEvent]| session(&folded(events), S0).session.disposition.clone();
		assert_eq!(disposition(&[S0.opened()]), Recorded::Known(ReviewDisposition::Undecided));
		let revised =
			[S0.opened(), S0.decided(ReviewDecision::Accept), S0.decided(ReviewDecision::Revise)];
		assert_eq!(
			disposition(&revised),
			Recorded::Known(ReviewDisposition::Decided(ReviewDecision::Revise))
		);
		let accepted = [
			S0.opened(),
			S0.decided(ReviewDecision::Revise),
			S0.decided(ReviewDecision::Publish),
			S0.decided(ReviewDecision::Accept),
		];
		assert_eq!(
			disposition(&accepted),
			Recorded::Known(ReviewDisposition::Decided(ReviewDecision::Accept))
		);
		// A decision is not a permission: it changes no finding's state.
		let decided =
			folded(&[S0.opened(), S0.recorded(finding("F-1")), S0.decided(ReviewDecision::Accept)]);
		assert_eq!(state_of(&decided, S0, "F-1"), Recorded::Known(FindingState::Open));
	}

	fn decided_as(fold: &ReviewFold) -> Recorded<ReviewDisposition> {
		session(fold, S0).session.disposition.clone()
	}

	const fn decision(decision: ReviewDecision) -> Recorded<ReviewDisposition> {
		Recorded::Known(ReviewDisposition::Decided(decision))
	}

	/// `S-0` decides Revise, then Publish, then Revise again.
	fn changing_decisions() -> Vec<ReviewEvent> {
		vec![
			S0.opened(),
			S0.decided(ReviewDecision::Revise),
			S0.decided(ReviewDecision::Publish),
			S0.decided(ReviewDecision::Revise),
		]
	}

	#[test]
	fn a_repeated_decision_that_is_not_the_latest_becomes_the_latest() {
		let fold = folded(&changing_decisions());
		assert_eq!(decided_as(&fold), decision(ReviewDecision::Revise));
		assert_eq!(session(&fold, S0).duplicates, 0);
	}

	#[test]
	fn a_decision_equal_to_the_latest_is_ignored_and_counted() {
		let once = [S0.opened(), S0.decided(ReviewDecision::Accept)];
		let twice = with(once.to_vec(), &[S0.decided(ReviewDecision::Accept)]);
		let fold = folded(&twice);
		assert_eq!(decided_as(&fold), decision(ReviewDecision::Accept));
		assert_eq!(session(&fold, S0).duplicates, 1);
		assert_eq!(fold.sessions[0].session, folded(&once).sessions[0].session);
		// The latest after a change of mind is the one a repeat is compared with.
		let repeated = with(changing_decisions(), &[S0.decided(ReviewDecision::Revise)]);
		let fold = folded(&repeated);
		assert_eq!(decided_as(&fold), decision(ReviewDecision::Revise));
		assert_eq!(session(&fold, S0).duplicates, 1);
	}

	#[test]
	fn replaying_a_closed_log_with_changing_decisions_ignores_every_event() {
		let events = with(changing_decisions(), &[S0.closed()]);
		let once = folded(&events);
		assert_eq!(decided_as(&once), decision(ReviewDecision::Revise));
		assert_eq!(session(&once, S0).duplicates, 0);
		let replayed = fold(events.iter().chain(&events)).expect("replay folds");
		let (again, first) = (session(&replayed, S0), session(&once, S0));
		assert_eq!(again.session, first.session);
		assert_eq!(again.outcome, first.outcome);
		// Every replayed event, the three decisions included, is a duplicate.
		assert_eq!(again.duplicates, u32::try_from(events.len()).expect("small"));
	}

	#[test]
	fn replaying_an_open_log_with_changing_decisions_ends_on_the_same_disposition() {
		let events = changing_decisions();
		let once = folded(&events);
		let replayed = fold(events.iter().chain(&events)).expect("replay folds");
		assert_eq!(decided_as(&replayed), decided_as(&once));
		assert_eq!(decided_as(&replayed), decision(ReviewDecision::Revise));
	}

	/// `S-0` with one event of every kind, closed.
	fn closed_session() -> Vec<ReviewEvent> {
		vec![
			S0.opened(),
			S0.recorded(finding("F-1")),
			S0.moved("F-1", FindingState::Open, FindingState::Fixed),
			S0.covered(FILE, REVIEWED),
			S0.decided(ReviewDecision::Revise),
			S0.decided(ReviewDecision::Accept),
			S0.closed(),
		]
	}

	#[test]
	fn an_identical_event_after_close_is_ignored_and_counted_but_a_different_one_is_refused() {
		let base = closed_session();
		let clean = folded(&base);
		for event in &base {
			let mut expected = clean.clone();
			expected.sessions[0].duplicates = 1;
			assert_eq!(
				folded(&with(base.clone(), std::slice::from_ref(event))),
				expected,
				"{event:?}"
			);
		}
		for event in [
			S0.recorded(finding("F-9")),
			S0.moved("F-1", FindingState::Fixed, FindingState::Waived),
			S0.covered("src/main.rs", REVIEWED),
			S0.decided(ReviewDecision::Publish),
		] {
			let events = with(base.clone(), std::slice::from_ref(&event));
			assert_eq!(refused(&events), FoldError::AfterClose, "{event:?}");
		}
	}

	#[test]
	fn a_conflicting_duplicate_after_close_is_refused() {
		let mut retitled = finding("F-1");
		retitled.details.title = Str::new("Another title");
		let truncated = FileCoverageStatus::Incomplete { reason: IncompleteReason::Truncated };
		for event in [
			S0.opened_attempt(2),
			S0.recorded(retitled),
			At("S-0", 'a', 'd').moved("F-1", FindingState::Open, FindingState::Fixed),
			S0.covered(FILE, truncated),
			S0.closed_with(SessionOutcome::Abandoned { reason: Str::new("superseded") }),
		] {
			let events = with(closed_session(), std::slice::from_ref(&event));
			assert_eq!(refused(&events), FoldError::Conflict, "{event:?}");
		}
	}

	#[test]
	fn a_carried_record_without_a_predecessor_session_is_refused() {
		let alone = [S1.opened(), S1.recorded(finding("F-2"))];
		assert_eq!(refused(&alone), FoldError::TargetMismatch);
		// A session opened after the copy's session is not earlier.
		let later =
			[S1.opened(), S0.opened(), S0.recorded(finding("F-1")), S1.recorded(finding("F-2"))];
		assert_eq!(refused(&later), FoldError::TargetMismatch);
		let fold = folded(&history());
		assert_eq!(state_of(&fold, S1, "F-2"), Recorded::Known(FindingState::Open));
	}

	#[test]
	fn a_carried_finding_with_another_base_is_refused() {
		let rebased = At("S-1", 'd', 'c');
		let events = [
			S0.opened(),
			S0.recorded(finding("F-1")),
			rebased.opened(),
			rebased.recorded(finding("F-2")),
		];
		assert_eq!(refused(&events), FoldError::TargetMismatch);
	}

	#[test]
	fn a_decision_on_a_carried_copy_while_the_session_is_open_is_accepted() {
		for to in [FindingState::Fixed, rejected(), FindingState::Waived] {
			let fold = folded(&with(history(), &[S1.moved("F-2", FindingState::Open, to.clone())]));
			assert_eq!(state_of(&fold, S1, "F-2"), Recorded::Known(to.clone()));
			// The predecessor keeps its state (R1).
			assert_eq!(state_of(&fold, S0, "F-1"), Recorded::Known(FindingState::Open));
		}
	}

	#[test]
	fn a_carried_record_with_another_publication_than_its_mapped_predecessor_is_refused() {
		for publication in [
			known(FindingPublication::Reviewed),
			known(FindingPublication::ApprovedForPublication),
			known(FindingPublication::Published),
			Recorded::Unknown,
		] {
			let mut events = history();
			events[5] = S1.recorded(with_publication(finding("F-2"), publication.clone()));
			assert_eq!(refused(&events), FoldError::PublicationMismatch, "{publication:?}");
		}
		// A reviewed predecessor gives a reviewed copy, never a local one.
		let mut events = history();
		events[1] =
			S0.recorded(with_publication(finding("F-1"), known(FindingPublication::Reviewed)));
		assert_eq!(refused(&events), FoldError::PublicationMismatch);
		events[5] =
			S1.recorded(with_publication(finding("F-2"), known(FindingPublication::Reviewed)));
		folded(&events);
	}

	#[test]
	fn a_carried_approved_for_publication_becomes_reviewed_while_published_and_unknown_are_kept() {
		// This tests `carried_publication` directly, not through the fold: a fold
		// cannot hold such a predecessor. A fresh record must be `Known(Local)` or
		// `Known(Reviewed)`, a carried one copies its predecessor's value, and no
		// S3 event changes a publication after `finding.recorded`, so no folded
		// record is `ApprovedForPublication`, `Published` or `Unknown`. The
		// `Local` and `Reviewed` rows go through the fold in
		// `a_carried_record_with_another_publication_than_its_mapped_predecessor_is_refused`.
		let cases = [
			(known(FindingPublication::ApprovedForPublication), known(FindingPublication::Reviewed)),
			(known(FindingPublication::Published), known(FindingPublication::Published)),
			(Recorded::Unknown, Recorded::Unknown),
			(known(FindingPublication::Local), known(FindingPublication::Local)),
			(known(FindingPublication::Reviewed), known(FindingPublication::Reviewed)),
		];
		for (predecessor, copy) in cases {
			assert_eq!(carried_publication(&predecessor), copy, "{predecessor:?}");
		}
	}

	#[test]
	fn a_fresh_finding_cannot_be_recorded_approved_or_published() {
		for publication in [
			known(FindingPublication::ApprovedForPublication),
			known(FindingPublication::Published),
			Recorded::Unknown,
		] {
			let events =
				[S0.opened(), S0.recorded(with_publication(finding("F-1"), publication.clone()))];
			assert_eq!(refused(&events), FoldError::FreshPublication, "{publication:?}");
		}
		folded(&[S0.opened(), S0.recorded(finding("F-1"))]);
	}

	#[test]
	fn a_fresh_known_reviewed_publication_is_accepted() {
		let record = with_publication(finding("F-1"), known(FindingPublication::Reviewed));
		let fold = folded(&[S0.opened(), S0.recorded(record.clone())]);
		assert_eq!(session(&fold, S0).session.findings, vec![record]);
	}

	#[test]
	fn the_predecessor_of_a_carried_copy_is_the_latest_earlier_equal_record() {
		let local = known(FindingPublication::Local);
		let reviewed = known(FindingPublication::Reviewed);
		let prefix = vec![
			S0.opened(),
			S0.recorded(with_publication(twin("F-1"), reviewed.clone())),
			S0.recorded(with_publication(twin("F-1b"), local.clone())),
			S1.opened(),
		];
		// The last of several equal records in a session, in journal order.
		let first_copy = S1.recorded(with_publication(finding("F-2"), reviewed.clone()));
		assert_eq!(refused(&with(prefix.clone(), &[first_copy])), FoldError::PublicationMismatch);
		let copy = S1.recorded(with_publication(finding("F-2"), local.clone()));
		// The latest earlier session, even when an older session gained an equal
		// record since.
		let events = with(prefix, &[
			copy,
			S0.recorded(with_publication(twin("F-1c"), reviewed.clone())),
			S2.opened(),
		]);
		let second_copy = |publication| S2.recorded(with_publication(finding("F-3"), publication));
		assert_eq!(
			refused(&with(events.clone(), &[second_copy(reviewed)])),
			FoldError::PublicationMismatch
		);
		folded(&with(events, &[second_copy(local)]));
	}

	#[test]
	fn a_record_appended_later_to_an_earlier_session_never_becomes_a_predecessor() {
		let early =
			[S0.opened(), S1.opened(), S1.recorded(finding("F-2")), S0.recorded(finding("F-1"))];
		assert_eq!(refused(&early), FoldError::TargetMismatch);
		// The R5 reads keep the same rule: the copy's chain of carried copies
		// leads to the fixed `F-1` that guard P saw, never to the open equal
		// record appended to the older session after the copy.
		let events = [
			S0.opened(),
			S0.recorded(finding("F-1")),
			S0.moved("F-1", FindingState::Open, FindingState::Fixed),
			S1.opened(),
			S1.recorded(finding("F-2")),
			S0.recorded(twin("F-1b")),
		];
		let fold = folded(&events);
		let views = crate::fold_views(&fold);
		let copy = views
			.iter()
			.find(|read| read.record.id == "F-2")
			.expect("the copy has a view");
		assert!(copy.view.carried);
		assert_eq!(copy.view.chain_origin, Some(&FindingState::Fixed));
	}

	#[test]
	fn a_carry_after_an_untouched_session_links_to_the_original() {
		let reviewed = known(FindingPublication::Reviewed);
		let events = vec![
			S0.opened(),
			S0.recorded(with_publication(finding("F-1"), reviewed.clone())),
			S0.closed(),
			S1.opened(),
			S1.closed(),
			S2.opened(),
		];
		let copy = |publication| S2.recorded(with_publication(finding("F-3"), publication));
		folded(&with(events.clone(), &[copy(reviewed)]));
		let local = known(FindingPublication::Local);
		assert_eq!(refused(&with(events, &[copy(local)])), FoldError::PublicationMismatch);
	}
}
