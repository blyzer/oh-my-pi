//! The legal-transition table of a finding's lifecycle (ADR 0082 S4 R7).
//!
//! [`can_become`] is the only source of a [`StateSetter`]. The table is
//! default-deny: 6 of its 42 cells are legal, every state but `Open` is
//! terminal, and a head change has no row of its own. The fold refuses
//! duplicates, conflicting duplicates, stale `from` states and events after
//! close before it consults the table; those errors are the fold's, not this
//! module's.
//!
//! | From \ To | Open | Fixed | Rejected | Waived | Obsolete | Verified |
//! | --- | --- | --- | --- | --- | --- | --- |
//! | (new) | `Reviewer` (fresh); `Revalidation` (carried, P) | - | - | - | - | - |
//! | Open | - | `HumanOrApproval` | `HumanOrApproval`, R | `HumanOrApproval` | `Revalidation`, C | `ReReview`, V |
//! | each other state | - | - | - | - | - | - |
//!
//! Guard R is held by the type: a [`RejectionReason`](crate::RejectionReason)
//! is never blank, so a transition record with a blank or missing reason fails
//! to decode before the fold, and `can_become` has no R failure.

use thiserror::Error;

use crate::{
	FileCoverage, Finding, FindingCategory, FindingState, Recorded, ReviewSession, Revision,
	StateSetter,
};

/// What the guards of the table see: one session and the sessions before it.
///
/// `base` is the session's `RefRange.base` and `baseline` its recorded
/// baseline. In a fold of S3 events both are known and equal; a context built
/// outside the fold (an S5 `review@1` session) may lack either. `None` means
/// the value is `Recorded::Unknown`, never a value resolved elsewhere.
#[derive(Clone, Debug)]
pub struct GuardContext<'a> {
	/// The session's base, `RefRange.base` of its target.
	pub base:      Option<&'a Revision>,
	/// The session's recorded baseline.
	pub baseline:  Option<&'a Revision>,
	/// The session's recorded candidate, the head under review.
	pub candidate: Option<&'a Revision>,
	/// The sessions opened before this one in the fold input, as folded up to
	/// the event under test.
	pub earlier:   Vec<&'a ReviewSession>,
	/// This session's coverage recorded so far.
	pub coverage:  &'a [FileCoverage],
	/// This session's findings recorded so far.
	pub findings:  &'a [Finding],
}

impl<'a> GuardContext<'a> {
	/// The context of `session`, with the sessions opened before it.
	///
	/// A coverage that was not recorded reads as no coverage, so it never
	/// satisfies guard V.
	pub fn for_session(session: &'a ReviewSession, earlier: Vec<&'a ReviewSession>) -> Self {
		Self {
			base: session_base(session),
			baseline: session.baseline.known(),
			candidate: session.candidate.known(),
			earlier,
			coverage: session
				.coverage
				.known()
				.map_or(&[][..], |coverage| coverage.files.as_slice()),
			findings: &session.findings,
		}
	}
}

/// A guard of the table that can refuse a cell the table allows.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Guard {
	/// C: the record is carried, guard P holds, and the baseline is recorded.
	Carried,
	/// V: guard C, `Reviewed` coverage of the record's file in this session,
	/// and no other live finding there with the same file and category.
	Verified,
}

/// Why the table refuses a move.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum TransitionError {
	/// The table has no such cell.
	#[error("the transition table forbids {from:?} -> {to:?}")]
	IllegalTransition {
		/// The state left, or `None` for a new record.
		from: Option<FindingState>,
		/// The state entered.
		to:   FindingState,
	},
	/// A new record is neither fresh (the session's target, or an unknown one)
	/// nor carried (the session's base, another head, and guard P).
	#[error("a recorded finding is neither fresh nor carried into this session")]
	TargetMismatch,
	/// The table allows the cell but its guard does not hold.
	#[error("guard {0:?} does not hold")]
	GuardRefused(Guard),
}

