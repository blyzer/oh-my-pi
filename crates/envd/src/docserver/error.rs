use std::{
	fmt::{self, Display},
	io,
	path::PathBuf,
	result,
	str::Utf8Error,
};

use omp_core::Str;
use omp_edit::modes::hashline::patcher::no_change_loop_diagnostic;
use tokio::task::JoinError;

use crate::docserver::{
	DocumentId, LeaseId, Revision, TransactionId, lsp_registry::LspRegistryError,
};

/// The range coordinate system associated with an invalid range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RangeKind {
	/// A range measured in bytes.
	Byte,
	/// A range measured in zero-based lines.
	Line,
}

impl Display for RangeKind {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str(match self {
			Self::Byte => "byte",
			Self::Line => "line",
		})
	}
}

/// A failure produced while resolving or operating on documents.
#[derive(Debug, thiserror::Error)]
pub enum Error {
	/// A path, URI, identifier, or other operation target is not valid.
	#[error("invalid target {target}: {reason}")]
	InvalidTarget {
		/// The rejected target.
		target: Str,
		/// Why the target was rejected.
		reason: Str,
	},

	/// A resource exists but its active ownership or state forbids the
	/// operation.
	#[error("precondition failed for {target}: {reason}")]
	PreconditionFailed {
		/// The resource whose state rejected the operation.
		target: Str,
		/// The failed ownership or state requirement.
		reason: Str,
	},

	/// A half-open range is reversed or extends past the available content.
	#[error("invalid {kind} range {start}..{end} for upper bound {upper_bound:?}")]
	InvalidRange {
		/// The range coordinate system.
		kind:        RangeKind,
		/// The inclusive start coordinate.
		start:       u64,
		/// The exclusive end coordinate.
		end:         u64,
		/// The known exclusive upper bound, if validation had one.
		upper_bound: Option<u64>,
	},

	/// Supplied document bytes violate the declared document state.
	#[error("invalid content: {reason}")]
	InvalidContent {
		/// Why the content was rejected.
		reason: InvalidContentReason,
	},

	/// The requested document is not known to the Environment.
	#[error("document {document_id} was not found")]
	DocumentNotFound {
		/// The unresolved document identifier.
		document_id: DocumentId,
	},

	/// A requested revision was never committed for the document.
	#[error("revision {revision} is not present for document {document_id}")]
	RevisionMissing {
		/// The document whose history was queried.
		document_id: DocumentId,
		/// The requested revision.
		revision:    Revision,
	},

	/// A formerly committed revision has fallen out of the retained cache.
	#[error("revision {revision} has expired for document {document_id}")]
	RevisionExpired {
		/// The document whose history was queried.
		document_id: DocumentId,
		/// The requested revision.
		revision:    Revision,
	},

	/// The lease no longer keeps an active document alive.
	#[error("document lease {lease_id} is missing or expired")]
	LeaseExpired {
		/// The expired or unknown lease.
		lease_id: LeaseId,
	},

	/// A current-revision precondition no longer matches the document head.
	#[error("document content changed: expected {expected}, current {current}")]
	ContentModified {
		/// Revision supplied by the caller.
		expected: Revision,
		/// Current committed revision.
		current:  Revision,
	},

	/// A transaction was based on a revision other than the current head.
	#[error("transaction {transaction_id} is stale: expected {expected}, current {current}")]
	StaleTransaction {
		/// The rejected transaction.
		transaction_id: TransactionId,
		/// The transaction's base revision.
		expected:       Revision,
		/// The current committed revision.
		current:        Revision,
	},

	/// A transaction overlaps another change and cannot be safely rebased.
	#[error("transaction {transaction_id} conflicts on document {document_id}")]
	ConflictingTransaction {
		/// The rejected transaction.
		transaction_id: TransactionId,
		/// The document containing the conflict.
		document_id:    DocumentId,
	},

	/// External filesystem activity invalidated provisional document state.
	#[error("external filesystem change invalidated {path:?}")]
	ExternalInvalidation {
		/// The canonical path whose disk state changed.
		path: PathBuf,
	},

	/// The persisted entry no longer matches the state required for an atomic
	/// replacement.
	#[error("persisted state changed before replacement of {path:?}")]
	StaleDiskState {
		/// The destination whose immediately observed state did not match.
		path: PathBuf,
	},

