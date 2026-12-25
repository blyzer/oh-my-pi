//! The flat verdict a judge returns, and its strict parser (ADR 0053 D4).
//!
//! A judge's answer is untrusted text. [`parse_verdict`] accepts exactly one
//! JSON object with the D4-G3 key set and checks it key by key (D4-G1, D4-G2,
//! D4-G10). A failure is a [`VerdictParseError`] that names the failed rule.
//! The error holds only values the host chose (a known key, a criterion
//! index), so no byte of the answer can reach a diagnostic (council ruling R3
//! of 2026-12-24).
//!
//! A key that occurs twice in the verdict object or in one `criteria` entry
//! rejects the answer. `serde_json::Value` keeps only the last of two such
//! members, so a later `"decision":"accept"` would replace an earlier
//! `"decision":"reject"` unseen. The parser therefore reads the answer into a
//! private tree that keeps every member.

use std::{
	collections::{BTreeMap, BTreeSet},
	fmt,
};

use omp_core::Str;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Unexpected, Visitor};
use serde_json::{Number, Value};
use strum::{Display, EnumString, IntoStaticStr};
use thiserror::Error;

use crate::{OverallCorrectness, ReviewVerdict, finite_confidence};

/// A judge's structured answer for one phase (ADR 0053 D4-G3).
///
/// [`parse_verdict`] is the only path from untrusted text to this type, which
/// is why it does not implement `Deserialize`. `decision` alone governs
/// acceptance: neither score changes it (D4-G10).
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
	/// What the judge decided.
	pub decision:    Decision,
	/// The correction for the next attempt. Empty only on
	/// [`Decision::Accept`].
	pub feedback:    Str,
	/// The judge's answer for each acceptance criterion. May be empty.
	pub criteria:    Vec<CriterionVerdict>,
	/// Judge confidence, finite and in the inclusive range 0..=1.
	pub confidence:  Option<f64>,
	/// Judge probability, finite and in the inclusive range 0..=1.
	pub probability: Option<f64>,
}

/// The three decisions a judge can return, spelled as on the wire.
#[derive(Clone, Copy, Debug, Display, EnumString, Eq, IntoStaticStr, PartialEq)]
#[strum(serialize_all = "snake_case")]
pub enum Decision {
	/// The work meets the assignment.
	Accept,
	/// The work does not meet the assignment.
	Reject,
	/// A person must decide.
	NeedsHuman,
}

/// The judge's answer for one acceptance criterion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CriterionVerdict {
	/// Criterion id: `[a-z0-9-]+`, unique within one verdict.
	pub id:       Str,
	/// Whether the judge holds the criterion met.
	pub met:      bool,
	/// References into the evidence bundle. The parser does not resolve them.
	pub evidence: Vec<Str>,
}

/// A key of the verdict object. No other key is allowed there.
#[derive(Clone, Copy, Debug, Display, EnumString, Eq, IntoStaticStr, PartialEq)]
#[strum(serialize_all = "snake_case")]
pub enum VerdictKey {
	/// `decision`, required.
	Decision,
	/// `feedback`, required.
	Feedback,
	/// `criteria`, required.
	Criteria,
	/// `confidence`, optional.
	Confidence,
	/// `probability`, optional.
	Probability,
}

/// A key of one `criteria` entry. All three are required and no other key is
/// allowed there.
#[derive(Clone, Copy, Debug, Display, EnumString, Eq, IntoStaticStr, PartialEq)]
#[strum(serialize_all = "snake_case")]
pub enum CriterionKey {
	/// `id`.
	Id,
	/// `met`.
	Met,
	/// `evidence`.
	Evidence,
}

