//! The host side of a judge's verdict (ADR 0053 D4).
//!
//! A judging phase answers with the one JSON object of D4-G3. This module
//! holds the instruction that asks for that object and the function that turns
//! the answer into a [`PhaseResult`], so the prompt and the parse change
//! together. There is no first-word fallback (D4-G11).
//!
//! The answer is untrusted. It reaches a settle only as parsed fields: the
//! feedback of a `reject` or `needs_human`, the criteria and the scores. A
//! rejection the host writes itself carries a [`SettleReason`] and a
//! diagnostic that holds no judge text.

use omp_core::{Str, StrMut};
use omp_journal::runlog::{CriterionRecord, EvidenceRef, SettleReason};
use omp_review::{CriterionVerdict, Decision, parse_verdict};
use strum::IntoStaticStr;

use super::PhaseResult;

/// The verdict the instruction shows a judge. A test parses it, so the shape a
/// judge is told to copy is one [`parse_verdict`] takes.
const EXAMPLE: &str =
	r#"{"decision":"reject","feedback":"The error path has no test.","criteria":[]}"#;

/// Ends a judging phase's prompt with the instruction to answer with the one
/// JSON object of ADR 0053 D4-G3 (D4-G11).
///
/// No phase can declare criteria yet (D5 is gated), so the instruction asks
/// for an empty `criteria` list: [`settle`] does not count an accept that names
/// a criterion the phase does not declare.
pub(super) fn push_instruction(text: &mut StrMut) {
	text.push_str(
		"Answer with exactly one JSON object and nothing else: no prose before or after it and no \
		 code fence. For example:\n",
	);
	text.push_str(EXAMPLE);
	text.push_str(
		"\n`decision` is `accept` when the work meets the bar, `reject` when it does not, or \
		 `needs_human` when a person must decide. `feedback` is a string: on `reject` and \
		 `needs_human` it states exactly what must change, and it may be empty only on `accept`. \
		 This phase declares no criteria, so `criteria` is `[]`. `confidence` and `probability` are \
		 optional numbers from 0 to 1. Any other key is an error.",
	);
}

/// Settles a judge's whole answer (ADR 0053 D4-G1, D4-G6, D4-G9, RF-2).
///
/// `declared` holds the criterion ids the phase declares.
///
/// - `accept` settles accepted when the host counts it (D4-G6). When it does
///   not, the phase settles rejected with `verdict` `reject`, the reason
///   `accept-not-counted` and the host's diagnostic as the correction (RF-2).
/// - `reject` settles rejected with the judge's feedback as the correction.
/// - `needs_human` settles as `reject` does until a Run state exists. Its
///   settle string is `needs-human` (D4-G1).
/// - An answer that does not parse settles rejected with the reason
///   `verdict-unparseable`. The correction is the name of the D4-G2 rule the
///   answer broke and nothing else: no key, no criterion index, no parser
///   sentence and never the answer (RF-5a).
///
/// The judge's criteria and scores stay on every settle whose answer parsed,
/// with `met` as the judge returned it (RF-1).
pub(super) fn settle(answer: &str, declared: &[Str]) -> PhaseResult {
	let verdict = match parse_verdict(answer) {
		Ok(verdict) => verdict,
		Err(error) => {
			return PhaseResult {
				accepted:     false,
				feedback:     Str::new_static(error.rule().into()),
				verdict:      Some(Str::new_static("reject")),
				independent:  None,
				independence: None,
				reason:       Some(Str::new_static(SettleReason::VerdictUnparseable.into())),
				criteria:     None,
				confidence:   None,
				probability:  None,
				refusal:      None,
				facts:        None,
				hint:         None,
			};
		},
	};
	let criteria = criterion_records(verdict.criteria);
	let (accepted, feedback, settled, reason) = match verdict.decision {
		Decision::Accept => match accept_refusal(declared, &criteria) {
			None => (true, Str::empty(), "accept", None),
			Some(diagnostic) => (false, diagnostic, "reject", Some(SettleReason::AcceptNotCounted)),
		},
		Decision::Reject => (false, verdict.feedback, "reject", None),
		Decision::NeedsHuman => (false, verdict.feedback, "needs-human", None),
	};
	PhaseResult {
		accepted,
		feedback,
		verdict: Some(Str::new_static(settled)),
		independent: None,
		independence: None,
		reason: reason.map(|code| Str::new_static(code.into())),
		criteria: Some(criteria),
		confidence: verdict.confidence.map(per_thousand),
		probability: verdict.probability.map(per_thousand),
		refusal: None,
		facts: None,
		hint: None,
	}
}

