//! Held-out evaluation gate for `/ratchet` (ADR 0061, slice R0).
//!
//! The gate decides whether one change to a prompt or configuration surface is
//! kept. A flow freezes a stratified train/test split
//! ([`FlowState::split_cases`]); each round compares the candidate's per-case
//! means with the best round's ([`paired`]) and keeps the change only when the
//! target improves outside noise on both splits and no guardrail regresses
//! ([`FlowState::gate`]).
//!
//! The crate is pure: no I/O, no clock, no randomness of its own. The caller
//! supplies the seed, the rows and their priced cost. The rules port `OMPv1`
//! `ratchet.ts` at `c308970263`; the tests pin them with golden vectors
//! produced by running the upstream functions.

mod digest;
mod gate;
mod prng;
mod rows;
mod split;
mod stats;

pub use digest::{FileEntry, PlanInput, PriceOverride, files_digest, plan_digest};
pub use gate::{
	Best, DEFAULT_PLATEAU, Decision, FlowState, GateError, GateOutcome, Goal, PlanError, Progress,
	Reason, Round, SplitDeltas, Stop, Variant, VariantData, VariantError, Warning,
};
pub use prng::Mulberry32;
pub use rows::{CaseMeans, Row, RowError, paired};
pub use split::{DEFAULT_TEST_FRACTION, MIN_SPLIT_CASES, Split, SplitError, split_cases};
pub use stats::{
	Direction, NORMAL_CRITICAL, PairedDelta, SplitSummary, T_CRITICAL, Verdict, mean_and_half,
	paired_delta, t_critical,
};