	/// Installing or receiving a native filesystem watch failed.
	#[error("watch failed for {path:?}: {source}")]
	Watch {
		/// The canonical watched path.
		path:   PathBuf,
		/// The watcher failure.
		#[source]
		source: notify::Error,
	},

	/// Preparing or atomically committing persisted content failed.
	#[error("persistence failed for {path:?}: {source}")]
	Persistence {
		/// The canonical destination path.
		path:   PathBuf,
		/// The underlying filesystem failure.
		#[source]
		source: io::Error,
	},

	/// A protocol message or protocol state transition was invalid.
	#[error("protocol failure: {reason}")]
	Protocol {
		/// The protocol violation.
		reason: ProtocolViolation,
	},

	/// A document worker task failed.
	#[error("document worker failed")]
	Worker {
		/// The worker task failure.
		#[source]
		source: JoinError,
	},

	/// Retaining a hashline read snapshot failed.
	#[error("could not retain hashline read snapshot")]
	HashlineSnapshot,

	/// A hashline edit payload was not UTF-8.
	#[error("omp.hashline payload is not UTF-8")]
	HashlinePayloadUtf8 {
		/// The UTF-8 decoding failure.
		#[source]
		source: Utf8Error,
	},

	/// An `omp.replace` payload was malformed JSON.
	#[error("malformed omp.replace payload JSON")]
	ReplacePayloadJson {
		/// The JSON decoding failure.
		#[source]
		source: serde_json::Error,
	},

	/// `omp.replace` options were malformed JSON.
	#[error("malformed omp.replace options JSON")]
	ReplaceOptionsJson {
		/// The JSON decoding failure.
		#[source]
		source: serde_json::Error,
	},

	/// Hashline adapter options were malformed JSON.
	#[error("malformed omp.hashline options JSON")]
	HashlineOptionsJson {
		/// The JSON decoding failure.
		#[source]
		source: serde_json::Error,
	},

	/// Applying an `omp.replace` edit failed.
	#[error("omp.replace could not be applied")]
	Replace {
		/// The replacement failure.
		#[source]
		source: omp_edit::EditError,
	},

	/// Parsing an `omp.hashline` edit failed.
	#[error("omp.hashline could not be applied")]
	HashlineParse {
		/// The hashline syntax failure.
		#[source]
		source: omp_edit::EditError,
	},

	/// No retained hashline snapshot matches the supplied path and tag.
	#[error("no retained hashline snapshot matches {path}#{tag}")]
	HashlineLookup {
		/// The target path.
		path: Str,
		/// The requested snapshot tag.
		tag:  Str,
	},

	/// Applying an `omp.hashline` patch failed.
	#[error("omp.hashline could not be applied")]
	HashlineApply {
		/// The patch application failure.
		#[source]
		source: omp_edit::EditError,
	},

	/// Recovering an `omp.hashline` edit failed.
	#[error("omp.hashline could not be applied")]
	HashlineRecovery {
		/// The edit recovery failure.
		#[source]
		source: omp_edit::EditError,
	},

	/// A local filesystem operation failed.
	#[error("I/O operation {operation} failed for {path:?}: {source}")]
	Io {
		/// The operation being attempted.
		operation: Str,
		/// The canonical path, or best available unresolved path on resolution
		/// failure.
		path:      PathBuf,
		/// The underlying I/O failure.
		#[source]
		source:    io::Error,
	},
}

