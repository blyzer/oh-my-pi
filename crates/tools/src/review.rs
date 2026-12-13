//! Review-finding parsing and stable priority normalization.
//!
//! The types and functions live in `omp-review` (ADR 0082 S1). This module
//! keeps the `omp_tools::review` path resolving for existing callers.

pub use omp_review::{
	FindingDetails, FindingPriority, OverallCorrectness, ReviewVerdict, normalize_finding_priority,
	parse_finding_details, parse_review_verdict, verdict_summary,
};