/// The settle's record of the criteria a judge returned (ADR 0053 D4-G9,
/// RF-1).
///
/// `met` is the judge's value. `resolved` is `false` for every reference and
/// `digest` is absent, because a reference resolves only against the evidence
/// bundle (D4-G8, RF-11) and the host builds no bundle yet (D6 is gated). The
/// record says the host did not resolve the reference; it never says a
/// reference is good.
fn criterion_records(criteria: Vec<CriterionVerdict>) -> Vec<CriterionRecord> {
	criteria
		.into_iter()
		.map(|criterion| CriterionRecord {
			id:       criterion.id,
			met:      criterion.met,
			evidence: criterion
				.evidence
				.into_iter()
				.map(|reference| EvidenceRef { reference, resolved: false, digest: None })
				.collect(),
		})
		.collect()
}

/// Why a declared criterion is not satisfied (ADR 0053 RF-2).
#[derive(Clone, Copy, Debug, Eq, IntoStaticStr, PartialEq)]
#[strum(serialize_all = "kebab-case")]
enum Unsatisfied {
	/// The verdict has no entry for the id.
	Missing,
	/// The judge returned `met: false`.
	Unmet,
	/// The entry names no evidence.
	NoEvidence,
	/// The host did not resolve one of the entry's references.
	Unresolved,
}

