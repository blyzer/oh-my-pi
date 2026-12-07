//! Bounded auxiliary-lane extraction and immutable fact persistence.

use omp_core::{Hash32, Str};

use crate::{
	Error, Result,
	store::{BankStore, NewFact},
};

/// Maximum transcript bytes sent to auxiliary inference.
pub const MAX_EXTRACTION_INPUT_BYTES: usize = 256 * 1024;
/// Maximum completion bytes parsed from auxiliary inference.
pub const MAX_EXTRACTION_OUTPUT_BYTES: usize = 256 * 1024;
/// Maximum jobs returned by one durable-queue read.
pub const MAX_EXTRACTION_BATCH_JOBS: usize = 16;
/// Maximum aggregate input bytes returned by one durable-queue read.
pub const MAX_EXTRACTION_BATCH_BYTES: usize = 1024 * 1024;

/// One memory-extraction completion request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtractionRequest {
	/// User-authored framed transcript only.
	pub input:      Str,
	/// Authoring session.
	pub session_id: Str,
	/// Durable source memory id.
	pub source_id:  Str,
}

/// App-owned auxiliary completion boundary.
pub trait ExtractionLane: Send + Sync {
	/// Completes one bounded extraction job. The lane resolves
	/// none/smol/remote/local-memory-model.
	fn complete(&self, request: &ExtractionRequest) -> impl Future<Output = Result<Str>> + Send;
}

/// Extracted immutable fact.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtractedFact {
	/// Stable content-derived id.
	pub id:          Str,
	/// Subject.
	pub subject:     Str,
	/// Predicate.
	pub predicate:   Str,
	/// Object.
	pub object:      Str,
	/// Confidence in `[0, 1]`.
	pub confidence:  f64,
	/// Exclusive end of validity in UTC epoch milliseconds; `None` never
	/// expires.
	pub valid_until: Option<i64>,
}

/// Extraction persistence receipt.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ExtractionReport {
	/// Valid lines parsed.
	pub parsed:   usize,
	/// New immutable facts inserted.
	pub inserted: usize,
	/// Malformed or unsafe lines ignored.
	pub rejected: usize,
}

/// Runs one bounded completion, parses the line protocol, and persists
/// immutable facts.
pub async fn extract_and_store<L: ExtractionLane>(
	lane: &L,
	store: &BankStore,
	request: ExtractionRequest,
) -> Result<ExtractionReport> {
	if request.input.is_empty() || request.input.len() > MAX_EXTRACTION_INPUT_BYTES {
		return Err(Error::InputTooLarge);
	}
	let completion = lane.complete(&request).await?;
	if completion.len() > MAX_EXTRACTION_OUTPUT_BYTES {
		return Err(Error::InputTooLarge);
	}
	let (facts, rejected) = parse_facts(completion.as_str(), request.source_id.as_str());
	let borrowed = facts
		.iter()
		.map(|fact| NewFact {
			fact_id:          fact.id.as_str(),
			session_id:       request.session_id.as_str(),
			subject:          fact.subject.as_str(),
			predicate:        fact.predicate.as_str(),
			object:           fact.object.as_str(),
			timestamp:        None,
			source_memory_id: request.source_id.as_str(),
			confidence:       fact.confidence,
			valid_until:      fact.valid_until,
		})
		.collect::<Vec<_>>();
	let inserted = store.complete_extraction(request.source_id.as_str(), &borrowed)?;
	Ok(ExtractionReport { parsed: facts.len(), inserted, rejected })
}