/// Whether `record` may move from `from` to `to`, and who sets the new state.
///
/// `from` is `None` for a new record. `record` is the record under test, which
/// may not be in `ctx.findings` yet.
///
/// # Errors
///
/// [`TransitionError::IllegalTransition`] for a cell the table forbids,
/// [`TransitionError::TargetMismatch`] for a new record that is neither fresh
/// nor carried, and [`TransitionError::GuardRefused`] when guard C or V fails.
pub fn can_become(
	from: Option<&FindingState>,
	to: &FindingState,
	record: &Finding,
	ctx: &GuardContext<'_>,
) -> Result<StateSetter, TransitionError> {
	match (from, to) {
		(None, FindingState::Open) => {
			if is_fresh(record, ctx) {
				Ok(StateSetter::Reviewer)
			} else if is_carried(record, ctx) {
				Ok(StateSetter::Revalidation)
			} else {
				Err(TransitionError::TargetMismatch)
			}
		},
		(
			Some(FindingState::Open),
			FindingState::Fixed | FindingState::RejectedWithReason { .. } | FindingState::Waived,
		) => Ok(StateSetter::HumanOrApproval),
		(Some(FindingState::Open), FindingState::Obsolete) => {
			guarded(carried_holds(record, ctx), StateSetter::Revalidation, Guard::Carried)
		},
		(Some(FindingState::Open), FindingState::VerifiedResolved) => {
			guarded(verified_holds(record, ctx), StateSetter::ReReview, Guard::Verified)
		},
		// Default-deny: every other pair, including every move out of a state
		// other than `Open`.
		_ => Err(TransitionError::IllegalTransition { from: from.cloned(), to: to.clone() }),
	}
}

const fn guarded(
	holds: bool,
	setter: StateSetter,
	guard: Guard,
) -> Result<StateSetter, TransitionError> {
	if holds {
		Ok(setter)
	} else {
		Err(TransitionError::GuardRefused(guard))
	}
}

pub fn session_base(session: &ReviewSession) -> Option<&Revision> {
	session.target.known().map(|target| target.endpoints().0)
}

/// Fresh: the record's target is the session's target. A
/// `Recorded::Unknown` target is accepted only as fresh.
fn is_fresh(record: &Finding, ctx: &GuardContext<'_>) -> bool {
	let Some(target) = record.target.known() else {
		return true;
	};
	let (base, head) = target.as_target().endpoints();
	ctx.base == Some(base) && ctx.candidate == Some(head)
}

/// Carried (the R6 fold rule): a recorded target with the session's base and a
/// head that is not the candidate, and guard P.
fn is_carried(record: &Finding, ctx: &GuardContext<'_>) -> bool {
	let Some(target) = record.target.known() else {
		return false;
	};
	let (base, head) = target.as_target().endpoints();
	ctx.base == Some(base)
		&& ctx.candidate.is_some_and(|candidate| candidate != head)
		&& predecessor_holds(record, ctx)
}

/// Guard P: an earlier session with the same base holds a record equal in
/// details, category, source, anchor and target.
fn predecessor_holds(record: &Finding, ctx: &GuardContext<'_>) -> bool {
	let Some(base) = ctx.base else {
		return false;
	};
	ctx.earlier
		.iter()
		.filter(|earlier| session_base(earlier) == Some(base))
		.flat_map(|earlier| &earlier.findings)
		.any(|held| predecessor_equal(held, record))
}

/// The equality of guard P: details, category, source, anchor and target.
pub fn predecessor_equal(held: &Finding, record: &Finding) -> bool {
	held.details == record.details
		&& held.category == record.category
		&& held.source == record.source
		&& held.anchor == record.anchor
		&& held.target == record.target
}

/// Guard C: carried, with guard P, and the session's baseline is recorded.
fn carried_holds(record: &Finding, ctx: &GuardContext<'_>) -> bool {
	is_carried(record, ctx) && ctx.baseline.is_some()
}

/// Guard V: guard C; a `Reviewed` coverage of the record's file in this
/// session; and no other finding in the session with the same file and
/// category is live. The anchor does not matter.
fn verified_holds(record: &Finding, ctx: &GuardContext<'_>) -> bool {
	let file = &record.details.file_path;
	carried_holds(record, ctx)
		&& ctx
			.coverage
			.iter()
			.any(|covered| covered.file_path == *file && covered.status.is_reviewed())
		&& !ctx.findings.iter().any(|other| {
			other.id != record.id
				&& other.details.file_path == *file
				&& categories_meet(&other.category, &record.category)
				&& is_live(&other.state)
		})
}