/// The rule a judge's answer broke (ADR 0053 D4-G2).
///
/// Every variant holds host-chosen values only, so `Display` and `Debug`
/// never show text from the answer. A message is one fixed sentence with at
/// most one known key and one index, which bounds its size.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum VerdictParseError {
	/// The answer is not one JSON object and nothing else: it is prose, another
	/// JSON value, broken JSON, or an object followed by more text.
	#[error("the answer is not exactly one JSON object")]
	NotOneJsonObject,
	/// The verdict object has a key outside [`VerdictKey`].
	#[error("the verdict has a key that is not allowed")]
	UnknownKey,
	/// A key of [`VerdictKey`] occurs more than once in the verdict object.
	#[error("the key `{key}` is repeated in the verdict")]
	DuplicateKey {
		/// The repeated key.
		key: VerdictKey,
	},
	/// A key outside [`VerdictKey`] occurs more than once in the verdict
	/// object. That key is judge text, so the message does not name it.
	#[error("a key is repeated in the verdict")]
	DuplicateUnknownKey,
	/// A required verdict key is absent.
	#[error("the verdict is missing the required key `{key}`")]
	MissingKey {
		/// The absent key.
		key: VerdictKey,
	},
	/// A verdict key holds a JSON value of the wrong type.
	#[error("the verdict key `{key}` has the wrong type")]
	WrongType {
		/// The key with the wrong type.
		key: VerdictKey,
	},
	/// `decision` is a string outside the three [`Decision`] values.
	#[error("`decision` is not `accept`, `reject` or `needs_human`")]
	UnknownDecision,
	/// `feedback` is empty and the decision is not `accept`.
	#[error("`feedback` is empty on a decision that is not `accept`")]
	EmptyFeedback,
	/// `confidence` or `probability` is a number that is not finite or is
	/// outside 0..=1.
	#[error("`{key}` is not a finite number from 0 to 1")]
	ScoreOutOfRange {
		/// The score key.
		key: VerdictKey,
	},
	/// A `criteria` entry is not a JSON object.
	#[error("criteria[{index}] is not a JSON object")]
	CriterionNotObject {
		/// Zero-based position in `criteria`.
		index: usize,
	},
	/// A `criteria` entry has a key outside [`CriterionKey`].
	#[error("criteria[{index}] has a key that is not allowed")]
	CriterionUnknownKey {
		/// Zero-based position in `criteria`.
		index: usize,
	},
	/// A key of [`CriterionKey`] occurs more than once in a `criteria` entry.
	#[error("the key `{key}` is repeated in criteria[{index}]")]
	CriterionDuplicateKey {
		/// Zero-based position in `criteria`.
		index: usize,
		/// The repeated key.
		key:   CriterionKey,
	},
	/// A key outside [`CriterionKey`] occurs more than once in a `criteria`
	/// entry. That key is judge text, so the message does not name it.
	#[error("a key is repeated in criteria[{index}]")]
	CriterionDuplicateUnknownKey {
		/// Zero-based position in `criteria`.
		index: usize,
	},
	/// A `criteria` entry lacks one of its three keys.
	#[error("criteria[{index}] is missing the required key `{key}`")]
	CriterionMissingKey {
		/// Zero-based position in `criteria`.
		index: usize,
		/// The absent key.
		key:   CriterionKey,
	},
	/// A key of a `criteria` entry holds a JSON value of the wrong type.
	#[error("criteria[{index}] key `{key}` has the wrong type")]
	CriterionWrongType {
		/// Zero-based position in `criteria`.
		index: usize,
		/// The key with the wrong type.
		key:   CriterionKey,
	},
	/// A criterion id is the empty string.
	#[error("criteria[{index}] has an empty id")]
	CriterionIdEmpty {
		/// Zero-based position in `criteria`.
		index: usize,
	},
	/// A criterion id holds a character outside `[a-z0-9-]`.
	#[error("criteria[{index}] has an id that does not match `[a-z0-9-]+`")]
	CriterionIdInvalid {
		/// Zero-based position in `criteria`.
		index: usize,
	},
	/// A criterion id equals the id of an earlier entry.
	#[error("criteria[{index}] repeats the id of an earlier entry")]
	CriterionIdRepeated {
		/// Zero-based position in `criteria`.
		index: usize,
	},
}

impl VerdictParseError {
	/// The D4-G2 rule the answer broke (ADR 0053 RF-5a).
	///
	/// The eighteen variants map to eleven rules. The match has no wildcard
	/// arm: a new variant does not compile until it has a rule.
	pub const fn rule(self) -> VerdictRule {
		match self {
			Self::NotOneJsonObject => VerdictRule::NotOneObject,
			Self::UnknownKey | Self::CriterionUnknownKey { .. } => VerdictRule::UnknownKey,
			Self::DuplicateKey { .. }
			| Self::DuplicateUnknownKey
			| Self::CriterionDuplicateKey { .. }
			| Self::CriterionDuplicateUnknownKey { .. } => VerdictRule::DuplicateKey,
			Self::MissingKey { .. } | Self::CriterionMissingKey { .. } => VerdictRule::MissingField,
			Self::WrongType { .. }
			| Self::CriterionWrongType { .. }
			| Self::CriterionNotObject { .. } => VerdictRule::WrongType,
			Self::UnknownDecision => VerdictRule::UnknownDecision,
			Self::EmptyFeedback => VerdictRule::EmptyFeedback,
			Self::ScoreOutOfRange { .. } => VerdictRule::ScoreOutOfRange,
			Self::CriterionIdEmpty { .. } => VerdictRule::EmptyCriterionId,
			Self::CriterionIdInvalid { .. } => VerdictRule::InvalidCriterionId,
			Self::CriterionIdRepeated { .. } => VerdictRule::DuplicateCriterionId,
		}
	}
}

/// The name of a D4-G2 rule (ADR 0053 RF-5a).
///
/// Its kebab-case string is the whole `verdict-unparseable` feedback, so that
/// feedback holds no key, no criterion index and no parser sentence.
#[derive(Clone, Copy, Debug, Eq, IntoStaticStr, PartialEq)]
#[strum(serialize_all = "kebab-case")]
pub enum VerdictRule {
	/// The answer is not one JSON object and nothing else.
	NotOneObject,
	/// A required key is absent from the verdict or from a criterion entry.
	MissingField,
	/// A value has the wrong JSON type. A criterion entry that is not an
	/// object fails this rule.
	WrongType,
	/// `decision` is not one of the three values.
	UnknownDecision,
	/// `feedback` is empty and the decision is not `accept`.
	EmptyFeedback,
	/// A score is not a finite number from 0 to 1.
	ScoreOutOfRange,
	/// A criterion id is the empty string.
	EmptyCriterionId,
	/// A criterion id is not empty and does not match `[a-z0-9-]+`.
	InvalidCriterionId,
	/// A criterion id equals the id of an earlier entry.
	DuplicateCriterionId,
	/// The verdict or a criterion entry has a key that D4-G3 does not list.
	UnknownKey,
	/// A key is repeated, also when D4-G3 does not list it.
	DuplicateKey,
}