/// Parses the compact extraction line format:
/// `FACT<TAB>subject<TAB>predicate<TAB>object<TAB>confidence[<TAB>valid_until]`.
///
/// The sixth field is optional, so five-field lines stay valid. `valid_until`
/// is an RFC 3339 timestamp, or a `YYYY-MM-DD` date in UTC that keeps the fact
/// valid through the end of that day. From that instant on recall stops
/// returning the fact; reading it by id still works. `-`, `none`, `null`,
/// `never` and `n/a` mean no expiry. Any other value rejects the line, exactly
/// as a malformed confidence does.
pub fn parse_facts(output: &str, source_id: &str) -> (Vec<ExtractedFact>, usize) {
	let mut facts = Vec::new();
	let mut rejected = 0usize;
	for (line_number, line) in output.lines().enumerate() {
		let line = line.trim();
		if line.is_empty() || line.starts_with('#') {
			continue;
		}
		let fields = line.split('\t').collect::<Vec<_>>();
		if !matches!(fields.len(), 5 | 6) || fields[0] != "FACT" {
			rejected += 1;
			continue;
		}
		let subject = fields[1].trim();
		let predicate = fields[2].trim();
		let object = fields[3].trim();
		let confidence = fields[4].parse::<f64>().ok();
		let valid_until = fields
			.get(5)
			.map_or(ValidUntil::Never, |raw| parse_valid_until(raw));
		if subject.is_empty()
			|| predicate.is_empty()
			|| object.is_empty()
			|| subject.len() > 512
			|| predicate.len() > 256
			|| object.len() > 4096
			|| confidence.is_none_or(|value| !value.is_finite())
			|| valid_until == ValidUntil::Invalid
		{
			rejected += 1;
			continue;
		}
		let material = format!("{source_id}\0{line_number}\0{subject}\0{predicate}\0{object}");
		let digest = Hash32::sum(material.as_bytes());
		facts.push(ExtractedFact {
			id:          Str::new(format!("fact_{}", &digest.to_hex().as_str()[..24])),
			subject:     Str::new(subject),
			predicate:   Str::new(predicate),
			object:      Str::new(object),
			confidence:  confidence.unwrap_or(0.0).clamp(0.0, 1.0),
			valid_until: valid_until.instant(),
		});
	}
	(facts, rejected)
}

/// Parsed sixth `FACT` field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ValidUntil {
	/// Absent, empty, or an explicit no-expiry spelling.
	Never,
	/// Exclusive end of validity in UTC epoch milliseconds.
	At(i64),
	/// Neither a date, a timestamp, nor a no-expiry spelling.
	Invalid,
}

impl ValidUntil {
	const fn instant(self) -> Option<i64> {
		match self {
			Self::At(millis) => Some(millis),
			Self::Never | Self::Invalid => None,
		}
	}
}