/// Whether two categories may be the same: an unknown category counts as
/// every category (S4 R5).
fn categories_meet(left: &Recorded<FindingCategory>, right: &Recorded<FindingCategory>) -> bool {
	match (left.known(), right.known()) {
		(Some(left), Some(right)) => left == right,
		_ => true,
	}
}

/// `Open`, `Fixed`, `RejectedWithReason` and `Waived` are live. A state that
/// was not recorded is not known to be settled, so it counts as live and errs
/// toward asking a human.
const fn is_live(state: &Recorded<FindingState>) -> bool {
	match state {
		Recorded::Unknown => true,
		Recorded::Known(state) => match state {
			FindingState::Open
			| FindingState::Fixed
			| FindingState::RejectedWithReason { .. }
			| FindingState::Waived => true,
			FindingState::Obsolete | FindingState::VerifiedResolved => false,
		},
	}
}

#[cfg(test)]
mod tests {
	use std::iter;

	use omp_core::Str;

	use super::*;
	use crate::{
		FileCoverageStatus, FindingId, FindingTransitioned, IncompleteReason, RejectionReason,
		ReviewBinding, ReviewCoverage, ReviewSessionId, ReviewTarget, TargetRef,
		test_support::{agent, finding, revision},
	};

	const COLUMNS: usize = 6;
	const ROWS: usize = COLUMNS + 1;

	/// What a call to [`can_become`] gave, with `RejectedWithReason` and the
	/// states inside an error compared by kind.
	#[derive(Clone, Copy, Debug, Eq, PartialEq)]
	enum Outcome {
		Set(StateSetter),
		Illegal,
		TargetMismatch,
		Refused(Guard),
	}

	fn outcome(result: Result<StateSetter, TransitionError>) -> Outcome {
		match result {
			Ok(setter) => Outcome::Set(setter),
			Err(TransitionError::IllegalTransition { .. }) => Outcome::Illegal,
			Err(TransitionError::TargetMismatch) => Outcome::TargetMismatch,
			Err(TransitionError::GuardRefused(guard)) => Outcome::Refused(guard),
		}
	}

	fn reason(text: &str) -> RejectionReason {
		RejectionReason::parse(text).expect("non-blank reason")
	}

	/// The six states in column order.
	fn states() -> [FindingState; COLUMNS] {
		[
			FindingState::Open,
			FindingState::Fixed,
			FindingState::RejectedWithReason { reason: reason("not a bug") },
			FindingState::Waived,
			FindingState::Obsolete,
			FindingState::VerifiedResolved,
		]
	}

	/// The column of a state's kind. No wildcard: a seventh state stops this
	/// compiling until the matrix has a row and a column for it.
	const fn column(state: &FindingState) -> usize {
		match state {
			FindingState::Open => 0,
			FindingState::Fixed => 1,
			FindingState::RejectedWithReason { .. } => 2,
			FindingState::Waived => 3,
			FindingState::Obsolete => 4,
			FindingState::VerifiedResolved => 5,
		}
	}

	fn target(base: char, head: char) -> ReviewTarget {
		ReviewTarget::RefRange { base: revision(base), head: revision(head) }
	}

	fn session(id: &str, base: char, head: char) -> ReviewSession {
		ReviewSession::open(ReviewSessionId::from(id), target(base, head), vec![agent()])
	}

	fn coverage(path: &str, status: FileCoverageStatus) -> FileCoverage {
		FileCoverage { file_path: Str::new(path), status }
	}

	fn reviewed(path: &str) -> FileCoverage {
		coverage(path, FileCoverageStatus::Reviewed)
	}

	/// The predecessor session `S-0`, range `a..b`, holding finding `F-1`.
	fn predecessor() -> ReviewSession {
		let mut earlier = session("S-0", 'a', 'b');
		earlier.findings.push(finding("F-1"));
		earlier
	}

	/// A carried copy of `F-1`: a new id, state `Open` and the original target
	/// `a..b`.
	fn carried() -> Finding {
		finding("F-2")
	}

	/// A record raised at this head: the session's own target `a..c`.
	fn fresh() -> Finding {
		Finding { target: Recorded::Known(TargetRef::from(target('a', 'c'))), ..finding("F-3") }
	}

