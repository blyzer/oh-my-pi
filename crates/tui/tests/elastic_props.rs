//! Property checks mirroring the safety invariants in `ElasticSlots.tla`.

use omp_tui::{
	Prop, Size, anim,
	components::{Markdown, Pre},
	slots::{
		BlockId, BlockState, Claim, Delivered, Geometry, Mode, ResizePolicy, STREAM_ID, Slots,
		allocate_geometry, geometry_for,
	},
};
use proptest::prelude::*;

fn history(slots: &Slots) -> Vec<(u32, u32, String)> {
	slots
		.logical_history()
		.map(|row| (row.block().get(), row.ordinal(), row.text().to_owned()))
		.collect()
}

fn assert_prefix<T: PartialEq + core::fmt::Debug>(before: &[T], after: &[T]) {
	assert!(after.starts_with(before), "logical history lost or reordered a committed prefix");
}

proptest! {
	/// Mirrors `LifecycleShape`, `Capacity`, `ExactCommittedHistory`,
	/// `NoPrematureHistory`, `ScreenCapacity`, and the history action laws.
	#[test]
	fn inductive_invariant_capacity_and_history_prefix_monotonicity(
		width in 4_u16..40,
		height in 1_u16..8,
		mutable_updates in prop::collection::vec("[a-z]{0,18}", 1..12),
		append_lines in prop::collection::vec("[A-Z]{1,12}", 1..12),
		acks in prop::collection::vec(0_usize..5, 1..30),
	) {
		let mut slots = Slots::new(width, height, ResizePolicy::Rebuild);
		let mutable = slots.open(Mode::Mutable);

		// Mutable snapshots are viewport-only regardless of how often they change.
		for snapshot in &mutable_updates {
			slots.set(mutable, snapshot.as_str());
			let before = history(&slots);
			let plan = slots.plan();
			prop_assert_eq!(plan.viewport().size(), Size::new(width, height));
			prop_assert!(plan.rows().is_empty());
			slots.commit(plan, Delivered::All);
			prop_assert_eq!(history(&slots), before);
			prop_assert_eq!(slots.state(mutable), BlockState::Active);
		}

		slots.finalize(mutable);
		let mut ack = acks.iter().copied().cycle();
		while slots.state(mutable) != BlockState::Committed {
			let before = history(&slots);
			let plan = slots.plan();
			prop_assert_eq!(plan.viewport().size(), Size::new(width, height));
			let delivered = ack.next().unwrap().max(1).min(plan.rows().len());
			let delivered = if delivered == plan.rows().len() {
				Delivered::All
			} else {
				Delivered::Partial(delivered)
			};
			slots.commit(plan, delivered);
			let after = history(&slots);
			assert_prefix(&before, &after);
		}

		let streaming = slots.open(Mode::AppendOnly);
		for line in &append_lines {
			let before = history(&slots);
			slots.append(streaming, line);
			slots.append(streaming, "\n");
			let plan = slots.plan();
			prop_assert_eq!(plan.viewport().size(), Size::new(width, height));
			let delivered = ack.next().unwrap().min(plan.rows().len());
			slots.commit(plan, Delivered::Partial(delivered));
			let after = history(&slots);
			assert_prefix(&before, &after);
			prop_assert!(after.iter().all(|(owner, _, _)| *owner <= streaming.get()));
		}
		slots.finalize(streaming);
		while slots.state(streaming) != BlockState::Committed {
			let before = history(&slots);
			let plan = slots.plan();
			let delivered = ack.next().unwrap().max(1).min(plan.rows().len());
			slots.commit(plan, Delivered::Partial(delivered));
			assert_prefix(&before, &history(&slots));
		}

		let final_history = history(&slots);
		let mut last = (0_u32, 0_u32);
		for &(owner, ordinal, _) in &final_history {
			prop_assert!(owner > last.0 || (owner == last.0 && ordinal == last.1 + 1));
			last = (owner, ordinal);
		}
		prop_assert_eq!(slots.state(mutable), BlockState::Committed);
		prop_assert_eq!(slots.state(streaming), BlockState::Committed);
	}
}