fn parse_valid_until(raw: &str) -> ValidUntil {
	let raw = raw.trim();
	if raw.is_empty()
		|| ["-", "none", "null", "never", "n/a"]
			.iter()
			.any(|spelling| raw.eq_ignore_ascii_case(spelling))
	{
		return ValidUntil::Never;
	}
	if raw.contains(['T', 't']) {
		return raw
			.parse::<jiff::Timestamp>()
			.map_or(ValidUntil::Invalid, |instant| ValidUntil::At(instant.as_millisecond()));
	}
	let Ok(date) = raw.parse::<jiff::civil::Date>() else {
		return ValidUntil::Invalid;
	};
	// The fact stays valid through the whole of `date`, so the exclusive end is
	// the start of the next UTC day. The last representable day never expires.
	date
		.tomorrow()
		.and_then(|next| next.to_zoned(jiff::tz::TimeZone::UTC))
		.map_or(ValidUntil::Never, |start| ValidUntil::At(start.timestamp().as_millisecond()))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::bank::BankId;

	fn parse(output: &str) -> (Vec<ExtractedFact>, usize) {
		parse_facts(output, "memory-1")
	}

	fn only_fact(output: &str) -> ExtractedFact {
		let (mut facts, rejected) = parse(output);
		assert_eq!(rejected, 0, "{output:?} must parse cleanly");
		assert_eq!(facts.len(), 1, "{output:?} must yield one fact");
		facts.remove(0)
	}

	#[test]
	fn five_field_lines_keep_their_ids_and_never_expire() {
		let fact = only_fact("FACT\tuser\tprefers\tRust\t0.9");
		let digest = Hash32::sum(b"memory-1\x000\x00user\x00prefers\x00Rust");
		assert_eq!(fact.id, format!("fact_{}", &digest.to_hex().as_str()[..24]));
		assert_eq!(fact.valid_until, None);
	}

	#[test]
	fn a_date_expires_at_the_start_of_the_next_utc_day() {
		let fact = only_fact("FACT\tproject\tfreezes\tcode\t0.8\t2027-03-15");
		assert_eq!(fact.valid_until, Some(1_805_155_200_000));
	}

	#[test]
	fn date_boundaries_are_calendar_correct_in_utc() {
		for (date, expected) in [
			("2024-02-29", 1_709_251_200_000), // the leap day ends at 2024-03-01T00:00Z
			("2028-12-31", 1_861_920_000_000), // year rollover
			("1970-01-01", 86_400_000),        // the epoch day itself
		] {
			let fact = only_fact(&format!("FACT\ts\tp\to\t1\t{date}"));
			assert_eq!(fact.valid_until, Some(expected), "{date}");
		}
	}

	#[test]
	fn timestamps_keep_their_instant_and_honour_offsets() {
		let utc = only_fact("FACT\ts\tp\to\t1\t2027-03-15T10:30:00Z");
		let offset = only_fact("FACT\ts\tp\to\t1\t2027-03-15T10:30:00+02:00");
		assert_eq!(utc.valid_until, Some(1_805_106_600_000));
		assert_eq!(offset.valid_until, Some(1_805_099_400_000));
	}

	#[test]
	fn no_expiry_spellings_and_an_empty_sixth_field_never_expire() {
		for tail in ["", "-", "none", "NULL", "Never", "n/a"] {
			let fact = only_fact(&format!("FACT\ts\tp\to\t1\t{tail}"));
			assert_eq!(fact.valid_until, None, "{tail:?}");
		}
	}

	#[test]
	fn the_last_representable_day_never_expires_instead_of_overflowing() {
		assert_eq!(only_fact("FACT\ts\tp\to\t1\t9999-12-31").valid_until, None);
	}

	#[test]
	fn malformed_validity_rejects_the_line_like_a_malformed_confidence() {
		for tail in
			["soon", "2027-02-30", "2027-13-01", "15/03/2027", "2027-03-15T10:30:00", "1805155200000"]
		{
			let (facts, rejected) = parse(&format!("FACT\ts\tp\to\t1\t{tail}"));
			assert!(facts.is_empty(), "{tail}");
			assert_eq!(rejected, 1, "{tail}");
		}
	}

	#[test]
	fn seven_fields_and_other_prefixes_are_still_rejected() {
		let (facts, rejected) =
			parse("FACT\ts\tp\to\t1\t2027-03-15\textra\nNOTE\ts\tp\to\t1\n# comment\n\n");
		assert!(facts.is_empty());
		assert_eq!(rejected, 2);
	}

	#[test]
	fn crlf_output_is_accepted() {
		let (facts, rejected) = parse("FACT\ts\tp\to\t1\t2027-03-15\r\nFACT\ts\tp\to2\t1\r\n");
		assert_eq!((facts.len(), rejected), (2, 0));
		assert_eq!(facts[0].valid_until, Some(1_805_155_200_000));
		assert_eq!(facts[1].valid_until, None);
	}

	struct FixedLane(&'static str);

	impl ExtractionLane for FixedLane {
		fn complete(&self, _request: &ExtractionRequest) -> impl Future<Output = Result<Str>> + Send {
			std::future::ready(Ok(Str::new(self.0)))
		}
	}

	#[tokio::test]
	async fn a_six_field_model_line_leaves_recall_at_its_expiry_but_stays_readable() {
		let root = std::env::temp_dir().join(format!("omp-memory-{}", omp_core::Ulid::generate()));
		let store = BankStore::open(
			root.join("memory.sqlite3"),
			BankId::configured("test").expect("bank"),
			root.clone(),
		)
		.expect("store");
		let lane = FixedLane(
			"FACT\tproject\tfreezes\tcode on friday\t0.9\t2027-03-15\nFACT\tproject\tuses\tRust\t0.9",
		);
		let request = ExtractionRequest {
			input:      Str::new("anything"),
			session_id: Str::new("session"),
			source_id:  Str::new("memory-1"),
		};

		let report = extract_and_store(&lane, &store, request)
			.await
			.expect("extraction");
		assert_eq!((report.parsed, report.inserted, report.rejected), (2, 2, 0));

		let before = store
			.search_facts_at("friday", 10, 1_805_155_199_999)
			.expect("recall");
		assert_eq!(before.len(), 1);
		let at_expiry = store
			.search_facts_at("friday", 10, 1_805_155_200_000)
			.expect("recall");
		assert!(at_expiry.is_empty());
		let id = before[0].record.id.clone();
		assert!(store.get(id.as_str()).expect("lookup").is_some());
		assert_eq!(
			store
				.search_facts_at("rust", 10, i64::MAX)
				.expect("recall")
				.len(),
			1
		);
	}
}