	/// The session under test, `S-1` at `a..c`, holding `record` and a
	/// `Reviewed` coverage of its file.
	fn current(record: &Finding) -> ReviewSession {
		let mut now = session("S-1", 'a', 'c');
		now.findings.push(record.clone());
		now.coverage = Recorded::Known(ReviewCoverage { files: vec![reviewed("src/lib.rs")] });
		now
	}

	fn check(
		from: Option<&FindingState>,
		to: &FindingState,
		record: &Finding,
		now: &ReviewSession,
		earlier: &[&ReviewSession],
	) -> Outcome {
		outcome(can_become(from, to, record, &GuardContext::for_session(now, earlier.to_vec())))
	}

	/// One declared cell of the matrix.
	#[derive(Clone, Copy, Debug)]
	enum Cell {
		/// Illegal whatever the record and the context.
		Deny,
		/// The new-record row: `Reviewer` when fresh, `Revalidation` when carried
		/// with guard P.
		Record,
		/// Legal with this setter, no guard.
		Allow(StateSetter),
		/// Legal with this setter while the guard holds, refused by it otherwise.
		Guarded(StateSetter, Guard),
	}

	#[test]
	fn transition_table_is_exhaustive_over_every_state_pair() {
		use Cell::{Allow, Deny, Guarded, Record};
		const DENIED: [Cell; COLUMNS] = [Deny; COLUMNS];
		const DECIDE: Cell = Allow(StateSetter::HumanOrApproval);
		// Rows: (new), Open, Fixed, Rejected, Waived, Obsolete, Verified.
		// Columns: Open, Fixed, Rejected, Waived, Obsolete, Verified.
		let matrix: [[Cell; COLUMNS]; ROWS] = [
			[Record, Deny, Deny, Deny, Deny, Deny],
			[
				Deny,
				DECIDE,
				DECIDE,
				DECIDE,
				Guarded(StateSetter::Revalidation, Guard::Carried),
				Guarded(StateSetter::ReReview, Guard::Verified),
			],
			DENIED,
			DENIED,
			DENIED,
			DENIED,
			DENIED,
		];
		let states = states();
		for (index, state) in states.iter().enumerate() {
			assert_eq!(column(state), index, "{state:?}");
		}

		let earlier = predecessor();
		let (carried, fresh) = (carried(), fresh());
		let (with_carried, with_fresh) = (current(&carried), current(&fresh));
		let mut cells = 0;
		let mut legal = 0;
		for (row, from) in iter::once(None).chain(states.iter().map(Some)).enumerate() {
			for to in &states {
				let cell = matrix[row][column(to)];
				let expected = match cell {
					Deny => (Outcome::Illegal, Outcome::Illegal),
					Record => {
						(Outcome::Set(StateSetter::Revalidation), Outcome::Set(StateSetter::Reviewer))
					},
					Allow(setter) => (Outcome::Set(setter), Outcome::Set(setter)),
					Guarded(setter, guard) => (Outcome::Set(setter), Outcome::Refused(guard)),
				};
				let actual = (
					check(from, to, &carried, &with_carried, &[&earlier]),
					check(from, to, &fresh, &with_fresh, &[&earlier]),
				);
				assert_eq!(actual, expected, "{from:?} -> {to:?}");
				cells += 1;
				if !matches!(cell, Deny) {
					legal += 1;
				}
			}
		}
		assert_eq!(cells, ROWS * COLUMNS);
		assert_eq!(cells, 42);
		assert_eq!(legal, 6);
	}

	#[test]
	fn a_finding_is_recorded_only_in_state_open() {
		let earlier = predecessor();
		for record in [carried(), fresh()] {
			let now = current(&record);
			for state in states() {
				let got = check(None, &state, &record, &now, &[&earlier]);
				if state == FindingState::Open {
					assert!(matches!(got, Outcome::Set(_)), "{state:?}: {got:?}");
				} else {
					assert_eq!(got, Outcome::Illegal, "{state:?}");
				}
			}
		}
	}

	#[test]
	fn a_rejection_reason_never_changes() {
		let earlier = predecessor();
		let record = carried();
		let now = current(&record);
		let first = FindingState::RejectedWithReason { reason: reason("not a bug") };
		let second = FindingState::RejectedWithReason { reason: reason("duplicate of F-9") };
		assert_eq!(check(Some(&first), &second, &record, &now, &[&earlier]), Outcome::Illegal);
		assert_eq!(check(Some(&first), &first, &record, &now, &[&earlier]), Outcome::Illegal);
		for to in states() {
			assert_eq!(
				check(Some(&first), &to, &record, &now, &[&earlier]),
				Outcome::Illegal,
				"{to:?}"
			);
		}
	}