/// Rank of a geometry on the spec's ladder: larger means more detail.
const fn rank(geometry: Geometry) -> u8 {
	match geometry {
		Geometry::Full => 3,
		Geometry::Compact => 2,
		Geometry::Pulse => 1,
		Geometry::Hidden => 0,
	}
}

fn claims_of(spec: &[(usize, bool)]) -> Vec<Claim> {
	spec
		.iter()
		.map(|&(rows, contracts)| Claim { rows, contracts })
		.collect()
}

proptest! {
	 /// The host's allocation and the S2 query read one newest-first ladder: for blocks of at most
	 /// three rows that fit the window, `allocate_geometry` equals `Slots::geometry`.
	 #[test]
	 fn allocation_agrees_with_the_slots_geometry_query(
		  budget in 1_u16..12,
		  rows in prop::collection::vec(1_usize..=3, 1..12),
	 ) {
		  prop_assume!(rows.len() <= usize::from(budget));
		  let mut slots = Slots::new(20, budget, ResizePolicy::Rebuild);
		  let ids = rows
				.iter()
				.map(|&count| {
					 let id = slots.open(Mode::Mutable);
					 slots.set(id, Pre::new().text(vec!["x"; count].join("\n")));
					 id
				})
				.collect::<Vec<_>>();
		  let spec = rows.iter().map(|&rows| (rows, true)).collect::<Vec<_>>();
		  let painted = allocate_geometry(usize::from(budget), &claims_of(&spec));
		  for (id, painted) in ids.iter().zip(&painted) {
				prop_assert_eq!(slots.geometry(*id), painted.geometry);
		  }
	 }

	 /// Mirrors `ContractionAtPressureRise`: tightening the budget or admitting a newer block never
	 /// makes any block more detailed; painted heights respect their claims, never mismatch
	 /// `geometry_for`, and fit the budget whenever all-pulse fits.
	 #[test]
	 fn allocation_only_contracts_as_pressure_rises(
		  budget in 0_usize..40,
		  spec in prop::collection::vec((0_usize..9, any::<bool>()), 0..10),
		  newer in (0_usize..9, any::<bool>()),
		  shrink in 1_usize..8,
	 ) {
		  let claims = claims_of(&spec);
		  let base = allocate_geometry(budget, &claims);
		  prop_assert_eq!(base.len(), claims.len());
		  for (claim, painted) in claims.iter().zip(&base) {
				prop_assert!(painted.rows <= claim.rows);
				prop_assert_eq!(painted.geometry, geometry_for(painted.rows));
				if claim.contracts {
					 prop_assert!(painted.rows >= claim.rows.min(1));
				} else {
					 prop_assert_eq!(painted.rows, claim.rows);
				}
		  }
		  let fixed: usize = claims.iter().filter(|c| !c.contracts).map(|c| c.rows).sum();
		  let floor: usize = claims.iter().filter(|c| c.contracts).map(|c| c.rows.min(1)).sum();
		  if fixed + floor <= budget {
				prop_assert!(base.iter().map(|painted| painted.rows).sum::<usize>() <= budget);
		  }
		  let tighter = allocate_geometry(budget.saturating_sub(shrink), &claims);
		  for (before, after) in base.iter().zip(&tighter) {
				prop_assert!(after.rows <= before.rows, "a smaller budget made a block taller");
		  }
		  let mut more = spec.clone();
		  more.push(newer);
		  let grown = allocate_geometry(budget, &claims_of(&more));
		  for (before, after) in base.iter().zip(&grown) {
				prop_assert!(after.rows <= before.rows, "a newer block made an older one taller");
		  }
	 }
}