/// Decides whether the host counts a judge's `accept` (ADR 0053 D4-G6, RF-1).
///
/// The accept counts, and this returns `None`, when every declared id has an
/// entry with `met: true`, at least one reference and every reference
/// resolved, and the verdict names no id the phase does not declare. A phase
/// that declares no criteria therefore accepts with an empty list.
///
/// Otherwise this returns the RF-2 diagnostic: each declared id that failed
/// with its one cause, and how many ids the phase does not declare. It is
/// built from the phase's own ids and host words only. It echoes no id the
/// judge chose, no feedback and no evidence string.
fn accept_refusal(declared: &[Str], criteria: &[CriterionRecord]) -> Option<Str> {
	let failed: Vec<(&Str, Unsatisfied)> = declared
		.iter()
		.filter_map(|id| {
			let cause = match criteria.iter().find(|criterion| criterion.id == *id) {
				None => Unsatisfied::Missing,
				Some(criterion) if !criterion.met => Unsatisfied::Unmet,
				Some(criterion) if criterion.evidence.is_empty() => Unsatisfied::NoEvidence,
				Some(criterion) if criterion.evidence.iter().any(|evidence| !evidence.resolved) => {
					Unsatisfied::Unresolved
				},
				Some(_) => return None,
			};
			Some((id, cause))
		})
		.collect();
	let unknown = criteria
		.iter()
		.filter(|criterion| !declared.contains(&criterion.id))
		.count();
	if failed.is_empty() && unknown == 0 {
		return None;
	}

	let mut text = StrMut::new("The accept was not counted.");
	if !failed.is_empty() {
		text.push_str(" Criteria not satisfied: ");
		for (index, (id, cause)) in failed.iter().enumerate() {
			if index > 0 {
				text.push_str(", ");
			}
			text.push_str(id.as_str());
			text.push_str(" (");
			text.push_str(<&'static str>::from(*cause));
			text.push(')');
		}
		text.push('.');
	}
	if unknown > 0 {
		text.push_str(&format!(" Criteria the phase does not declare: {unknown}."));
	}
	Some(text.freeze())
}

/// A score as an integer per thousand (ADR 0053 D4-G9): the value times 1000,
/// rounded to the nearest integer. The parser admits only finite scores from
/// 0 to 1, so the result is 0 to 1000.
fn per_thousand(score: f64) -> u16 {
	(score * 1000.0).round() as u16
}

#[cfg(test)]
mod tests {
	use omp_review::{CriterionKey, VerdictKey, VerdictParseError};

	use super::*;

	/// Text only a judge could have written. No host diagnostic may hold it.
	const JUDGE_TEXT: &str = "JUDGE-WROTE-THIS";

	fn ids(ids: &[&'static str]) -> Vec<Str> {
		ids.iter().copied().map(Str::new_static).collect()
	}

	fn reason(code: SettleReason) -> Str {
		Str::new_static(code.into())
	}

	const fn reject() -> Str {
		Str::new_static("reject")
	}

	#[test]
	fn the_instruction_shows_a_verdict_the_parser_takes() {
		let mut text = StrMut::new("");
		push_instruction(&mut text);
		let text = text.freeze();
		assert!(text.contains(EXAMPLE));
		assert!(text.contains("needs_human"));
		parse_verdict(EXAMPLE).expect("the example a judge copies must parse");
		// The example settles as the judge's own rejection.
		let result = settle(EXAMPLE, &[]);
		assert!(!result.accepted);
		assert_eq!(result.feedback, "The error path has no test.");
	}

	#[test]
	fn an_accept_with_no_declared_criteria_and_an_empty_list_counts() {
		let result =
			settle(&format!(r#"{{"decision":"accept","feedback":"{JUDGE_TEXT}","criteria":[]}}"#), &[
			]);
		assert!(result.accepted);
		assert_eq!(result.verdict.as_deref(), Some("accept"));
		assert_eq!(result.reason, None);
		assert_eq!(result.criteria, Some(Vec::new()));
		assert_eq!((result.confidence, result.probability), (None, None));
		// An acceptance carries no correction, so the judge's remark is not kept.
		assert!(result.feedback.is_empty());
	}

	#[test]
	fn a_reject_settles_rejected_with_the_judges_feedback_and_criteria() {
		let result = settle(
			r#"{"decision":"reject","feedback":"c2 is unmet: no test covers the error path.",
			    "criteria":[{"id":"c1","met":true,"evidence":["gate:unit-tests"]},
			                {"id":"c2","met":false,"evidence":[]}],
			    "confidence":0.8,"probability":null}"#,
			&[],
		);
		assert!(!result.accepted);
		assert_eq!(result.verdict, Some(reject()));
		assert_eq!(result.feedback, "c2 is unmet: no test covers the error path.");
		assert_eq!(result.reason, None, "a judge's own reject is not a host rejection");
		// The phase declares no criteria; the ones the judge returned are kept.
		assert_eq!(
			result.criteria,
			Some(vec![
				CriterionRecord {
					id:       Str::new_static("c1"),
					met:      true,
					evidence: vec![EvidenceRef {
						reference: Str::new_static("gate:unit-tests"),
						resolved:  false,
						digest:    None,
					}],
				},
				CriterionRecord {
					id:       Str::new_static("c2"),
					met:      false,
					evidence: Vec::new(),
				},
			])
		);
		assert_eq!(result.confidence, Some(800));
		assert_eq!(result.probability, None);
	}

	#[test]
	fn needs_human_settles_as_a_reject_does() {
		let answer = |decision: &str| {
			format!(
				r#"{{"decision":"{decision}","feedback":"A person must pick the API.","criteria":[]}}"#
			)
		};
		let human = settle(&answer("needs_human"), &[]);
		let rejected = settle(&answer("reject"), &[]);
		assert!(!human.accepted);
		assert_eq!(human.feedback, "A person must pick the API.");
		assert_eq!(human.reason, None, "a judge's own needs_human is not a host rejection");
		// Only the settle string tells the two apart (D4-G1).
		assert_eq!(human.verdict.as_deref(), Some("needs-human"));
		assert_eq!(PhaseResult { verdict: Some(reject()), ..human }, rejected);
	}

	#[test]
	fn an_unparseable_answer_rejects_without_the_raw_answer() {
		let answers = [
			// The form the first-word parse took. It is prose now (D4-G11).
			format!("ACCEPT {JUDGE_TEXT}"),
			format!(
				"```json\n{{\"decision\":\"accept\",\"feedback\":\"{JUDGE_TEXT}\",\"criteria\":[]}}\\
				 n```"
			),
			format!(r#"{{"decision":"accept","feedback":"","criteria":[],"{JUDGE_TEXT}":true}}"#),
			format!(r#"{{"decision":"{JUDGE_TEXT}","feedback":"","criteria":[]}}"#),
			format!(r#"{{"decision":"reject","feedback":"","criteria":[],"note":"{JUDGE_TEXT}"}}"#),
			String::new(),
		];
		for answer in answers {
			let result = settle(&answer, &[]);
			assert!(!result.accepted, "{answer:?}");
			assert_eq!(result.verdict, Some(reject()), "{answer:?}");
			assert_eq!(result.reason, Some(reason(SettleReason::VerdictUnparseable)), "{answer:?}");
			assert!(!result.feedback.is_empty(), "{answer:?}: the correction names the failed rule");
			assert!(!result.feedback.contains(JUDGE_TEXT), "{answer:?}: {:?}", result.feedback);
			assert_eq!(result.criteria, None, "{answer:?}");
			assert_eq!((result.confidence, result.probability), (None, None), "{answer:?}");
		}
	}

	/// ADR 0053 RF-5a: one answer for each [`VerdictParseError`] variant. The
	/// correction is the rule's name and holds nothing else.
	#[test]
	fn unparseable_verdict_feedback_is_the_rule_name() {
		// `%J` stands for the judge's text.
		let top = |template: &str| template.replace("%J", JUDGE_TEXT);
		// A verdict that parses up to its `criteria` entries.
		let entries = |entries: &str| {
			top(&format!(r#"{{"decision":"reject","feedback":"%J","criteria":[{entries}]}}"#))
		};
		let index = 0;
		let key = CriterionKey::Met;
		let cases = [
			(top("ACCEPT %J"), VerdictParseError::NotOneJsonObject, "not-one-object"),
			(
				top(r#"{"decision":"accept","feedback":"","criteria":[],"%J":true}"#),
				VerdictParseError::UnknownKey,
				"unknown-key",
			),
			(
				entries(r#"{"id":"c0","met":true,"evidence":[],"%J":1}"#),
				VerdictParseError::CriterionUnknownKey { index },
				"unknown-key",
			),
			(
				top(r#"{"decision":"reject","feedback":"%J","criteria":[],"decision":"accept"}"#),
				VerdictParseError::DuplicateKey { key: VerdictKey::Decision },
				"duplicate-key",
			),
			(
				top(r#"{"decision":"accept","feedback":"","criteria":[],"%J":1,"%J":2}"#),
				VerdictParseError::DuplicateUnknownKey,
				"duplicate-key",
			),
			(
				entries(r#"{"id":"c0","met":true,"evidence":[],"met":false}"#),
				VerdictParseError::CriterionDuplicateKey { index, key },
				"duplicate-key",
			),
			(
				entries(r#"{"id":"c0","met":true,"evidence":[],"%J":1,"%J":2}"#),
				VerdictParseError::CriterionDuplicateUnknownKey { index },
				"duplicate-key",
			),
			(
				top(r#"{"feedback":"%J","criteria":[]}"#),
				VerdictParseError::MissingKey { key: VerdictKey::Decision },
				"missing-field",
			),
			(
				entries(r#"{"id":"c0","evidence":[]}"#),
				VerdictParseError::CriterionMissingKey { index, key },
				"missing-field",
			),
			(
				top(r#"{"decision":"reject","feedback":["%J"],"criteria":[]}"#),
				VerdictParseError::WrongType { key: VerdictKey::Feedback },
				"wrong-type",
			),
			(
				entries(r#"{"id":"c0","met":"%J","evidence":[]}"#),
				VerdictParseError::CriterionWrongType { index, key },
				"wrong-type",
			),
			(entries(r#""%J""#), VerdictParseError::CriterionNotObject { index }, "wrong-type"),
			(
				top(r#"{"decision":"%J","feedback":"","criteria":[]}"#),
				VerdictParseError::UnknownDecision,
				"unknown-decision",
			),
			(
				top(
					r#"{"decision":"reject","feedback":"","criteria":[{"id":"c0","met":false,"evidence":["%J"]}]}"#,
				),
				VerdictParseError::EmptyFeedback,
				"empty-feedback",
			),
			(
				top(r#"{"decision":"reject","feedback":"%J","criteria":[],"confidence":2}"#),
				VerdictParseError::ScoreOutOfRange { key: VerdictKey::Confidence },
				"score-out-of-range",
			),
			(
				entries(r#"{"id":"","met":true,"evidence":[]}"#),
				VerdictParseError::CriterionIdEmpty { index },
				"empty-criterion-id",
			),
			(
				entries(r#"{"id":"%J","met":true,"evidence":[]}"#),
				VerdictParseError::CriterionIdInvalid { index },
				"invalid-criterion-id",
			),
			(
				entries(r#"{"id":"c0","met":true,"evidence":[]},{"id":"c0","met":true,"evidence":[]}"#),
				VerdictParseError::CriterionIdRepeated { index: 1 },
				"duplicate-criterion-id",
			),
		];

		// Eighteen cases with eighteen distinct variants: every variant has one.
		let variants: Vec<_> = cases
			.iter()
			.map(|(_, error, _)| std::mem::discriminant(error))
			.collect();
		assert_eq!(variants.len(), 18);
		for (at, variant) in variants.iter().enumerate() {
			assert!(
				!variants.iter().take(at).any(|seen| seen == variant),
				"case {at} repeats a variant"
			);
		}

		for (answer, error, name) in cases {
			assert!(answer.contains(JUDGE_TEXT), "{answer}");
			assert_eq!(parse_verdict(&answer), Err(error), "{answer}");
			let result = settle(&answer, &[]);
			assert!(!result.accepted, "{answer}");
			assert_eq!(result.reason, Some(reason(SettleReason::VerdictUnparseable)), "{answer}");
			assert_eq!(result.feedback, name, "{answer}");
			assert!(!result.feedback.contains(JUDGE_TEXT), "{answer}");
			assert!(!answer.contains(name), "{answer}: the answer does not hold the name");
		}
	}

	/// ADR 0053 RF-2.
	#[test]
	fn host_refuses_accept_with_unsatisfied_criteria_and_writes_diagnostic() {
		let accept = |criteria: &str| {
			format!(r#"{{"decision":"accept","feedback":"{JUDGE_TEXT}","criteria":[{criteria}]}}"#)
		};
		let evidence = format!("file:{JUDGE_TEXT}:1");
		let cases = [
			// A declared id the verdict does not name.
			(ids(&["c1"]), String::new(), "c1 (missing)"),
			(
				ids(&["c1"]),
				format!(r#"{{"id":"c1","met":false,"evidence":["{evidence}"]}}"#),
				"c1 (unmet)",
			),
			(ids(&["c1"]), r#"{"id":"c1","met":true,"evidence":[]}"#.to_owned(), "c1 (no-evidence)"),
			// No reference resolves yet, so a met criterion with evidence is unresolved.
			(
				ids(&["c1"]),
				format!(r#"{{"id":"c1","met":true,"evidence":["{evidence}"]}}"#),
				"c1 (unresolved)",
			),
			// An id the phase does not declare. This is every id today.
			(
				ids(&[]),
				r#"{"id":"judge-chosen-id","met":true,"evidence":["diff"]}"#.to_owned(),
				"does not declare: 1",
			),
		];
		for (declared, criteria, cause) in cases {
			let result = settle(&accept(&criteria), &declared);
			assert!(!result.accepted, "{cause}");
			assert_eq!(result.verdict, Some(reject()), "{cause}");
			assert_eq!(result.reason, Some(reason(SettleReason::AcceptNotCounted)), "{cause}");
			assert!(result.feedback.contains(cause), "{cause}: {:?}", result.feedback);
			for judge_text in [JUDGE_TEXT, "judge-chosen-id", "diff"] {
				assert!(
					!result.feedback.contains(judge_text),
					"{cause}: the diagnostic holds judge text: {:?}",
					result.feedback
				);
			}
			// The judge's answer stays on the settle.
			assert!(result.criteria.is_some(), "{cause}");
		}
	}

	#[test]
	fn a_refusal_lists_each_failed_declared_id_with_one_cause() {
		let satisfied = CriterionRecord {
			id:       Str::new_static("c1"),
			met:      true,
			evidence: vec![EvidenceRef {
				reference: Str::new_static("gate:unit-tests"),
				resolved:  true,
				digest:    None,
			}],
		};
		let declared = ids(&["c1", "c2", "c3"]);
		assert_eq!(accept_refusal(&ids(&["c1"]), std::slice::from_ref(&satisfied)), None);
		assert_eq!(accept_refusal(&[], &[]), None);

		// `c2` is unmet and has no evidence: the first cause that applies is named.
		let unmet =
			CriterionRecord { id: Str::new_static("c2"), met: false, evidence: Vec::new() };
		let stray = CriterionRecord { id: Str::new_static("zz"), ..satisfied.clone() };
		let refusal = accept_refusal(&declared, &[satisfied, unmet, stray]).expect("a refusal");
		assert_eq!(
			refusal,
			"The accept was not counted. Criteria not satisfied: c2 (unmet), c3 (missing). Criteria \
			 the phase does not declare: 1."
		);
	}

	/// ADR 0053 RF-1.
	#[test]
	fn criterion_record_keeps_judge_met_and_host_resolution() {
		let result = settle(
			r#"{"decision":"accept","feedback":"",
			    "criteria":[{"id":"c1","met":true,"evidence":["artifact:report"]}]}"#,
			&ids(&["c1"]),
		);
		assert_eq!(
			result.criteria,
			Some(vec![CriterionRecord {
				id:       Str::new_static("c1"),
				met:      true,
				evidence: vec![EvidenceRef {
					reference: Str::new_static("artifact:report"),
					resolved:  false,
					digest:    None,
				}],
			}]),
			"the settle keeps the judge's `met: true` beside the host's `resolved: false`"
		);
		assert!(!result.accepted, "an unresolved reference leaves the criterion not satisfied");
		assert_eq!(result.reason, Some(reason(SettleReason::AcceptNotCounted)));
	}

	#[test]
	fn scores_are_integers_per_thousand() {
		for (score, expected) in
			[(0.0, 0), (0.8, 800), (0.0004, 0), (0.0006, 1), (0.9996, 1000), (1.0, 1000)]
		{
			assert_eq!(per_thousand(score), expected, "{score}");
		}
		let result = settle(
			r#"{"decision":"accept","feedback":"","criteria":[],"confidence":0.25,"probability":1}"#,
			&[],
		);
		assert_eq!((result.confidence, result.probability), (Some(250), Some(1000)));
	}
}