/// Why supplied document content was rejected. Each message is fixed text, so
/// the reason is a variant rather than a rendered string.
#[derive(Debug, thiserror::Error)]
pub enum InvalidContentReason {
	/// A language identifier was empty.
	#[error("language id must not be empty")]
	EmptyLanguageId,
	/// A document reported as missing still carried content.
	#[error("a missing document cannot have content")]
	MissingDocumentWithContent,
	/// Snapshot length disagrees with the head it claims.
	#[error("snapshot byte length does not match its head")]
	SnapshotLengthMismatch,
	/// Snapshot bytes do not hash to the revision they claim.
	#[error("snapshot bytes do not match their revision")]
	SnapshotRevisionMismatch,
	/// Text document content is not UTF-8.
	#[error("text document content is not valid UTF-8")]
	TextDocumentNotUtf8,
	/// Text content supplied to a write is not UTF-8.
	#[error("text content is not valid UTF-8")]
	TextContentNotUtf8,
	/// The base snapshot is too large to address with byte coordinates.
	#[error("base snapshot is too large for byte coordinates")]
	BaseSnapshotTooLarge,
	/// The base snapshot is not UTF-8 and cannot be edited as text.
	#[error("base snapshot is not valid UTF-8 and cannot be edited as text")]
	BaseSnapshotNotUtf8,
	/// An `omp.hashline` payload did not contain exactly one file section.
	#[error("omp.hashline payload must contain exactly one file section")]
	HashlinePayloadSections,
	/// An `omp.hashline` section named no exact snapshot tag.
	#[error("omp.hashline section must include an exact snapshot tag")]
	HashlineMissingSnapshotTag,
	/// A text intent in `omp.hashline` also requested filesystem operations.
	#[error("omp.hashline text intents cannot contain filesystem operations")]
	HashlineFilesystemOperations,
	/// A snapshot has more lines than the line index can address.
	#[error("snapshot has too many lines")]
	SnapshotTooManyLines,
	/// A copy source is longer than the protocol allows.
	#[error("copy source length exceeds the protocol limit")]
	CopySourceTooLarge,
	/// A document ran out of revision sequence numbers.
	#[error("document revision sequence exhausted")]
	RevisionSequenceExhausted,
	/// A document is larger than the configured limit.
	#[error("document {} is {bytes} bytes; the configured limit is {limit} bytes", .path.display())]
	DocumentTooLarge {
		/// The oversized document path.
		path:  PathBuf,
		/// The document's byte length.
		bytes: u64,
		/// The configured byte limit.
		limit: u64,
	},
	/// Byte edits were not sorted, non-overlapping, and distinct.
	#[error("byte edits must be sorted, non-overlapping, and have distinct starts")]
	EditsNotSorted,
	/// A byte coordinate does not fit in `u64`.
	#[error("byte coordinate does not fit in u64")]
	ByteCoordinateU64,
	/// A byte coordinate does not fit in `usize`.
	#[error("byte coordinate does not fit in usize")]
	ByteCoordinateUsize,
	/// A canonical edit range overflowed `usize`.
	#[error("canonical edit range overflowed usize")]
	CanonicalEditRangeOverflow,
	/// A canonical replacement range overflowed `usize`.
	#[error("canonical replacement range overflowed usize")]
	CanonicalReplacementRangeOverflow,
	/// A base-side mapping overflowed `usize`.
	#[error("base mapping overflowed usize")]
	BaseMappingOverflow,
	/// A head-side mapping overflowed `usize`.
	#[error("head mapping overflowed usize")]
	HeadMappingOverflow,
	/// A mapped edit range was reversed.
	#[error("mapped edit range was reversed")]
	MappedEditRangeReversed,
	/// The edited content length overflowed `usize`.
	#[error("edited content length overflowed usize")]
	EditedContentLengthOverflow,
	/// Mapped edits were out of bounds or overlapping.
	#[error("mapped edits were out of bounds or overlapping")]
	MappedEditsOutOfBounds,
	/// The edited content length did not match its checked size.
	#[error("edited content length did not match its checked size")]
	EditedContentLengthMismatch,
	/// An edit intent produced no change repeatedly; the patcher's diagnostic
	/// names the path and the repeat count.
	#[error("{}", no_change_loop_diagnostic(.path, *.count))]
	NoChangeLoop {
		/// The document path the repeated no-op edit targeted.
		path:  Str,
		/// How many consecutive no-change edits were seen.
		count: u32,
	},
}

/// Why a protocol message or protocol state transition was invalid.
#[derive(Debug, thiserror::Error)]
pub enum ProtocolViolation {
	/// The document actor stopped before answering.
	#[error("document actor is unavailable")]
	ActorUnavailable,
	/// A document formatter reported failure (test fixtures).
	#[error("formatter failed")]
	FormatterFailed,
	/// The LSP registry rejected the request.
	#[error(transparent)]
	LspRegistry(Box<LspRegistryError>),
}

/// A document-server result.
pub type Result<T> = result::Result<T, Error>;