proptest! {
	/// Mirrors `GeometryFloor` (a visible active block is at least a pulse; a finalized or
	/// committed block is hidden while `EagerHide` is FALSE), the reservation half of
	/// `ReservationFits` (visible blocks each hold a row and fit the viewport; this crate paints
	/// no summary row), `ContractionAtPressureRise` for the step that opens a block (no live
	/// block's geometry rises), and `FinalizeWritesNothing` (finalizing leaves history unchanged).
	#[test]
	fn geometry_floor_reservation_contraction_and_finalize_neutrality(
		width in 4_u16..40,
		height in 1_u16..8,
		ops in prop::collection::vec((0_u8..5, 0_usize..8, "[a-z ]{0,14}"), 1..40),
	) {
		let mut slots = Slots::new(width, height, ResizePolicy::Rebuild);
		let mut ids: Vec<BlockId> = Vec::new();
		for (op, pick, text) in &ops {
			let active = ids
				.iter()
				.copied()
				.filter(|id| slots.state(*id) == BlockState::Active)
				.collect::<Vec<_>>();
			let before = active
				.iter()
				.map(|id| (*id, slots.geometry(*id)))
				.collect::<Vec<_>>();
			let history_before = history(&slots);
			match *op {
				0 => ids.push(slots.open(Mode::AppendOnly)),
				1 if !active.is_empty() => slots.append(active[pick % active.len()], text),
				2 if !active.is_empty() => slots.finalize(active[pick % active.len()]),
				3 => {
					let plan = slots.plan();
					slots.commit(plan, Delivered::All);
				}
				4 => {
					let rows = u16::try_from(*pick % 8 + 1).expect("viewport rows are small");
					slots.resize(width, rows);
				}
				_ => {}
			}
			if *op == 2 {
				prop_assert_eq!(history(&slots), history_before, "finalize wrote history");
			}
			if *op == 0 {
				for (id, geometry) in &before {
					if slots.state(*id) == BlockState::Active {
						prop_assert!(
							rank(slots.geometry(*id)) <= rank(*geometry),
							"opening a block raised a live block's geometry",
						);
					}
				}
			}
			let live = ids
				.iter()
				.copied()
				.filter(|id| slots.state(*id) == BlockState::Active)
				.collect::<Vec<_>>();
			let window = usize::from(slots.viewport_height());
			let visible = &live[live.len().saturating_sub(window)..];
			let mut shown = 0_usize;
			for id in &ids {
				let geometry = slots.geometry(*id);
				if slots.state(*id) == BlockState::Active && visible.contains(id) {
					prop_assert!(geometry != Geometry::Hidden, "a visible active block is hidden");
					shown += 1;
				} else {
					prop_assert_eq!(geometry, Geometry::Hidden);
				}
			}
			prop_assert!(shown <= window, "visible blocks exceed the viewport rows");
		}
	}
}

#[test]
fn resize_is_logically_neutral_for_every_policy() {
	for policy in [ResizePolicy::Preserve, ResizePolicy::Append, ResizePolicy::Rebuild] {
		let mut slots = Slots::new(12, 3, policy);
		let id = slots.open(Mode::AppendOnly);
		slots.append(id, "first\nsecond\n");
		slots.finalize(id);
		let plan = slots.plan();
		slots.commit(plan, Delivered::All);
		let before = history(&slots);

		slots.resize(7, 2);
		assert_eq!(history(&slots), before);
		let plan = slots.plan();
		assert_eq!(plan.viewport().size(), Size::new(7, 2));
		assert_eq!(plan.rebuild(), policy == ResizePolicy::Rebuild);
		slots.commit(plan, Delivered::All);
		assert_eq!(history(&slots), before);
	}
}

#[test]
fn partial_delivery_restages_exact_undelivered_suffix() {
	let mut slots = Slots::new(20, 2, ResizePolicy::Rebuild);
	let id = slots.open(Mode::AppendOnly);
	slots.append(id, "one\ntwo\nthree\n");
	slots.finalize(id);

	let first = slots.plan();
	assert_eq!(first.rows().len(), 3);
	let suffix = first.rows()[1..]
		.iter()
		.map(|row| row.logical().clone())
		.collect::<Vec<_>>();
	slots.commit(first, Delivered::Partial(1));
	assert_eq!(slots.logical_history().count(), 1);

	let retry = slots.plan();
	assert_eq!(retry.rows().len(), 2);
	assert_eq!(
		retry
			.rows()
			.iter()
			.map(|row| row.logical().clone())
			.collect::<Vec<_>>(),
		suffix,
	);
	slots.commit(retry, Delivered::All);
	assert_eq!(slots.logical_history().count(), 3);
	assert_eq!(slots.state(id), BlockState::Committed);
}

