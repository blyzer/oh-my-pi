//! Row allocation for blocks that change in place (ADR 0034, "Viewport geometry
//! (cutover plan)").
//!
//! `allocate_geometry` is the host's budget-aware counterpart of
//! `Slots::geometry`: the same newest-first discipline, but fed the rows the
//! host really has and the settled height of each card, and it reads every
//! height through `geometry_for`.

use omp_tui::slots::{Claim, Geometry, Painted, allocate_geometry};

/// `(rows, contracts)` per block, oldest first.
fn paint(budget: usize, spec: &[(usize, bool)]) -> Vec<(Geometry, usize)> {
	let claims = spec
		.iter()
		.map(|&(rows, contracts)| Claim { rows, contracts })
		.collect::<Vec<_>>();
	allocate_geometry(budget, &claims)
		.into_iter()
		.map(|Painted { geometry, rows }| (geometry, rows))
		.collect()
}

const FULL5: (Geometry, usize) = (Geometry::Full, 5);
const COMPACT: (Geometry, usize) = (Geometry::Compact, 2);
const PULSE: (Geometry, usize) = (Geometry::Pulse, 1);

#[test]
fn nothing_contracts_while_there_is_room() {
	// Q1: a finished block keeps its settled height while the rows are there.
	assert_eq!(paint(15, &[(5, true); 3]), [FULL5; 3]);
	assert_eq!(paint(40, &[(5, true); 3]), [FULL5; 3]);
}

#[test]
fn the_oldest_block_contracts_first_as_pressure_rises() {
	let cards = [(5, true); 3];
	assert_eq!(paint(14, &cards), [COMPACT, FULL5, FULL5]);
	assert_eq!(paint(11, &cards), [PULSE, FULL5, FULL5]);
	assert_eq!(paint(10, &cards), [PULSE, COMPACT, FULL5]);
	assert_eq!(paint(7, &cards), [PULSE, PULSE, FULL5]);
	assert_eq!(paint(6, &cards), [PULSE, PULSE, COMPACT]);
	assert_eq!(paint(3, &cards), [PULSE; 3]);
}

#[test]
fn pressure_beyond_all_pulses_is_left_to_the_caller() {
	// Three contracting blocks need three rows even as pulses; with two the host
	// retires.
	assert_eq!(paint(2, &[(5, true); 3]), [PULSE; 3]);
	assert_eq!(paint(0, &[(5, true); 3]), [PULSE; 3]);
}

#[test]
fn blocks_that_never_contract_keep_their_rows() {
	// Q2: assistant text, user bubbles and notices are fixed cost.
	let spec = [(4, false), (5, true), (5, true)];
	assert_eq!(paint(10, &spec), [(Geometry::Full, 4), PULSE, FULL5]);
	assert_eq!(paint(30, &spec), [(Geometry::Full, 4), FULL5, FULL5]);
	assert_eq!(paint(1, &[(2, false), (1, false)]), [(Geometry::Compact, 2), PULSE]);
}

#[test]
fn a_block_is_never_painted_taller_than_its_own_height() {
	assert_eq!(paint(99, &[(2, true), (1, true), (0, true)]), [
		COMPACT,
		PULSE,
		(Geometry::Hidden, 0)
	]);
	assert_eq!(paint(99, &[(7, true)]), [(Geometry::Full, 7)]);
}

#[test]
fn an_empty_block_holds_no_rows_and_is_not_charged_a_pulse() {
	// room = 3 - 2 pulses: the 5-row card still affords its compact form.
	assert_eq!(paint(3, &[(0, true), (5, true), (5, true)]), [
		(Geometry::Hidden, 0),
		PULSE,
		COMPACT
	]);
}

#[test]
fn an_older_block_never_gains_detail_because_a_newer_one_shrank() {
	// Regression: a greedy fill gave the 2-row card its full height at budget 5
	// (the 5-row card had contracted and freed a row) but only a pulse at budget
	// 6.
	let spec = [(2, true), (5, true)];
	assert_eq!(paint(7, &spec), [COMPACT, FULL5]);
	assert_eq!(paint(6, &spec), [PULSE, FULL5]);
	assert_eq!(paint(5, &spec), [PULSE, COMPACT]);
	assert_eq!(paint(4, &spec), [PULSE, COMPACT]);
	assert_eq!(paint(3, &spec), [PULSE, COMPACT]);
	assert_eq!(paint(2, &spec), [PULSE, PULSE]);
}