	/// A `review.finding.transitioned` payload into `RejectedWithReason`, as a
	/// journal record holds it.
	fn rejection_payload() -> serde_json::Value {
		let payload = FindingTransitioned {
			session: ReviewSessionId::from("S-1"),
			binding: ReviewBinding { baseline: revision('a'), candidate: revision('c') },
			finding: FindingId::from("F-2"),
			from:    FindingState::Open,
			to:      FindingState::RejectedWithReason { reason: reason("not a bug") },
		};
		let value = serde_json::to_value(&payload).expect("serialize the payload");
		assert_eq!(
			serde_json::from_value::<FindingTransitioned>(value.clone()).expect("a reason decodes"),
			payload
		);
		value
	}

	#[test]
	fn a_whitespace_only_rejection_reason_is_refused() {
		for blank in ["", " ", " \t\n"] {
			let mut value = rejection_payload();
			value["to"]["reason"] = serde_json::Value::from(blank);
			assert!(serde_json::from_value::<FindingTransitioned>(value).is_err(), "{blank:?}");
		}
	}

	#[test]
	fn a_rejection_without_a_reason_is_refused() {
		let mut value = rejection_payload();
		value["to"]
			.as_object_mut()
			.expect("the target state is an object")
			.remove("reason");
		assert!(serde_json::from_value::<FindingTransitioned>(value).is_err());
	}

	#[test]
	fn a_carried_record_without_a_predecessor_session_is_refused() {
		let record = carried();
		let now = current(&record);
		let open = FindingState::Open;
		assert_eq!(check(None, &open, &record, &now, &[]), Outcome::TargetMismatch);
		assert_eq!(
			check(Some(&open), &FindingState::Obsolete, &record, &now, &[]),
			Outcome::Refused(Guard::Carried)
		);

		// A predecessor must hold a record equal in details, category, source,
		// anchor and target.
		let unequal: [fn(&mut Finding); 5] = [
			|f| f.details.title = Str::new("Another title"),
			|f| f.category = Recorded::Known(FindingCategory::Nit),
			|f| f.source = Recorded::Unknown,
			|f| f.anchor = Some(Str::new("another line")),
			|f| f.target = Recorded::Known(TargetRef::from(target('a', 'd'))),
		];
		for change in unequal {
			let mut earlier = predecessor();
			change(&mut earlier.findings[0]);
			assert_eq!(check(None, &open, &record, &now, &[&earlier]), Outcome::TargetMismatch);
		}

		// A predecessor must be in an earlier session with the same base.
		let mut other_base = session("S-0", 'd', 'b');
		other_base.findings.push(finding("F-1"));
		assert_eq!(check(None, &open, &record, &now, &[&other_base]), Outcome::TargetMismatch);

		let earlier = predecessor();
		assert_eq!(
			check(None, &open, &record, &now, &[&earlier]),
			Outcome::Set(StateSetter::Revalidation)
		);
	}

	#[test]
	fn obsolete_is_refused_when_the_session_baseline_is_unknown() {
		let earlier = predecessor();
		let record = carried();
		let findings = [record.clone()];
		let files = [reviewed("src/lib.rs")];
		let (base, candidate) = (revision('a'), revision('c'));
		let unknown = GuardContext {
			base:      Some(&base),
			baseline:  None,
			candidate: Some(&candidate),
			earlier:   vec![&earlier],
			coverage:  &files,
			findings:  &findings,
		};
		let open = FindingState::Open;
		let obsolete = FindingState::Obsolete;
		let verified = FindingState::VerifiedResolved;
		assert_eq!(
			outcome(can_become(Some(&open), &obsolete, &record, &unknown)),
			Outcome::Refused(Guard::Carried)
		);
		assert_eq!(
			outcome(can_become(Some(&open), &verified, &record, &unknown)),
			Outcome::Refused(Guard::Verified)
		);

		let recorded = GuardContext { baseline: Some(&base), ..unknown };
		assert_eq!(
			outcome(can_become(Some(&open), &obsolete, &record, &recorded)),
			Outcome::Set(StateSetter::Revalidation)
		);
	}