/// Parses a judge's whole answer as one strict verdict (ADR 0053 D4-G1,
/// D4-G2, D4-G10).
///
/// The answer must be one JSON object, with JSON whitespace allowed around
/// it and nothing else: no prose, no code fence, no second object. An absent
/// score and a `null` score both give `None`.
///
/// A key that occurs twice in the verdict object or in one `criteria` entry
/// rejects, whatever its values are. That rule runs before every other rule
/// of the same object, so no rule reads a member that a later one replaces.
pub fn parse_verdict(answer: &str) -> Result<Verdict, VerdictParseError> {
	let Ok(Json::Object(members)) = serde_json::from_str::<Json>(answer) else {
		return Err(VerdictParseError::NotOneJsonObject);
	};
	let object = unique(&members).map_err(|name| {
		name
			.parse::<VerdictKey>()
			.map_or(VerdictParseError::DuplicateUnknownKey, |key| VerdictParseError::DuplicateKey {
				key,
			})
	})?;
	if object.keys().any(|key| key.parse::<VerdictKey>().is_err()) {
		return Err(VerdictParseError::UnknownKey);
	}

	let decision = required(&object, VerdictKey::Decision)?
		.as_str()
		.ok_or(VerdictParseError::WrongType { key: VerdictKey::Decision })?
		.parse::<Decision>()
		.map_err(|_| VerdictParseError::UnknownDecision)?;
	let feedback = required(&object, VerdictKey::Feedback)?
		.as_str()
		.ok_or(VerdictParseError::WrongType { key: VerdictKey::Feedback })?;
	if feedback.is_empty() && decision != Decision::Accept {
		return Err(VerdictParseError::EmptyFeedback);
	}

	let entries = required(&object, VerdictKey::Criteria)?
		.as_array()
		.ok_or(VerdictParseError::WrongType { key: VerdictKey::Criteria })?;
	let mut seen = BTreeSet::new();
	let mut criteria = Vec::with_capacity(entries.len());
	for (index, entry) in entries.iter().enumerate() {
		criteria.push(parse_criterion(index, entry, &mut seen)?);
	}

	Ok(Verdict {
		decision,
		feedback: Str::new(feedback),
		criteria,
		confidence: score(&object, VerdictKey::Confidence)?,
		probability: score(&object, VerdictKey::Probability)?,
	})
}

/// Maps a reviewer's verdict onto the flat form (ADR 0053 D4-G3): `correct`
/// becomes `accept` and any other value `reject`, `explanation` becomes
/// `feedback`, `confidence` carries over, `criteria` is empty and
/// `probability` is absent. The values are copied as they are, not checked
/// again.
impl From<&ReviewVerdict> for Verdict {
	fn from(review: &ReviewVerdict) -> Self {
		let decision = if review.overall_correctness == OverallCorrectness::Correct {
			Decision::Accept
		} else {
			Decision::Reject
		};
		Self {
			decision,
			feedback: review.explanation.clone(),
			criteria: Vec::new(),
			confidence: Some(review.confidence),
			probability: None,
		}
	}
}

fn required<'a>(object: &Object<'a>, key: VerdictKey) -> Result<&'a Json, VerdictParseError> {
	object
		.get(<&str>::from(key))
		.copied()
		.ok_or(VerdictParseError::MissingKey { key })
}

fn score(object: &Object<'_>, key: VerdictKey) -> Result<Option<f64>, VerdictParseError> {
	match object.get(<&str>::from(key)).copied() {
		None | Some(Json::Scalar(Value::Null)) => Ok(None),
		Some(Json::Scalar(value @ Value::Number(_))) => finite_confidence(value)
			.map(Some)
			.ok_or(VerdictParseError::ScoreOutOfRange { key }),
		Some(_) => Err(VerdictParseError::WrongType { key }),
	}
}

fn parse_criterion<'a>(
	index: usize,
	entry: &'a Json,
	seen: &mut BTreeSet<&'a str>,
) -> Result<CriterionVerdict, VerdictParseError> {
	let Some(members) = entry.as_object() else {
		return Err(VerdictParseError::CriterionNotObject { index });
	};
	let object = unique(members).map_err(|name| {
		name
			.parse::<CriterionKey>()
			.map_or(VerdictParseError::CriterionDuplicateUnknownKey { index }, |key| {
				VerdictParseError::CriterionDuplicateKey { index, key }
			})
	})?;
	if object
		.keys()
		.any(|key| key.parse::<CriterionKey>().is_err())
	{
		return Err(VerdictParseError::CriterionUnknownKey { index });
	}
	let field = |key: CriterionKey| {
		object
			.get(<&str>::from(key))
			.copied()
			.ok_or(VerdictParseError::CriterionMissingKey { index, key })
	};
	let wrong_type = |key: CriterionKey| VerdictParseError::CriterionWrongType { index, key };

	let id = field(CriterionKey::Id)?
		.as_str()
		.ok_or_else(|| wrong_type(CriterionKey::Id))?;
	if id.is_empty() {
		return Err(VerdictParseError::CriterionIdEmpty { index });
	}
	if !id
		.bytes()
		.all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
	{
		return Err(VerdictParseError::CriterionIdInvalid { index });
	}
	if !seen.insert(id) {
		return Err(VerdictParseError::CriterionIdRepeated { index });
	}
	let met = field(CriterionKey::Met)?
		.as_bool()
		.ok_or_else(|| wrong_type(CriterionKey::Met))?;
	let evidence = field(CriterionKey::Evidence)?
		.as_array()
		.ok_or_else(|| wrong_type(CriterionKey::Evidence))?
		.iter()
		.map(|reference| reference.as_str().map(Str::new))
		.collect::<Option<Vec<_>>>()
		.ok_or_else(|| wrong_type(CriterionKey::Evidence))?;

	Ok(CriterionVerdict { id: Str::new(id), met, evidence })
}