/// ADR 0034 D9b production path: the host retires the maximal contiguous
/// finalized prefix into history in creation order. A block finalized behind
/// an active one waits for its turn; an append-only head contributes only
/// the rows it has not already streamed; every committed row lands exactly
/// once.
#[test]
fn retirement_commits_the_contiguous_finalized_prefix_in_creation_order() {
	let width = 24;
	let mut slots = Slots::new(width, 2, ResizePolicy::Rebuild);

	// The user prompt seals as soon as it is written (finalize writes nothing).
	let user = slots.open(Mode::Mutable);
	slots.set(user, Pre::new().text("run the suite"));
	slots.finalize(user);

	// The assistant answer is the append-only head: under row pressure its
	// stable prefix streams into history while the block stays live.
	let answer = slots.open_with(
		Mode::AppendOnly,
		Markdown::new()
			.with(Prop::Id, STREAM_ID)
			.with(Prop::Reveal, "264ms"),
	);
	let source = "alpha one\nalpha two\nalpha three\nalpha four\nalpha five\n";
	slots.append(answer, source);
	let mut now = std::time::Duration::ZERO;
	for _ in 0..400 {
		now += anim::FRAME + std::time::Duration::from_millis(1);
		slots.tick(now);
		let plan = slots.plan();
		slots.commit(plan, Delivered::All);
		if slots.emitted(answer) > 0 {
			break;
		}
	}
	let streamed = slots.emitted(answer);
	assert!(streamed > 0, "the append-only head streamed stable rows mid-answer");
	slots.finalize(answer);

	// A tool card is still running when the next answer part finalizes: the
	// finalized block behind the active one cannot cross it into history.
	let tool = slots.open(Mode::Mutable);
	slots.set(tool, Pre::new().text("running tool"));
	let later = slots.open_with(
		Mode::AppendOnly,
		Markdown::new()
			.with(Prop::Id, STREAM_ID)
			.with(Prop::Reveal, "264ms"),
	);
	slots.append(later, "omega tail\n");
	slots.finalize(later);
	assert_eq!(slots.state(later), BlockState::Finalized);

	// Deliver everything the ledger will stage while the tool runs.
	loop {
		let plan = slots.plan();
		let rows = plan.rows().len();
		slots.commit(plan, Delivered::All);
		if rows == 0 {
			break;
		}
	}
	let prefix = history(&slots);
	assert!(
		prefix
			.iter()
			.all(|(owner, ..)| *owner == user.get() || *owner == answer.get()),
		"only the contiguous finalized prefix may commit: {prefix:?}"
	);
	let answer_rows = prefix
		.iter()
		.filter(|(owner, ..)| *owner == answer.get())
		.count();
	assert!(answer_rows >= streamed, "the streamed prefix is retained, got {answer_rows}");

	// The tool settles: the rest of the finalized prefix retires in creation
	// order — tool rows, then the waiting answer tail — exactly once.
	slots.finalize(tool);
	loop {
		let plan = slots.plan();
		let rows = plan.rows().len();
		slots.commit(plan, Delivered::All);
		if rows == 0 {
			break;
		}
	}
	let full = history(&slots);
	assert_eq!(full.len(), prefix.len() + slots.stream_rows(tool).max(1) + 1);
	let mut last = (0_u32, 0_u32);
	for &(owner, ordinal, _) in &full {
		assert!(owner > last.0 || (owner == last.0 && ordinal == last.1 + 1));
		last = (owner, ordinal);
	}
	assert_eq!(full.last().map(|(_, _, text)| text.as_str()), Some("omega tail"));
	assert!(slots.plan().rows().is_empty(), "committed rows are never re-emitted");
	assert_eq!(slots.state(user), BlockState::Committed);
	assert_eq!(slots.state(answer), BlockState::Committed);
	assert_eq!(slots.state(tool), BlockState::Committed);
	assert_eq!(slots.state(later), BlockState::Committed);
}