	/// An earlier session that holds a record equal to `record`, so guard P
	/// holds whatever the head.
	fn holding(record: &Finding) -> ReviewSession {
		let mut earlier = session("S-0", 'a', 'b');
		earlier
			.findings
			.push(Finding { id: FindingId::from("F-0"), ..record.clone() });
		earlier
	}

	#[test]
	fn obsolete_is_refused_for_a_finding_raised_at_this_head() {
		let record = fresh();
		let earlier = holding(&record);
		let now = current(&record);
		assert_eq!(
			check(Some(&FindingState::Open), &FindingState::Obsolete, &record, &now, &[&earlier]),
			Outcome::Refused(Guard::Carried)
		);
	}

	#[test]
	fn verified_resolved_is_refused_for_a_finding_raised_at_this_head() {
		let record = fresh();
		let earlier = holding(&record);
		let now = current(&record);
		assert_eq!(
			check(Some(&FindingState::Open), &FindingState::VerifiedResolved, &record, &now, &[
				&earlier
			]),
			Outcome::Refused(Guard::Verified)
		);
	}

	#[test]
	fn verified_resolved_needs_reviewed_coverage_of_the_file_in_the_same_session() {
		let open = FindingState::Open;
		let verified = FindingState::VerifiedResolved;
		let record = carried();
		let refused = Outcome::Refused(Guard::Verified);
		let incomplete = FileCoverageStatus::Incomplete { reason: IncompleteReason::Truncated };
		for files in
			[vec![], vec![coverage("src/lib.rs", incomplete)], vec![reviewed("src/other.rs")]]
		{
			let mut now = current(&record);
			now.coverage = Recorded::Known(ReviewCoverage { files });
			let mut earlier = predecessor();
			earlier.coverage = Recorded::Known(ReviewCoverage { files: vec![reviewed("src/lib.rs")] });
			assert_eq!(check(Some(&open), &verified, &record, &now, &[&earlier]), refused);
		}

		let mut unrecorded = current(&record);
		unrecorded.coverage = Recorded::Unknown;
		let earlier = predecessor();
		assert_eq!(check(Some(&open), &verified, &record, &unrecorded, &[&earlier]), refused);

		let now = current(&record);
		assert_eq!(
			check(Some(&open), &verified, &record, &now, &[&earlier]),
			Outcome::Set(StateSetter::ReReview)
		);
	}

	#[test]
	fn verified_resolved_is_refused_while_a_live_finding_shares_file_and_category_whatever_the_anchor()
	 {
		let open = FindingState::Open;
		let verified = FindingState::VerifiedResolved;
		let earlier = predecessor();
		let record = carried();
		let with = |other: Finding| {
			let mut now = current(&record);
			now.findings.push(other);
			check(Some(&open), &verified, &record, &now, &[&earlier])
		};
		let refused = Outcome::Refused(Guard::Verified);
		let allowed = Outcome::Set(StateSetter::ReReview);
		let other = |state: Recorded<FindingState>, anchor: Option<&str>| Finding {
			state,
			anchor: anchor.map(Str::new),
			..fresh()
		};

		for state in states() {
			let live = matches!(
				state,
				FindingState::Open
					| FindingState::Fixed
					| FindingState::RejectedWithReason { .. }
					| FindingState::Waived
			);
			let expected = if live { refused } else { allowed };
			for anchor in [None, Some(""), Some("another line"), Some("for i in 0..len - 1 {")] {
				assert_eq!(
					with(other(Recorded::Known(state.clone()), anchor)),
					expected,
					"{state:?} {anchor:?}"
				);
			}
		}

		// An unknown category counts as every category.
		let unknown_category = Finding {
			category: Recorded::Unknown,
			..other(Recorded::Known(FindingState::Open), None)
		};
		assert_eq!(with(unknown_category), refused);
		// A state that was not recorded is not known to be settled.
		assert_eq!(with(other(Recorded::Unknown, None)), refused);

		let another_category = Finding {
			category: Recorded::Known(FindingCategory::Nit),
			..other(Recorded::Known(FindingState::Open), None)
		};
		assert_eq!(with(another_category), allowed);
		let mut another_file = other(Recorded::Known(FindingState::Open), None);
		another_file.details.file_path = Str::new("src/other.rs");
		assert_eq!(with(another_file), allowed);
	}