/// A JSON value that keeps every member of an object, in document order.
///
/// `serde_json::Value` cannot hold two members with one key, so it cannot
/// show that a judge repeated a key.
enum Json {
	/// `null`, a boolean, a number or a string. Never an array or an object.
	Scalar(Value),
	/// An array.
	Array(Vec<Self>),
	/// An object: each member as the answer wrote it, repeated keys included.
	Object(Vec<(String, Self)>),
}

/// The members of one JSON object by key, once [`unique`] has shown that no
/// key is repeated.
type Object<'a> = BTreeMap<&'a str, &'a Json>;

/// Indexes the members of one object by key. Fails with the first key, in
/// document order, that an earlier member already has.
fn unique(members: &[(String, Json)]) -> Result<Object<'_>, &str> {
	let mut object = Object::new();
	for (name, value) in members {
		let name = name.as_str();
		if object.insert(name, value).is_some() {
			return Err(name);
		}
	}
	Ok(object)
}

impl Json {
	fn as_str(&self) -> Option<&str> {
		match self {
			Self::Scalar(value) => value.as_str(),
			_ => None,
		}
	}

	fn as_bool(&self) -> Option<bool> {
		match self {
			Self::Scalar(value) => value.as_bool(),
			_ => None,
		}
	}

	fn as_array(&self) -> Option<&[Self]> {
		match self {
			Self::Array(items) => Some(items),
			_ => None,
		}
	}

	fn as_object(&self) -> Option<&[(String, Self)]> {
		match self {
			Self::Object(members) => Some(members),
			_ => None,
		}
	}
}

impl<'de> Deserialize<'de> for Json {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		deserializer.deserialize_any(JsonVisitor)
	}
}

/// Builds a [`Json`] from a self-describing input such as JSON text.
struct JsonVisitor;

impl<'de> Visitor<'de> for JsonVisitor {
	type Value = Json;

	fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str("a JSON value")
	}

	fn visit_bool<E>(self, value: bool) -> Result<Json, E> {
		Ok(Json::Scalar(Value::Bool(value)))
	}

	fn visit_i64<E>(self, value: i64) -> Result<Json, E> {
		Ok(Json::Scalar(Value::Number(Number::from(value))))
	}

	fn visit_u64<E>(self, value: u64) -> Result<Json, E> {
		Ok(Json::Scalar(Value::Number(Number::from(value))))
	}

	/// `Number` holds finite floats only. A non-finite one fails here, so it
	/// cannot become a `null` that reads as an absent score.
	fn visit_f64<E: de::Error>(self, value: f64) -> Result<Json, E> {
		Number::from_f64(value)
			.map(|number| Json::Scalar(Value::Number(number)))
			.ok_or_else(|| E::invalid_value(Unexpected::Float(value), &self))
	}

	fn visit_str<E>(self, value: &str) -> Result<Json, E> {
		Ok(Json::Scalar(Value::String(value.to_owned())))
	}

	fn visit_string<E>(self, value: String) -> Result<Json, E> {
		Ok(Json::Scalar(Value::String(value)))
	}

	fn visit_unit<E>(self) -> Result<Json, E> {
		Ok(Json::Scalar(Value::Null))
	}

	fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
		let mut items = Vec::new();
		while let Some(item) = seq.next_element()? {
			items.push(item);
		}
		Ok(Json::Array(items))
	}

	fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
		let mut members = Vec::new();
		while let Some(member) = map.next_entry()? {
			members.push(member);
		}
		Ok(Json::Object(members))
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	/// The D4-G3 example of ADR 0053, byte for byte.
	const ADR_EXAMPLE: &str = r#"{"decision":"reject","feedback":"c2 is unmet: no test covers the error path.",
 "criteria":[{"id":"c1","met":true,"evidence":["gate:unit-tests"]},
             {"id":"c2","met":false,"evidence":[]}],
 "confidence":0.8,"probability":null}"#;

	/// Text that stands for raw judge output in the no-echo checks.
	const RAW: &str = "RAW-JUDGE-TEXT-7f3a";

	/// No diagnostic is longer than this many bytes.
	const DIAGNOSTIC_BOUND: usize = 128;

	fn base() -> Value {
		json!({
			"decision": "reject",
			"feedback": "Fix the error path.",
			"criteria": [{"id": "c1", "met": true, "evidence": ["diff"]}],
		})
	}

	fn with(key: &str, value: Value) -> Value {
		let mut verdict = base();
		verdict[key] = value;
		verdict
	}

	fn without(key: &str) -> Value {
		let mut verdict = base();
		verdict
			.as_object_mut()
			.expect("base verdict is an object")
			.remove(key);
		verdict
	}

	fn criterion_with(key: &str, value: Value) -> Value {
		let mut verdict = base();
		verdict["criteria"][0][key] = value;
		verdict
	}

	fn criterion_without(key: &str) -> Value {
		let mut verdict = base();
		verdict["criteria"][0]
			.as_object_mut()
			.expect("base criterion is an object")
			.remove(key);
		verdict
	}

	/// `object` as JSON text with one more member at its end. A `Value` cannot
	/// hold a repeated key, so these answers are built as text.
	fn appended(object: &str, key: &str, value: &Value) -> String {
		let open = object.strip_suffix('}').expect("the text is a JSON object");
		format!("{open},{}:{value}}}", json!(key))
	}

	/// A reject verdict whose `criteria` array holds `entries` as written.
	fn with_criteria_text(entries: &str) -> String {
		format!(r#"{{"decision":"reject","feedback":"Fix the error path.","criteria":[{entries}]}}"#)
	}

	fn parse(verdict: &Value) -> Result<Verdict, VerdictParseError> {
		parse_verdict(&verdict.to_string())
	}

	fn rule(verdict: &Value) -> VerdictParseError {
		parse(verdict).expect_err("the verdict must reject")
	}

	fn criterion(id: &str, met: bool, evidence: &[&str]) -> CriterionVerdict {
		CriterionVerdict {
			id: Str::new(id),
			met,
			evidence: evidence.iter().copied().map(Str::new).collect(),
		}
	}

	#[test]
	fn parses_the_adr_example_verdict() {
		assert_eq!(
			parse_verdict(ADR_EXAMPLE),
			Ok(Verdict {
				decision:    Decision::Reject,
				feedback:    Str::new("c2 is unmet: no test covers the error path."),
				criteria:    vec![
					criterion("c1", true, &["gate:unit-tests"]),
					criterion("c2", false, &[]),
				],
				confidence:  Some(0.8),
				probability: None,
			})
		);
	}

	#[test]
	fn decision_is_one_of_the_three_wire_values() {
		for (wire, decision) in [
			("accept", Decision::Accept),
			("reject", Decision::Reject),
			("needs_human", Decision::NeedsHuman),
		] {
			let parsed = parse(&with("decision", json!(wire))).expect("known decision parses");
			assert_eq!(parsed.decision, decision);
			assert_eq!(decision.to_string(), wire);
		}
		for unknown in ["ACCEPT", "Accept", "approve", "needs-human", " accept", ""] {
			assert_eq!(
				rule(&with("decision", json!(unknown))),
				VerdictParseError::UnknownDecision,
				"{unknown:?}"
			);
		}
	}

	#[test]
	fn feedback_is_required_and_empty_only_on_accept() {
		let empty_accept = json!({"decision": "accept", "feedback": "", "criteria": []});
		assert_eq!(
			parse(&empty_accept),
			Ok(Verdict {
				decision:    Decision::Accept,
				feedback:    Str::new(""),
				criteria:    Vec::new(),
				confidence:  None,
				probability: None,
			})
		);

		for decision in ["reject", "needs_human"] {
			let empty = json!({"decision": decision, "feedback": "", "criteria": []});
			assert_eq!(rule(&empty), VerdictParseError::EmptyFeedback, "{decision}");
		}
		for decision in ["accept", "reject", "needs_human"] {
			let absent = json!({"decision": decision, "criteria": []});
			assert_eq!(
				rule(&absent),
				VerdictParseError::MissingKey { key: VerdictKey::Feedback },
				"{decision}"
			);
			let null = json!({"decision": decision, "feedback": null, "criteria": []});
			assert_eq!(
				rule(&null),
				VerdictParseError::WrongType { key: VerdictKey::Feedback },
				"{decision}"
			);
		}
	}

	#[test]
	fn missing_required_fields_reject() {
		for key in [VerdictKey::Decision, VerdictKey::Feedback, VerdictKey::Criteria] {
			assert_eq!(rule(&without(key.into())), VerdictParseError::MissingKey { key });
		}
		for key in [CriterionKey::Id, CriterionKey::Met, CriterionKey::Evidence] {
			assert_eq!(rule(&criterion_without(key.into())), VerdictParseError::CriterionMissingKey {
				index: 0,
				key
			});
		}
		assert_eq!(rule(&json!({})), VerdictParseError::MissingKey { key: VerdictKey::Decision });
	}

	#[test]
	fn wrongly_typed_fields_reject() {
		for (key, value) in [
			(VerdictKey::Decision, json!(true)),
			(VerdictKey::Decision, json!(null)),
			(VerdictKey::Feedback, json!(["Fix it."])),
			(VerdictKey::Criteria, json!({"c1": true})),
			(VerdictKey::Criteria, json!(null)),
			(VerdictKey::Confidence, json!("0.8")),
			(VerdictKey::Probability, json!(true)),
		] {
			assert_eq!(
				rule(&with(key.into(), value.clone())),
				VerdictParseError::WrongType { key },
				"{key} = {value}"
			);
		}
		for (key, value) in [
			(CriterionKey::Id, json!(1)),
			(CriterionKey::Met, json!("true")),
			(CriterionKey::Met, json!(null)),
			(CriterionKey::Evidence, json!("diff")),
			(CriterionKey::Evidence, json!(["diff", 1])),
		] {
			assert_eq!(
				rule(&criterion_with(key.into(), value.clone())),
				VerdictParseError::CriterionWrongType { index: 0, key },
				"{key} = {value}"
			);
		}
		assert_eq!(
			rule(&with("criteria", json!([{"id": "c1", "met": true, "evidence": []}, "c2"]))),
			VerdictParseError::CriterionNotObject { index: 1 }
		);
	}

	#[test]
	fn malformed_and_multiple_json_objects_reject() {
		let object = base().to_string();
		assert!(parse_verdict(&format!(" \n{object}\n\t")).is_ok());

		for answer in [
			String::new(),
			"ACCEPT".to_owned(),
			format!("ACCEPT\n{object}"),
			format!("{object}\nThat is my verdict."),
			format!("```json\n{object}\n```"),
			format!("{object}{object}"),
			format!("{object}\n{object}"),
			format!("[{object}]"),
			"\"accept\"".to_owned(),
			"null".to_owned(),
			object[..object.len() - 1].to_owned(),
			"{decision: accept}".to_owned(),
		] {
			assert_eq!(parse_verdict(&answer), Err(VerdictParseError::NotOneJsonObject), "{answer:?}");
		}
	}

	#[test]
	fn criterion_ids_reject_empty_invalid_and_duplicate_values() {
		for id in ["c1", "0", "error-path", "a-b-9", "-"] {
			let parsed = parse(&criterion_with("id", json!(id))).expect("valid id parses");
			assert_eq!(parsed.criteria[0].id.as_str(), id);
		}

		assert_eq!(rule(&criterion_with("id", json!(""))), VerdictParseError::CriterionIdEmpty {
			index: 0,
		});
		for id in ["C1", "c 1", "c_1", "c.1", " c1", "c1\n", "cé"] {
			assert_eq!(
				rule(&criterion_with("id", json!(id))),
				VerdictParseError::CriterionIdInvalid { index: 0 },
				"{id:?}"
			);
		}

		let repeated = with(
			"criteria",
			json!([
				{"id": "c1", "met": true, "evidence": ["diff"]},
				{"id": "c2", "met": true, "evidence": ["diff"]},
				{"id": "c1", "met": false, "evidence": []},
			]),
		);
		assert_eq!(rule(&repeated), VerdictParseError::CriterionIdRepeated { index: 2 });
	}

	#[test]
	fn scores_are_optional_finite_and_within_zero_to_one() {
		for key in [VerdictKey::Confidence, VerdictKey::Probability] {
			let read = |verdict: &Verdict| match key {
				VerdictKey::Confidence => verdict.confidence,
				_ => verdict.probability,
			};
			assert_eq!(read(&parse(&base()).expect("absent score parses")), None);
			assert_eq!(read(&parse(&with(key.into(), json!(null))).expect("null score parses")), None);
			for (value, expected) in [(json!(0), 0.0), (json!(0.25), 0.25), (json!(1), 1.0)] {
				let parsed = parse(&with(key.into(), value)).expect("score in range parses");
				assert_eq!(read(&parsed), Some(expected));
			}
			for value in [json!(-0.01), json!(1.01), json!(2), json!(-1), json!(1e300)] {
				assert_eq!(
					rule(&with(key.into(), value.clone())),
					VerdictParseError::ScoreOutOfRange { key },
					"{key} = {value}"
				);
			}
			// JSON has no spelling for a non-finite number, and `serde_json` refuses a
			// number that `f64` cannot hold, so these fail before the score rule runs.
			for non_finite in ["1e999", "-1e999", "NaN", "Infinity"] {
				let answer = format!(
					r#"{{"decision":"accept","feedback":"","criteria":[],"{key}":{non_finite}}}"#
				);
				assert_eq!(
					parse_verdict(&answer),
					Err(VerdictParseError::NotOneJsonObject),
					"{key} = {non_finite}"
				);
			}
		}
	}

	#[test]
	fn unknown_verdict_fields_reject_without_raw_echo() {
		let unknown_key = with(RAW, json!(RAW));
		assert_eq!(rule(&unknown_key), VerdictParseError::UnknownKey);
		let unknown_criterion_key = criterion_with(RAW, json!(RAW));
		assert_eq!(rule(&unknown_criterion_key), VerdictParseError::CriterionUnknownKey { index: 0 });
		// A key the reviewer contract uses is still unknown here.
		assert_eq!(rule(&with("explanation", json!("Fine."))), VerdictParseError::UnknownKey);
		assert_eq!(
			rule(&criterion_with("note", json!(null))),
			VerdictParseError::CriterionUnknownKey { index: 0 }
		);

		let huge_key = "k".repeat(1 << 20);
		for answer in [
			unknown_key.to_string(),
			unknown_criterion_key.to_string(),
			with(&huge_key, json!(RAW)).to_string(),
			with("decision", json!(RAW)).to_string(),
			with("feedback", json!([RAW])).to_string(),
			with("confidence", json!(RAW)).to_string(),
			criterion_with("id", json!(RAW)).to_string(),
			criterion_with("evidence", json!(RAW)).to_string(),
			format!("{RAW} {}", base()),
			RAW.to_owned(),
		] {
			let error = parse_verdict(&answer).expect_err("the answer must reject");
			for rendered in [error.to_string(), format!("{error:?}")] {
				assert!(!rendered.contains(RAW), "{rendered}");
				assert!(!rendered.contains("kkkk"), "{rendered}");
				assert!(rendered.len() <= DIAGNOSTIC_BOUND, "{rendered}");
			}
		}
	}

	#[test]
	fn duplicate_top_level_key_rejects_even_when_last_value_accepts() {
		let duplicate_decision = VerdictParseError::DuplicateKey { key: VerdictKey::Decision };
		// The last value wins in a `Value`, which would turn these two into accepts.
		for answer in [
			r#"{"decision":"reject","feedback":"Fix the error path.","criteria":[],"decision":"accept"}"#,
			r#"{"decision":"reject","feedback":"Fix the error path.","criteria":[],"decisio\u006e":"accept"}"#,
			r#"{"decision":"accept","decision":"reject","feedback":"Fix the error path.","criteria":[]}"#,
			r#"{"decision":"accept","decision":"accept","feedback":"","criteria":[]}"#,
		] {
			assert_eq!(parse_verdict(answer), Err(duplicate_decision), "{answer}");
		}

		for (key, value) in [
			(VerdictKey::Decision, json!("accept")),
			(VerdictKey::Feedback, json!("Fix the other path.")),
			(VerdictKey::Criteria, json!([])),
			(VerdictKey::Confidence, json!(0.5)),
			(VerdictKey::Probability, json!(null)),
		] {
			let once = with(key.into(), value.clone()).to_string();
			assert!(parse_verdict(&once).is_ok(), "{key}");
			assert_eq!(
				parse_verdict(&appended(&once, key.into(), &value)),
				Err(VerdictParseError::DuplicateKey { key }),
				"{key}"
			);
		}

		let object = base().to_string();
		let unknown_once = appended(&object, "note", &json!(1));
		assert_eq!(parse_verdict(&unknown_once), Err(VerdictParseError::UnknownKey));
		assert_eq!(
			parse_verdict(&appended(&unknown_once, "note", &json!(2))),
			Err(VerdictParseError::DuplicateUnknownKey)
		);
		// A repeated key is reported before a key that is not allowed.
		assert_eq!(
			parse_verdict(&appended(&unknown_once, "decision", &json!("accept"))),
			Err(duplicate_decision)
		);
		// An object in any other place breaks the type rule of its key first.
		assert_eq!(
			parse_verdict(r#"{"decision":"accept","feedback":{"a":1,"a":2},"criteria":[]}"#),
			Err(VerdictParseError::WrongType { key: VerdictKey::Feedback })
		);
	}

	#[test]
	fn duplicate_criterion_key_rejects() {
		let first = r#"{"id":"c0","met":true,"evidence":[]}"#;
		let second = r#"{"id":"c1","met":false,"evidence":[]}"#;
		let verdict = |entry: &str| with_criteria_text(&format!("{first},{entry}"));
		let parsed = parse_verdict(&verdict(second)).expect("unique keys parse");
		assert_eq!(parsed.criteria, [criterion("c0", true, &[]), criterion("c1", false, &[])]);

		// The last value wins in a `Value`: `c1` would read as met, with evidence.
		for (key, value) in [
			(CriterionKey::Id, json!("c2")),
			(CriterionKey::Met, json!(true)),
			(CriterionKey::Evidence, json!(["diff"])),
		] {
			assert_eq!(
				parse_verdict(&verdict(&appended(second, key.into(), &value))),
				Err(VerdictParseError::CriterionDuplicateKey { index: 1, key }),
				"{key}"
			);
		}
		assert_eq!(
			parse_verdict(&verdict(r#"{"id":"c1","met":false,"evidence":[],"me\u0074":true}"#)),
			Err(VerdictParseError::CriterionDuplicateKey { index: 1, key: CriterionKey::Met })
		);

		let unknown_once = appended(second, "note", &json!(1));
		assert_eq!(
			parse_verdict(&verdict(&unknown_once)),
			Err(VerdictParseError::CriterionUnknownKey { index: 1 })
		);
		assert_eq!(
			parse_verdict(&verdict(&appended(&unknown_once, "note", &json!(2)))),
			Err(VerdictParseError::CriterionDuplicateUnknownKey { index: 1 })
		);
	}

	#[test]
	fn duplicate_key_diagnostics_hold_no_judge_text() {
		let object = with("feedback", json!(RAW)).to_string();
		let entry = json!({"id": "c1", "met": true, "evidence": [RAW]}).to_string();
		let huge_key = "k".repeat(1 << 20);
		let twice =
			|object: &str, key: &str| appended(&appended(object, key, &json!(RAW)), key, &json!(RAW));

		for (answer, expected) in [
			(twice(&object, RAW), VerdictParseError::DuplicateUnknownKey),
			(twice(&object, &huge_key), VerdictParseError::DuplicateUnknownKey),
			(appended(&object, "feedback", &json!(RAW)), VerdictParseError::DuplicateKey {
				key: VerdictKey::Feedback,
			}),
			(
				with_criteria_text(&twice(&entry, RAW)),
				VerdictParseError::CriterionDuplicateUnknownKey { index: 0 },
			),
			(
				with_criteria_text(&twice(&entry, &huge_key)),
				VerdictParseError::CriterionDuplicateUnknownKey { index: 0 },
			),
			(
				with_criteria_text(&appended(&entry, "id", &json!(RAW))),
				VerdictParseError::CriterionDuplicateKey { index: 0, key: CriterionKey::Id },
			),
		] {
			let error = parse_verdict(&answer).expect_err("a repeated key must reject");
			assert_eq!(error, expected);
			for rendered in [error.to_string(), format!("{error:?}")] {
				assert!(!rendered.contains(RAW), "{rendered}");
				assert!(!rendered.contains("kkkk"), "{rendered}");
				assert!(rendered.len() <= DIAGNOSTIC_BOUND, "{rendered}");
			}
		}

		// The one name a message may hold is a key the host knows.
		assert_eq!(
			VerdictParseError::DuplicateKey { key: VerdictKey::Decision }.to_string(),
			"the key `decision` is repeated in the verdict"
		);
		assert_eq!(
			VerdictParseError::DuplicateUnknownKey.to_string(),
			"a key is repeated in the verdict"
		);
		assert_eq!(
			VerdictParseError::CriterionDuplicateKey { index: 3, key: CriterionKey::Met }.to_string(),
			"the key `met` is repeated in criteria[3]"
		);
		assert_eq!(
			VerdictParseError::CriterionDuplicateUnknownKey { index: 3 }.to_string(),
			"a key is repeated in criteria[3]"
		);
	}

	/// ADR 0053 RF-5a.
	#[test]
	fn every_variant_maps_to_one_of_the_eleven_rule_names() {
		let index = 0;
		let key = VerdictKey::Feedback;
		let criterion_key = CriterionKey::Met;
		let cases = [
			(VerdictParseError::NotOneJsonObject, "not-one-object"),
			(VerdictParseError::UnknownKey, "unknown-key"),
			(VerdictParseError::CriterionUnknownKey { index }, "unknown-key"),
			(VerdictParseError::DuplicateKey { key }, "duplicate-key"),
			(VerdictParseError::DuplicateUnknownKey, "duplicate-key"),
			(VerdictParseError::CriterionDuplicateKey { index, key: criterion_key }, "duplicate-key"),
			(VerdictParseError::CriterionDuplicateUnknownKey { index }, "duplicate-key"),
			(VerdictParseError::MissingKey { key }, "missing-field"),
			(VerdictParseError::CriterionMissingKey { index, key: criterion_key }, "missing-field"),
			(VerdictParseError::WrongType { key }, "wrong-type"),
			(VerdictParseError::CriterionWrongType { index, key: criterion_key }, "wrong-type"),
			(VerdictParseError::CriterionNotObject { index }, "wrong-type"),
			(VerdictParseError::UnknownDecision, "unknown-decision"),
			(VerdictParseError::EmptyFeedback, "empty-feedback"),
			(VerdictParseError::ScoreOutOfRange { key: VerdictKey::Confidence }, "score-out-of-range"),
			(VerdictParseError::CriterionIdEmpty { index }, "empty-criterion-id"),
			(VerdictParseError::CriterionIdInvalid { index }, "invalid-criterion-id"),
			(VerdictParseError::CriterionIdRepeated { index }, "duplicate-criterion-id"),
		];
		assert_eq!(cases.len(), 18, "one case for each variant");
		let mut names = BTreeSet::new();
		for (error, name) in cases {
			let rule: &'static str = error.rule().into();
			assert_eq!(rule, name, "{error:?}");
			names.insert(name);
		}
		assert_eq!(names.len(), 11);
	}

	#[test]
	fn every_diagnostic_is_bounded_at_the_largest_index() {
		let index = usize::MAX;
		let mut errors = vec![
			VerdictParseError::NotOneJsonObject,
			VerdictParseError::UnknownKey,
			VerdictParseError::DuplicateUnknownKey,
			VerdictParseError::UnknownDecision,
			VerdictParseError::EmptyFeedback,
			VerdictParseError::CriterionNotObject { index },
			VerdictParseError::CriterionUnknownKey { index },
			VerdictParseError::CriterionDuplicateUnknownKey { index },
			VerdictParseError::CriterionIdEmpty { index },
			VerdictParseError::CriterionIdInvalid { index },
			VerdictParseError::CriterionIdRepeated { index },
		];
		for key in [
			VerdictKey::Decision,
			VerdictKey::Feedback,
			VerdictKey::Criteria,
			VerdictKey::Confidence,
			VerdictKey::Probability,
		] {
			errors.push(VerdictParseError::MissingKey { key });
			errors.push(VerdictParseError::WrongType { key });
			errors.push(VerdictParseError::ScoreOutOfRange { key });
			errors.push(VerdictParseError::DuplicateKey { key });
		}
		for key in [CriterionKey::Id, CriterionKey::Met, CriterionKey::Evidence] {
			errors.push(VerdictParseError::CriterionDuplicateKey { index, key });
			errors.push(VerdictParseError::CriterionMissingKey { index, key });
			errors.push(VerdictParseError::CriterionWrongType { index, key });
		}
		for error in errors {
			let rendered = error.to_string();
			assert!(rendered.len() <= DIAGNOSTIC_BOUND, "{rendered}");
		}
	}

	#[test]
	fn review_verdict_converts_to_a_flat_verdict() {
		let correct = ReviewVerdict {
			overall_correctness: OverallCorrectness::Correct,
			explanation:         Str::new("No blocking finding."),
			confidence:          0.75,
		};
		assert_eq!(Verdict::from(&correct), Verdict {
			decision:    Decision::Accept,
			feedback:    Str::new("No blocking finding."),
			criteria:    Vec::new(),
			confidence:  Some(0.75),
			probability: None,
		});

		let incorrect = ReviewVerdict {
			overall_correctness: OverallCorrectness::Incorrect,
			explanation:         Str::new("Blocks release."),
			confidence:          0.9,
		};
		assert_eq!(Verdict::from(&incorrect), Verdict {
			decision:    Decision::Reject,
			feedback:    Str::new("Blocks release."),
			criteria:    Vec::new(),
			confidence:  Some(0.9),
			probability: None,
		});
	}
}