	#[test]
	fn a_carried_finding_with_another_base_is_refused() {
		let record =
			Finding { target: Recorded::Known(TargetRef::from(target('d', 'b'))), ..carried() };
		let mut same_base = session("S-0", 'd', 'b');
		same_base
			.findings
			.push(Finding { id: FindingId::from("F-1"), ..record.clone() });
		let mut session_base = session("S-0", 'a', 'b');
		session_base
			.findings
			.push(Finding { id: FindingId::from("F-1"), ..record.clone() });
		let now = current(&record);
		let open = FindingState::Open;
		for earlier in [&same_base, &session_base] {
			assert_eq!(check(None, &open, &record, &now, &[earlier]), Outcome::TargetMismatch);
			assert_eq!(
				check(Some(&open), &FindingState::Obsolete, &record, &now, &[earlier]),
				Outcome::Refused(Guard::Carried)
			);
			assert_eq!(
				check(Some(&open), &FindingState::VerifiedResolved, &record, &now, &[earlier]),
				Outcome::Refused(Guard::Verified)
			);
		}
	}

	#[test]
	fn a_finding_with_an_unknown_target_cannot_be_carried() {
		let record = Finding { target: Recorded::Unknown, ..carried() };
		let earlier = holding(&record);
		let now = current(&record);
		let open = FindingState::Open;
		assert_eq!(
			check(None, &open, &record, &now, &[&earlier]),
			Outcome::Set(StateSetter::Reviewer)
		);
		assert_eq!(
			check(Some(&open), &FindingState::Obsolete, &record, &now, &[&earlier]),
			Outcome::Refused(Guard::Carried)
		);
		assert_eq!(
			check(Some(&open), &FindingState::VerifiedResolved, &record, &now, &[&earlier]),
			Outcome::Refused(Guard::Verified)
		);
	}

	#[test]
	fn g6_names_who_sets_each_state() {
		let earlier = predecessor();
		let (carried, fresh) = (carried(), fresh());
		let (with_carried, with_fresh) = (current(&carried), current(&fresh));
		let open = FindingState::Open;
		let legal = [
			(None, FindingState::Open, &fresh, &with_fresh, StateSetter::Reviewer),
			(None, FindingState::Open, &carried, &with_carried, StateSetter::Revalidation),
			(Some(&open), FindingState::Fixed, &carried, &with_carried, StateSetter::HumanOrApproval),
			(
				Some(&open),
				FindingState::RejectedWithReason { reason: reason("not a bug") },
				&carried,
				&with_carried,
				StateSetter::HumanOrApproval,
			),
			(Some(&open), FindingState::Waived, &carried, &with_carried, StateSetter::HumanOrApproval),
			(Some(&open), FindingState::Obsolete, &carried, &with_carried, StateSetter::Revalidation),
			(
				Some(&open),
				FindingState::VerifiedResolved,
				&carried,
				&with_carried,
				StateSetter::ReReview,
			),
		];
		for (from, to, record, now, setter) in legal {
			assert_eq!(
				check(from, &to, record, now, &[&earlier]),
				Outcome::Set(setter),
				"{from:?} -> {to:?}"
			);
		}
	}

	#[test]
	fn obsolete_is_set_by_revalidation_and_never_by_a_re_review() {
		let earlier = predecessor();
		let record = carried();
		let now = current(&record);
		let open = FindingState::Open;
		let obsolete = check(Some(&open), &FindingState::Obsolete, &record, &now, &[&earlier]);
		let verified =
			check(Some(&open), &FindingState::VerifiedResolved, &record, &now, &[&earlier]);
		assert_eq!(obsolete, Outcome::Set(StateSetter::Revalidation));
		assert_eq!(verified, Outcome::Set(StateSetter::ReReview));
		assert_ne!(obsolete, verified);
		for from in iter::once(None).chain(states().iter().map(Some)) {
			for record in [carried(), fresh()] {
				let now = current(&record);
				let got = check(from, &FindingState::Obsolete, &record, &now, &[&earlier]);
				assert_ne!(got, Outcome::Set(StateSetter::ReReview), "{from:?}");
			}
		}
	}
}
