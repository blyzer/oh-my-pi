//! Document-server connection and revision-pinned document operations.

use std::{
	collections::HashMap,
	fmt::{self, Write as _},
	future::Future,
	mem,
	path::{Path, PathBuf},
	pin::Pin,
	sync::{
		Arc, Weak,
		atomic::{AtomicU64, Ordering},
	},
	time::Duration,
};

use bytes::{Bytes, BytesMut};
use omp_core::{FastHashMap, FastHashSet, Str, StrMut, sf};
use omp_edit::store::EditStore;
use omp_ext::workspace_trust::WorkspaceTrust;
use omp_proto::{
	document::v1::{
		self as pb, LspWriteScope, client_frame, commit_transaction_response, document_target,
		read_document_response, read_selection, server_frame,
	},
	lsp::{Diagnostic, Severity},
};
#[cfg(feature = "cap-ssh")]
use omp_ssh::SshService;
use parking_lot::{Mutex, RwLock};
use prost::Message;
use thiserror::Error;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::{
	io,
	io::{AsyncRead, AsyncWrite},
	time::{self, Instant},
};
use tokio_util::sync::CancellationToken;

use super::vault::VaultService;
use crate::{
	docserver::{
		client::{TerminalEventReceiver, terminal_event_channel},
		connection::{PROTOCOL_MAJOR, PROTOCOL_MINOR},
		diagnostics::parse_push,
		wire::{self, FrameConfig},
	},
	write_boundary::{SharedBoundary, WriteBoundary},
	write_scope::{self, WriteScope, WriteScopeDenied},
};
/// The ACP editor on the other end of a session, as the environment reaches
/// it for document buffers and write-backs (ADR 0037).
///
/// The editor is never a document authority: its buffer is at most the base a
/// tool reads and proposes against, every write commits through the document
/// authority, and the committed bytes are only then written back. The boxed
/// futures are confined to this cold dynamic RPC boundary, one allocation per
/// editor round trip; ordinary document and tool calls remain statically
/// dispatched.
pub trait AcpDocumentBackend: Send + Sync {
	/// Deadline the editor applies to each request (`sv_acp_fs_timeout`); the
	/// environment bounds its own wait by it.
	fn deadline(&self) -> Duration;

	/// The `fs/*` methods the editor serves; fixed for the binding.
	fn capabilities(&self) -> EditorCapabilities;

	/// Reads the editor's whole current UTF-8 buffer for a canonical absolute
	/// path inside the project root.
	fn read_text(
		&self,
		absolute_path: Str,
	) -> Pin<Box<dyn Future<Output = Result<Str, EditorIoError>> + Send + '_>>;

	/// Writes committed bytes back to the editor (ADR 0037 §4.3).
	///
	/// The write-back is queued behind earlier write-backs of the same path
	/// before this returns, so it runs to its end even when the returned
	/// future is dropped; the future only reports the outcome.
	fn write_back(
		&self,
		write_back: WriteBack,
	) -> Pin<Box<dyn Future<Output = Result<WriteBackOutcome, EditorIoError>> + Send + '_>>;
}

/// The editor's `fs/*` capabilities (`clientCapabilities.fs`, ADR 0037 §1).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EditorCapabilities {
	/// `fs.readTextFile`: buffers are read as the document base, before each
	/// write-back, and once after it.
	pub read:  bool,
	/// `fs.writeTextFile`: every commit is written back.
	pub write: bool,
}

/// One write-back of committed bytes to the editor (ADR 0037 §4.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WriteBack {
	/// Canonical absolute path inside the project root.
	pub path:    Str,
	/// The committed bytes R, in the file's encoding on disk.
	pub content: Str,
	/// The buffer B the commit used as its base, normalized to LF without a
	/// BOM; `None` when the commit read no buffer (a create, or an editor that
	/// serves no reads), and R is then written as is.
	pub base:    Option<Str>,
}

/// What one write-back did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WriteBackOutcome {
	/// The editor holds the committed bytes, merged with what the user typed
	/// since the base.
	Written {
		/// The bytes sent when they differ from R: the user's changes since
		/// the base merged onto it.
		merged:    Option<Str>,
		/// The buffer read back after the write when it differs from what was
		/// sent: the client reformatted it.
		read_back: Option<Str>,
	},
	/// Skipped: the user's changes since the base overlap the commit, so the
	/// editor's own dirty-versus-disk handling takes over.
	Conflict {
		/// Overlapping ranges in the base's normalized byte coordinates.
		ranges: Vec<crate::docserver::ByteRange>,
	},
	/// Skipped: a newer committed revision of the same path replaced this one
	/// before it was sent.
	Superseded,
}

/// Why the editor produced no buffer for a request.
///
/// Each variant crosses the environment wire as one
/// [`omp_proto::env::v1::ProtocolErrorCode`], so the daemon sees the same
/// classification an in-process editor reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub enum EditorIoError {
	/// No editor answers document requests on this connection.
	#[error("no editor answers document requests on this connection")]
	Unbound,
	/// The editor does not serve this request now: `sv_acp_fs off`, the
	/// capability is not advertised, no session is open, or the session or
	/// path is not eligible.
	#[error("the editor does not serve this request")]
	Unavailable,
	/// The editor did not answer before the deadline.
	#[error("the editor did not answer before the deadline")]
	Timeout,
	/// The editor connection or session ended before it answered.
	#[error("the editor connection closed before it answered")]
	Disconnected,
	/// The editor answered with an error.
	#[error("the editor refused the request")]
	Refused,
	/// The editor's answer does not have the expected shape.
	#[error("the editor's answer is malformed")]
	Malformed,
	/// The editor's buffer is larger than the document snapshot cap.
	#[error("the editor's buffer exceeds the document snapshot cap")]
	Oversize,
	/// Too many editor requests are already pending on this invocation.
	#[error("too many editor requests are pending")]
	Busy,
}

impl EditorIoError {
	/// The environment-wire code carrying this classification.
	pub(crate) const fn protocol_code(self) -> omp_proto::env::v1::ProtocolErrorCode {
		use omp_proto::env::v1::ProtocolErrorCode as Code;
		match self {
			Self::Unbound => Code::NotFound,
			Self::Unavailable => Code::PreconditionFailed,
			Self::Timeout => Code::DeadlineExceeded,
			Self::Disconnected => Code::Cancelled,
			Self::Refused => Code::PermissionDenied,
			Self::Malformed => Code::InvalidArgument,
			Self::Oversize => Code::Unsupported,
			Self::Busy => Code::ResourceExhausted,
		}
	}

	/// Classifies an environment-wire error code; a code no variant sends is a
	/// refusal.
	pub(crate) fn from_protocol_code(code: i32) -> Self {
		use omp_proto::env::v1::ProtocolErrorCode as Code;
		match Code::try_from(code) {
			Ok(Code::NotFound) => Self::Unbound,
			Ok(Code::PreconditionFailed) => Self::Unavailable,
			Ok(Code::DeadlineExceeded) => Self::Timeout,
			Ok(Code::Cancelled) => Self::Disconnected,
			Ok(Code::InvalidArgument) => Self::Malformed,
			Ok(Code::Unsupported) => Self::Oversize,
			Ok(Code::ResourceExhausted) => Self::Busy,
			Ok(
				Code::PermissionDenied
				| Code::Unspecified
				| Code::Internal
				| Code::AlreadyExists
				| Code::Uncommitted
				| Code::PlacementUnavailable,
			)
			| Err(_) => Self::Refused,
		}
	}
}

impl WriteBackOutcome {
	/// The outcome as it crosses the environment wire, in an
	/// `AcpDocumentAnswer` to an `AcpWriteQuery`.
	#[must_use]
	pub fn into_wire(self) -> omp_proto::env::v1::AcpWriteBack {
		use omp_proto::env::v1::{
			AcpWriteBack, AcpWriteConflict, AcpWriteSuperseded, AcpWritten, acp_write_back::Outcome,
		};
		let outcome = match self {
			Self::Written { merged, read_back } => Outcome::Written(AcpWritten {
				merged:    merged.map(|merged| merged.as_str().to_owned()),
				read_back: read_back.map(|read_back| read_back.as_str().to_owned()),
			}),
			Self::Conflict { ranges } => Outcome::Conflict(AcpWriteConflict {
				ranges: ranges
					.into_iter()
					.map(|range| pb::ByteRange { start: range.start(), end: range.end() })
					.collect(),
			}),
			Self::Superseded => Outcome::Superseded(AcpWriteSuperseded {}),
		};
		AcpWriteBack { outcome: Some(outcome) }
	}

	/// Decodes an outcome from the environment wire.
	///
	/// # Errors
	///
	/// [`EditorIoError::Malformed`] when the outcome is missing or a range is
	/// reversed.
	pub fn from_wire(write_back: omp_proto::env::v1::AcpWriteBack) -> Result<Self, EditorIoError> {
		use omp_proto::env::v1::acp_write_back::Outcome;
		match write_back.outcome {
			Some(Outcome::Written(written)) => Ok(Self::Written {
				merged:    written.merged.map(Str::from),
				read_back: written.read_back.map(Str::from),
			}),
			Some(Outcome::Conflict(conflict)) => Ok(Self::Conflict {
				ranges: conflict
					.ranges
					.iter()
					.map(|range| crate::docserver::ByteRange::new(range.start, range.end))
					.collect::<Result<_, _>>()
					.map_err(|_| EditorIoError::Malformed)?,
			}),
			Some(Outcome::Superseded(_)) => Ok(Self::Superseded),
			None => Err(EditorIoError::Malformed),
		}
	}
}

/// Metadata established by the document protocol hello exchange.
#[derive(Clone, Debug)]
pub struct DocumentHello {
	/// Negotiated protocol major version.
	pub protocol_major:  u32,
	/// Negotiated protocol minor version.
	pub protocol_minor:  u32,
	/// Stable identity of the connected document workspace.
	pub workspace_id:    Bytes,
	/// Canonical file URI of the connected workspace root.
	pub root_uri:        Str,
	/// Epoch scoping transaction idempotency keys.
	pub server_epoch:    Bytes,
	/// Executable-generation identity of the serving document authority.
	pub server_build:    Str,
	/// Workspace trust under which the authority loads project configuration.
	pub workspace_trust: ServedWorkspaceTrust,
}

/// The workspace trust a running document authority reported in its hello.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::Display)]
#[strum(serialize_all = "snake_case")]
pub enum ServedWorkspaceTrust {
	/// The authority loads no project LSP/DAP configuration or local bin.
	Untrusted,
	/// The authority loads the project's LSP/DAP configuration.
	Trusted,
	/// The authority reported no decision (it predates the field), so what it
	/// loads is unknown.
	Unreported,
}

impl ServedWorkspaceTrust {
	/// Reads the decision a document `ServerHello` carries.
	#[must_use]
	pub fn from_wire(value: i32) -> Self {
		match pb::WorkspaceTrust::try_from(value) {
			Ok(pb::WorkspaceTrust::Trusted) => Self::Trusted,
			Ok(pb::WorkspaceTrust::Untrusted) => Self::Untrusted,
			Ok(pb::WorkspaceTrust::Unspecified) | Err(_) => Self::Unreported,
		}
	}

	/// Whether this is exactly `trust`.
	#[must_use]
	pub const fn is(self, trust: WorkspaceTrust) -> bool {
		matches!(
			(self, trust),
			(Self::Trusted, WorkspaceTrust::Trusted) | (Self::Untrusted, WorkspaceTrust::Untrusted)
		)
	}
}

/// A terminal loss of continuity in a document-server event stream.
#[derive(Clone, Debug, Error)]
#[error("document event stream ended ({failure:?}); skipped {skipped_events} events: {message}")]
pub struct EventStreamError {
	/// Stream family whose continuity was lost.
	pub stream:         pb::EventStreamKind,
	/// Terminal failure classification.
	pub failure:        pb::EventStreamFailure,
	/// Number of events overwritten before a lag failure.
	pub skipped_events: u64,
	/// Server-provided diagnostic.
	pub message:        Str,
}

/// One ordered DAP output or lifecycle event.
#[derive(Clone, Debug)]
pub enum DapRegistryEvent {
	/// Bounded adapter or debuggee output.
	Output(pb::DapOutput),
	/// Bounded adapter lifecycle or debugger event.
	Event(pb::DapEvent),
}

/// One connection-wide LSP registry event.
#[derive(Clone, Debug)]
pub enum LspRegistryEvent {
	/// Notification emitted by a bound language server.
	Event(pb::LspEvent),
	/// Binding lifecycle or synchronization-policy change.
	Binding(pb::LspBindingEvent),
}

/// The terminally contiguous event stream attached to an open document lease.
#[derive(Debug)]
pub struct DocumentEvents {
	receiver: TerminalEventReceiver<pb::DocumentEvent, EventStreamError>,
}

impl DocumentEvents {
	/// Waits for the next event, returning the terminal continuity error once.
	pub async fn next_event(&self) -> Result<pb::DocumentEvent, EventStreamError> {
		self
			.receiver
			.next_event()
			.await
			.unwrap_or_else(|| Err(closed_stream_error(pb::EventStreamKind::Document)))
	}
}

/// The terminally contiguous connection-wide LSP event stream.
#[derive(Debug)]
pub struct LspEvents {
	receiver: TerminalEventReceiver<LspRegistryEvent, EventStreamError>,
}

impl LspEvents {
	/// Waits for the next LSP or binding event.
	pub async fn next_event(&self) -> Result<LspRegistryEvent, EventStreamError> {
		self
			.receiver
			.next_event()
			.await
			.unwrap_or_else(|| Err(closed_stream_error(pb::EventStreamKind::LspRegistry)))
	}
}

type DocumentEventResult = Result<pb::DocumentEvent, EventStreamError>;
type DocumentEventSender = flume::Sender<DocumentEventResult>;
type DocumentEventSubscribers = HashMap<Bytes, (Bytes, DocumentEventSender)>;
type PendingDocumentEvents = HashMap<Bytes, Vec<DocumentEventResult>>;
type PendingDapEvents = HashMap<Bytes, Vec<DapRegistryEvent>>;
type PendingRequests = HashMap<u64, flume::Sender<Result<pb::ServerFrame, ()>>>;

pub(crate) type RehostFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
pub(crate) type RehostCallback = Arc<dyn Fn() -> RehostFuture + Send + Sync>;
/// A document-server lease pinned to the revision returned by `OpenDocument`.
///
/// Dropping the lease sends a best-effort close request, keeping lease release
/// resource-owned even when an executor future is cancelled.
#[derive(Debug)]
#[must_use]
pub struct DocumentLease {
	lease_id: Bytes,
	head:     pb::DocumentHead,
	host:     Arc<Inner>,
	events:   Option<DocumentEvents>,
	released: bool,
}

impl DocumentLease {
	/// Returns the opaque connection-owned lease identity.
	pub const fn id(&self) -> &Bytes {
		&self.lease_id
	}

	/// Returns the immutable head to which reads and edits are pinned.
	pub const fn head(&self) -> &pb::DocumentHead {
		&self.head
	}

	/// Takes the terminally contiguous event stream for this lease.
	///
	/// A lease has exactly one event consumer. Subsequent calls return `None`.
	pub const fn take_events(&mut self) -> Option<DocumentEvents> {
		self.events.take()
	}

	/// Advances this lease to a committed head returned for the same document.
	pub(crate) fn advance(&mut self, head: pb::DocumentHead) -> Result<(), DocumentError> {
		if head.revision.is_none() || head.document != self.head.document {
			return Err(unexpected("committed head for the leased document"));
		}
		self.head = head;
		Ok(())
	}

	fn revision(&self) -> Result<pb::Revision, DocumentError> {
		self
			.head
			.revision
			.clone()
			.ok_or(DocumentError::MalformedResponse(MalformedReason::HeadOmittedRevision))
	}
}

/// Connection-owned exclusive workspace reservation.
#[derive(Debug)]
#[must_use]
pub struct WorkspaceLease {
	lease_id: Bytes,
	host:     Arc<Inner>,
	released: bool,
}

impl WorkspaceLease {
	/// Returns the opaque reservation identity.
	pub const fn id(&self) -> &Bytes {
		&self.lease_id
	}
}

impl Drop for WorkspaceLease {
	fn drop(&mut self) {
		if self.released {
			return;
		}
		let Some(connection) = self.host.current_connection() else {
			return;
		};
		let request_id = self.host.next_request.fetch_add(1, Ordering::Relaxed);
		if request_id == 0 {
			return;
		}
		let _ = connection.writer.try_send(pb::ClientFrame {
			request_id,
			body: Some(client_frame::Body::ReleaseWorkspaceLease(pb::ReleaseWorkspaceLeaseRequest {
				workspace_lease_id: self.lease_id.clone(),
			})),
		});
	}
}

impl Drop for DocumentLease {
	fn drop(&mut self) {
		self.host.leased.lock().remove(&self.lease_id);
		let Some(connection) = self.host.current_connection() else {
			return;
		};
		connection.document_events.lock().remove(&self.lease_id);
		if self.released {
			return;
		}
		let request_id = self.host.next_request.fetch_add(1, Ordering::Relaxed);
		if request_id == 0 {
			return;
		}
		let _ = connection.writer.try_send(pb::ClientFrame {
			request_id,
			body: Some(client_frame::Body::CloseDocument(pb::CloseDocumentRequest {
				lease_id: self.lease_id.clone(),
			})),
		});
	}
}

/// Why a document-server response frame was rejected.
#[derive(Clone, Copy, Debug)]
pub enum MalformedReason {
	/// A document head reply omitted its committed revision.
	HeadOmittedRevision,
	/// A lease was presented on a connection that did not issue it.
	LeaseOtherConnection,
	/// The first server frame was not the expected handshake hello.
	ExpectedServerHello,
	/// The server negotiated a protocol version this client does not speak.
	UnsupportedProtocolVersion,
	/// The server answered with a revision other than the one requested.
	RevisionMismatch,
	/// A response frame lacked the field or variant the caller required.
	Unexpected {
		/// Description of the response shape that was required.
		expected: &'static str,
	},
}

impl fmt::Display for MalformedReason {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str(match self {
			Self::HeadOmittedRevision => "document head omitted its revision",
			Self::LeaseOtherConnection => "document lease belongs to another document connection",
			Self::ExpectedServerHello => "expected ServerHello as the first server frame",
			Self::UnsupportedProtocolVersion => {
				"document server negotiated an unsupported protocol version"
			},
			Self::RevisionMismatch => {
				"document server returned a revision other than the requested revision"
			},
			Self::Unexpected { expected } => expected,
		})
	}
}

/// A document host connection, protocol, or server operation failed.
#[derive(Debug, Error)]
pub enum DocumentError {
	/// Transport framing or serialization error.
	#[error(transparent)]
	Wire(#[from] wire::WireError),
	/// Server connection was closed unexpectedly.
	#[error("document-server connection closed")]
	Disconnected,
	/// Document operation was cancelled before completion.
	#[error("document operation was cancelled")]
	Cancelled,
	/// Document server rejected the operation.
	#[error("document server rejected the operation ({code}): {message}")]
	Protocol {
		/// Server status code.
		code:    i32,
		/// Server error message.
		message: Str,
	},
	/// Server response frame was invalid or unexpected.
	#[error("malformed document-server response: {0}")]
	MalformedResponse(MalformedReason),
	/// The calling invocation's write scope (plan mode, or a read-only
	/// subagent of a plan-mode session) refused the mutation before it
	/// reached the authority.
	#[error(transparent)]
	WriteScope(#[from] WriteScopeDenied),
	/// The entry has to keep its name, because the command sandbox denies it by
	/// that name.
	#[error(transparent)]
	ProtectedMove(crate::exec_settings::ProtectedWriteError),
}
#[derive(Clone, Debug)]
enum DocumentEndpoint {
	#[cfg(unix)]
	Unix(PathBuf),
	#[cfg(windows)]
	WindowsPipe(PathBuf),
}

#[derive(Debug)]
struct ReconnectAttempt {
	complete: CancellationToken,
}

#[derive(Debug)]
struct ConnectionState {
	current:         Option<Arc<ConnState>>,
	reconnect:       Option<Arc<ReconnectAttempt>>,
	terminal:        bool,
	next_generation: u64,
}

#[derive(Debug)]
struct ConnState {
	generation:               u64,
	writer:                   flume::Sender<pb::ClientFrame>,
	pending:                  Mutex<PendingRequests>,
	document_events:          Mutex<DocumentEventSubscribers>,
	pending_document_events:  Mutex<PendingDocumentEvents>,
	pending_dap_events:       Mutex<PendingDapEvents>,
	document_event_sequences: Mutex<HashMap<Bytes, u64>>,
	lsp_event_sender:         flume::Sender<Result<LspRegistryEvent, EventStreamError>>,
	lsp_events:               Mutex<Option<LspEvents>>,
	shutdown:                 CancellationToken,
}

type LateDiagnosticsSink =
	Arc<dyn Fn(omp_session::late_diagnostics::LateDiagnostics) + Send + Sync + 'static>;

#[derive(Clone, Debug)]
struct PendingLateDiagnostics {
	revision:  pb::Revision,
	path:      Str,
	delivered: FastHashSet<Str>,
}

struct Inner {
	hello:              DocumentHello,
	resource_mutations: RwLock<Option<ResourceMutationServices>>,
	connection:         RwLock<ConnectionState>,
	endpoint:           Option<DocumentEndpoint>,
	rehost:             RwLock<Option<RehostCallback>>,
	next_request:       AtomicU64,
	shutdown:           CancellationToken,
	edit_store:         EditStore,
	/// Editor bound by the owning composition for its in-process native calls.
	in_process_editor:  RwLock<Option<crate::editor_base::EditorRoute>>,
	late_diagnostics:   Mutex<FastHashMap<Bytes, PendingLateDiagnostics>>,
	recent_diagnostics: Mutex<FastHashMap<Bytes, pb::LspEvent>>,
	late_inflight:      Mutex<FastHashSet<Bytes>>,
	late_inflight_uris: Mutex<FastHashSet<Str>>,
	late_sink:          RwLock<Option<(u64, LateDiagnosticsSink)>>,
	/// Paths the file tools refuse to write (ADR 0072 D5).
	protected_writes:   RwLock<Arc<[PathBuf]>>,
	/// What the command sandbox denies by name; see
	/// [`DocumentHost::admit_move`].
	named_locations:    RwLock<NamedLocations>,
	/// See [`DocumentHost::unchecked_moves`].
	unchecked_moves:    RwLock<Option<Str>>,
	/// See [`DocumentHost::set_write_boundary`].
	write_boundary:     SharedBoundary,
	/// The URI behind each open lease, kept only for the boundary: a change can
	/// name its document by the lease alone.
	leased:             Mutex<FastHashMap<Bytes, Str>>,
}

/// See [`crate::exec_sandbox::named_locations`].
#[derive(Default)]
struct NamedLocations {
	read:  Vec<PathBuf>,
	write: Vec<PathBuf>,
}

impl fmt::Debug for Inner {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("Inner")
			.field("hello", &self.hello)
			.field("endpoint", &self.endpoint)
			.field("connection", &self.connection)
			.field("rehost", &self.rehost.read().is_some())
			.finish_non_exhaustive()
	}
}

/// App-owned SSH and vault authorities used by document resource writes, and
/// the sessions directory holding every session's `local://` scratch root.
#[derive(Clone, Debug)]
pub(super) struct ResourceMutationServices {
	#[cfg(feature = "cap-ssh")]
	pub(super) ssh:            SshService,
	pub(super) vault:          VaultService,
	pub(super) local_sessions: PathBuf,
}

/// Client connection to the project document server.
#[derive(Clone, Debug)]
pub struct DocumentHost {
	inner: Arc<Inner>,
}

/// Commit-lifetime diagnostic fence closing the response/event race.
pub(crate) struct LateDiagnosticsAttempt {
	host:      DocumentHost,
	documents: Vec<Bytes>,
	uris:      Vec<Str>,
}

impl Drop for LateDiagnosticsAttempt {
	fn drop(&mut self) {
		let mut inflight = self.host.inner.late_inflight.lock();
		let mut inflight_uris = self.host.inner.late_inflight_uris.lock();
		let mut recent = self.host.inner.recent_diagnostics.lock();
		for document in &self.documents {
			inflight.remove(document);
			recent.remove(document);
		}
		for uri in &self.uris {
			inflight_uris.remove(uri);
		}
	}
}

impl DocumentHost {
	/// Binds the current Agent mailbox projection for deferred diagnostics.
	pub(crate) fn bind_late_diagnostics(&self, id: u64, sink: LateDiagnosticsSink) {
		*self.inner.late_sink.write() = Some((id, sink));
	}

	/// Clears pending delivery while retaining the currently bound sink.
	pub(crate) fn reset_late_diagnostics(&self, id: u64) {
		if self
			.inner
			.late_sink
			.read()
			.as_ref()
			.is_some_and(|(owner, _)| *owner == id)
		{
			self.inner.late_diagnostics.lock().clear();
			self.inner.recent_diagnostics.lock().clear();
			self.inner.late_inflight.lock().clear();
			self.inner.late_inflight_uris.lock().clear();
		}
	}

	/// Removes the deferred-diagnostics projection only when `id` still owns it.
	pub(crate) fn unbind_late_diagnostics(&self, id: u64) {
		let mut sink = self.inner.late_sink.write();
		if sink.as_ref().is_some_and(|(owner, _)| *owner == id) {
			*sink = None;
			self.inner.late_diagnostics.lock().clear();
			self.inner.recent_diagnostics.lock().clear();
			self.inner.late_inflight.lock().clear();
			self.inner.late_inflight_uris.lock().clear();
		}
	}

	/// Invalidates late findings superseded by any non-document-host mutation.
	pub(crate) fn invalidate_late_diagnostics_path(&self, path: &str) {
		self
			.inner
			.late_diagnostics
			.lock()
			.retain(|_, pending| pending.path != path);
	}

	/// Opens a commit-lifetime fence so diagnostics racing its response can be
	/// retained.
	pub(crate) fn begin_late_diagnostics<'a>(
		&self,
		heads: impl IntoIterator<Item = &'a pb::DocumentHead>,
	) -> LateDiagnosticsAttempt {
		let documents = heads
			.into_iter()
			.filter_map(|head| head.document.as_ref())
			.map(|document| document.id.clone())
			.collect::<Vec<_>>();
		self
			.inner
			.late_diagnostics
			.lock()
			.retain(|document, _| !documents.contains(document));
		self
			.inner
			.late_inflight
			.lock()
			.extend(documents.iter().cloned());
		LateDiagnosticsAttempt { host: self.clone(), documents, uris: Vec::new() }
	}

	/// Opens a commit fence for a create whose document identity is not minted
	/// yet.
	pub(crate) fn begin_late_diagnostics_uri(&self, uri: Str) -> LateDiagnosticsAttempt {
		let path = absolute_document_path(&uri);
		self
			.inner
			.late_diagnostics
			.lock()
			.retain(|_, pending| pending.path != path);
		self.inner.late_inflight_uris.lock().insert(uri.clone());
		LateDiagnosticsAttempt {
			host:      self.clone(),
			documents: Vec::new(),
			uris:      vec![uri],
		}
	}

	/// Fences the next published diagnostics snapshot to an incomplete commit.
	pub(crate) fn expect_late_diagnostics(&self, head: &pb::DocumentHead, complete: bool) {
		let (Some(document), Some(revision)) = (&head.document, &head.revision) else {
			return;
		};
		self.inner.late_inflight.lock().remove(&document.id);
		if complete {
			self.inner.late_diagnostics.lock().remove(&document.id);
			self.inner.recent_diagnostics.lock().remove(&document.id);
			return;
		}
		self
			.inner
			.late_diagnostics
			.lock()
			.insert(document.id.clone(), PendingLateDiagnostics {
				revision:  revision.clone(),
				path:      absolute_document_path(&document.uri),
				delivered: FastHashSet::default(),
			});
		let ready = self
			.inner
			.recent_diagnostics
			.lock()
			.remove(&document.id)
			.filter(|event| event.revision.as_ref() == Some(revision));
		if let Some(event) = ready {
			self.inner.publish_late_diagnostics(event);
		}
	}

	/// Binds (or clears) the editor the owning composition's in-process native
	/// calls read buffers from; each bind starts a fresh, unanchored session.
	pub(crate) fn bind_in_process_editor(&self, editor: Option<Arc<dyn AcpDocumentBackend>>) {
		*self.inner.in_process_editor.write() = editor.map(|editor| {
			let session = Arc::new(crate::editor_base::EditorSession::new(
				editor.deadline(),
				editor.capabilities(),
			));
			crate::editor_base::EditorRoute::new(editor, session)
		});
	}

	pub(crate) fn in_process_editor(&self) -> Option<crate::editor_base::EditorRoute> {
		self.inner.in_process_editor.read().clone()
	}

	/// Installs the app-owned capability-checked internal resource writers.
	pub(super) fn set_resource_mutations(&self, services: ResourceMutationServices) {
		*self.inner.resource_mutations.write() = Some(services);
	}

	pub(super) fn resource_mutations(&self) -> Option<ResourceMutationServices> {
		self.inner.resource_mutations.read().clone()
	}

	/// The sessions directory holding every session's `local://` scratch
	/// root, once the composition installed its resource writers.
	pub(super) fn local_sessions_dir(&self) -> Option<PathBuf> {
		self
			.inner
			.resource_mutations
			.read()
			.as_ref()
			.map(|services| services.local_sessions.clone())
	}

	/// Connects to an already-running document server and completes its hello.
	pub async fn connect<S>(stream: S) -> Result<Self, DocumentError>
	where
		S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
	{
		Self::connect_stream(stream, None, SharedBoundary::default()).await
	}

	/// As [`Self::connect`], for a server in this process that judges what it
	/// opens by the same `boundary` ([`Self::set_write_boundary`]).
	pub(crate) async fn connect_bounded<S>(
		stream: S,
		boundary: SharedBoundary,
	) -> Result<Self, DocumentError>
	where
		S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
	{
		Self::connect_stream(stream, None, boundary).await
	}

	/// Connects to an already-running document server over a Unix-domain socket.
	#[cfg(unix)]
	pub async fn connect_uds(path: impl AsRef<Path>) -> Result<Self, DocumentError> {
		let path = path.as_ref().to_path_buf();
		let stream = UnixStream::connect(&path)
			.await
			.map_err(wire::WireError::from)?;
		Self::connect_uds_stream(path, stream).await
	}

	#[cfg(unix)]
	pub(crate) async fn connect_uds_stream(
		path: impl AsRef<Path>,
		stream: UnixStream,
	) -> Result<Self, DocumentError> {
		Self::connect_stream(
			stream,
			Some(DocumentEndpoint::Unix(path.as_ref().to_path_buf())),
			SharedBoundary::default(),
		)
		.await
	}

	/// Connects to an already-running document server over an owner named pipe.
	#[cfg(windows)]
	pub async fn connect_pipe(path: impl AsRef<Path>) -> Result<Self, DocumentError> {
		let path = path.as_ref().to_path_buf();
		let stream =
			crate::docserver::windows::connect_owner_pipe(&path).map_err(wire::WireError::from)?;
		Self::connect_pipe_stream(path, stream).await
	}

	#[cfg(windows)]
	pub(crate) async fn connect_pipe_stream(
		path: impl AsRef<Path>,
		stream: tokio::net::windows::named_pipe::NamedPipeClient,
	) -> Result<Self, DocumentError> {
		Self::connect_stream(
			stream,
			Some(DocumentEndpoint::WindowsPipe(path.as_ref().to_path_buf())),
			SharedBoundary::default(),
		)
		.await
	}

	async fn connect_stream<S>(
		stream: S,
		endpoint: Option<DocumentEndpoint>,
		write_boundary: SharedBoundary,
	) -> Result<Self, DocumentError>
	where
		S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
	{
		let negotiated = negotiate(stream).await?;
		let inner = Arc::new(Inner {
			hello: negotiated.0,
			resource_mutations: RwLock::new(None),
			connection: RwLock::new(ConnectionState {
				current:         None,
				reconnect:       None,
				terminal:        false,
				next_generation: 1,
			}),
			endpoint,
			rehost: RwLock::new(None),
			next_request: AtomicU64::new(1),
			shutdown: CancellationToken::new(),
			edit_store: EditStore::default(),
			in_process_editor: RwLock::new(None),
			late_diagnostics: Mutex::new(FastHashMap::default()),
			recent_diagnostics: Mutex::new(FastHashMap::default()),
			late_inflight: Mutex::new(FastHashSet::default()),
			late_inflight_uris: Mutex::new(FastHashSet::default()),
			late_sink: RwLock::new(None),
			protected_writes: RwLock::new(crate::exec_settings::host_protected_write_paths().into()),
			named_locations: RwLock::default(),
			unchecked_moves: RwLock::default(),
			write_boundary,
			leased: Mutex::default(),
		});
		install_connection(&inner, negotiated.1, negotiated.2, negotiated.3, negotiated.4, None);
		Ok(Self { inner })
	}

	/// The paths the file tools refuse to write (ADR 0072 D5).
	pub(crate) fn protected_writes(&self) -> Arc<[PathBuf]> {
		self.inner.protected_writes.read().clone()
	}

	/// What the file tools of this host may not read.
	pub(crate) fn read_guard(&self) -> crate::read_guard::ReadGuard {
		crate::read_guard::ReadGuard::new(&self.protected_writes())
	}

	/// Adds the session's protected paths to this host's set. The set only
	/// grows.
	pub(crate) fn extend_protected_writes(&self, paths: &[PathBuf]) {
		let mut current = self.inner.protected_writes.write();
		let mut merged = current.to_vec();
		for path in paths {
			if !merged.contains(path) {
				merged.push(path.clone());
			}
		}
		*current = merged.into();
	}

	/// Holds every change this host makes to what the exec sandbox lets a
	/// command write. Set once, before the host serves a confined session.
	pub(crate) fn set_write_boundary(&self, boundary: WriteBoundary) {
		let _ = self.inner.write_boundary.set(boundary);
	}

	/// The boundary of a confined session; `None` for every other one.
	pub(crate) fn write_boundary(&self) -> Option<&WriteBoundary> {
		self.inner.write_boundary.get()
	}

	/// Admits a change to the absolute `path` under the write boundary, if any.
	/// The caller asks the invocation's write scope itself.
	pub(crate) fn admit_boundary(&self, path: &Path) -> Result<(), WriteScopeDenied> {
		self
			.write_boundary()
			.map_or(Ok(()), |boundary| boundary.admit_path(path))
	}

	/// Admits a change to `uri` under the calling invocation's write scope and
	/// the write boundary.
	pub(crate) fn admit_uri(&self, uri: &str) -> Result<(), WriteScopeDenied> {
		write_scope::admit_uri(uri)?;
		self
			.write_boundary()
			.map_or(Ok(()), |boundary| boundary.admit_uri(uri))
	}

	/// As [`Self::admit_uri`], for the removal of the entry `uri` names.
	fn admit_uri_removal(&self, uri: &str) -> Result<(), WriteScopeDenied> {
		write_scope::admit_uri(uri)?;
		self
			.write_boundary()
			.map_or(Ok(()), |boundary| boundary.admit_uri_removal(uri))
	}

	/// The write scope a language-server request carries. No language server
	/// runs in a confined session; if one did, it could change nothing.
	fn lsp_write_scope(&self) -> Option<LspWriteScope> {
		match write_scope::current() {
			Some(scope) => Some(scope.to_proto()),
			None => self
				.write_boundary()
				.map(|_| WriteScope::ReadOnly.to_proto()),
		}
	}

	/// Admits a change to the document `head` names.
	fn admit_document(&self, head: &pb::DocumentHead) -> Result<(), WriteScopeDenied> {
		match head.document.as_ref().map(|document| document.uri.as_str()) {
			Some(uri) if !uri.is_empty() => self.admit_uri(uri),
			_ => self.admit_unresolved("an unnamed document"),
		}
	}

	/// Admits one transaction operation: its target, and a move's destination.
	/// A write scope refuses a lease- or id-addressed target, which carries no
	/// path; the write boundary knows the path behind a lease of this host.
	fn admit_mutation(&self, mutation: &pb::DocumentMutation) -> Result<(), WriteScopeDenied> {
		match mutation
			.document
			.as_ref()
			.and_then(|document| document.target.as_ref())
		{
			Some(document_target::Target::Uri(uri)) => self.admit_uri(uri)?,
			Some(document_target::Target::LeaseId(lease)) => {
				write_scope::admit_unresolved("a lease-addressed document")?;
				if let Some(boundary) = self.write_boundary() {
					let uri = self.inner.leased.lock().get(lease).cloned();
					match uri {
						Some(uri) => boundary.admit_uri(&uri)?,
						None => self.admit_unresolved("a document of an unknown lease")?,
					}
				}
			},
			_ => self.admit_unresolved("a document without a path")?,
		}
		match &mutation.operation {
			Some(pb::document_mutation::Operation::Move(moved)) => {
				self.admit_uri(&moved.destination_uri)
			},
			Some(pb::document_mutation::Operation::MoveWithContent(moved)) => {
				self.admit_uri(&moved.destination_uri)
			},
			_ => Ok(()),
		}
	}

	/// Refuses a change that names no path, wherever a scope or the boundary
	/// would have to judge one.
	fn admit_unresolved(&self, target: &str) -> Result<(), WriteScopeDenied> {
		write_scope::admit_unresolved(target)?;
		self
			.write_boundary()
			.map_or(Ok(()), |_| Err(WriteScopeDenied::OutsideSandbox { target: Str::new(target) }))
	}

	/// What to tell the session about denied paths that the document server may
	/// not know, because another session started it.
	pub(crate) fn unchecked_moves(&self) -> Option<Str> {
		self.inner.unchecked_moves.read().clone()
	}

	pub(crate) fn set_unchecked_moves(&self, note: Str) {
		*self.inner.unchecked_moves.write() = Some(note);
	}

	/// Adds what the session's command sandbox denies by name. The set only
	/// grows.
	pub(crate) fn extend_named_locations(&self, (read, write): (Vec<PathBuf>, Vec<PathBuf>)) {
		fn extend(current: &mut Vec<PathBuf>, paths: Vec<PathBuf>) {
			for path in paths {
				if !current.contains(&path) {
					current.push(path);
				}
			}
		}
		let mut current = self.inner.named_locations.write();
		extend(&mut current.read, read);
		extend(&mut current.write, write);
	}

	/// Refuses another name (a rename, a move, a hard link) for an entry the
	/// command sandbox denies by its name: commands could use it under the new
	/// one. `linked` says that the old name stays, so that a protected file has
	/// two. A file tool may write in `.git` and rename what is there; that is
	/// not refused.
	pub(crate) fn admit_move(
		&self,
		source: &std::path::Path,
		linked: bool,
	) -> Result<(), crate::exec_settings::ProtectedWriteError> {
		let locations = self.inner.named_locations.read();
		if linked {
			let all = [locations.read.as_slice(), locations.write.as_slice()].concat();
			crate::exec_settings::refuse_protected_move(source, &[], &all)?;
			// A link at the source can be followed, and then its target gets the
			// other name.
			match std::fs::canonicalize(source) {
				Ok(target) => crate::exec_settings::refuse_protected_move(&target, &[], &all),
				Err(_) => Ok(()),
			}
		} else {
			crate::exec_settings::refuse_protected_move(source, &locations.write, &locations.read)
		}
	}

	pub(crate) fn admit_move_uri(&self, uri: &str, linked: bool) -> Result<(), DocumentError> {
		// The document server refuses what is no file URI.
		url::Url::parse(uri)
			.ok()
			.and_then(|url| url.to_file_path().ok())
			.map_or(Ok(()), |path| self.admit_move(&path, linked))
			.map_err(DocumentError::ProtectedMove)
	}

	/// Installs the cold authority-rehost path used only by project connections.
	pub(crate) fn install_rehost(&self, callback: RehostCallback) {
		*self.inner.rehost.write() = Some(callback);
	}

	/// Returns the negotiated server and workspace identity.
	pub fn hello(&self) -> &DocumentHello {
		&self.inner.hello
	}

	/// Returns the session-shared edit store.
	pub(crate) fn snapshot_store(&self) -> &EditStore {
		&self.inner.edit_store
	}

	/// Takes the connection-wide LSP registry event stream.
	///
	/// A protocol connection has exactly one ordered LSP event consumer.
	pub fn take_lsp_events(&self) -> Option<LspEvents> {
		let connection = self.inner.current_connection()?;
		connection.lsp_events.lock().take()
	}

	/// Acquires a document lease and pins it to the returned immutable revision.
	pub async fn open(
		&self,
		uri: Str,
		language_id: Option<Str>,
		cancel: &CancellationToken,
	) -> Result<DocumentLease, DocumentError> {
		let (lease, _) = self
			.open_request(
				pb::OpenDocumentRequest {
					uri:         uri.into(),
					language_id: language_id.unwrap_or_default().into(),
				},
				cancel,
			)
			.await?;
		Ok(lease)
	}

	/// Forwards one canonical open request and returns both its owned lease and
	/// unmodified protocol response.
	pub(crate) async fn open_request(
		&self,
		request: pb::OpenDocumentRequest,
		cancel: &CancellationToken,
	) -> Result<(DocumentLease, pb::OpenDocumentResponse), DocumentError> {
		let (body, connection) = self
			.request_with_connection(client_frame::Body::OpenDocument(request), cancel)
			.await?;
		let server_frame::Body::DocumentOpened(opened) = body else {
			return Err(unexpected("OpenDocumentResponse"));
		};
		let head = opened
			.head
			.clone()
			.ok_or_else(|| unexpected("OpenDocumentResponse.head"))?;
		let document_id = head
			.document
			.as_ref()
			.map(|document| document.id.clone())
			.filter(|id| !id.is_empty())
			.ok_or_else(|| unexpected("OpenDocumentResponse.head.document.id"))?;
		if opened.lease_id.len() != 16 || head.revision.is_none() {
			return Err(unexpected("valid lease id and pinned revision"));
		}
		let connection_state = self.inner.connection.read();
		if !connection_state
			.current
			.as_ref()
			.is_some_and(|current| Arc::ptr_eq(current, &connection))
		{
			return Err(DocumentError::Disconnected);
		}
		let (event_sender, event_receiver) = terminal_event_channel();
		connection
			.document_events
			.lock()
			.insert(opened.lease_id.clone(), (document_id.clone(), event_sender.clone()));
		let pending_events = connection
			.pending_document_events
			.lock()
			.remove(&document_id);
		if let Some(events) = pending_events {
			for event in events {
				let _ = event_sender.send(event);
			}
		}
		let pending_events = connection
			.pending_document_events
			.lock()
			.remove(&opened.lease_id);
		if let Some(events) = pending_events {
			for event in events {
				let _ = event_sender.send(event);
			}
		}
		drop(connection_state);
		if self.write_boundary().is_some()
			&& let Some(document) = &head.document
		{
			let uri = Str::new(&document.uri);
			self
				.inner
				.leased
				.lock()
				.insert(opened.lease_id.clone(), uri);
		}
		let lease = DocumentLease {
			lease_id: opened.lease_id.clone(),
			head,
			host: Arc::clone(&self.inner),
			events: Some(DocumentEvents { receiver: event_receiver }),
			released: false,
		};
		Ok((lease, opened))
	}

	/// Reads ranges from the exact revision pinned by `lease`.
	pub async fn read(
		&self,
		lease: &DocumentLease,
		selection: pb::ReadSelection,
		cancel: &CancellationToken,
	) -> Result<pb::ReadDocumentResponse, DocumentError> {
		self
			.read_request(
				lease,
				pb::ReadDocumentRequest {
					document:  Some(lease_target(lease)),
					revision:  Some(lease.revision()?),
					selection: Some(selection),
				},
				cancel,
			)
			.await
	}

	/// Forwards one canonical read request after validating its connection-owned
	/// lease. The protocol permits omitting the revision to read the current
	/// head and permits an explicit retained revision.
	pub(crate) async fn read_request(
		&self,
		lease: &DocumentLease,
		request: pb::ReadDocumentRequest,
		cancel: &CancellationToken,
	) -> Result<pb::ReadDocumentResponse, DocumentError> {
		self.ensure_request_lease(lease, request.document.as_ref())?;
		if request.selection.is_none() {
			return Err(unexpected("ReadDocumentRequest.selection"));
		}
		let requested_revision = request.revision.clone();
		let body = self
			.request(client_frame::Body::ReadDocument(request), cancel)
			.await?;
		let server_frame::Body::DocumentRead(response) = body else {
			return Err(unexpected("ReadDocumentResponse"));
		};
		ensure_requested_head(response.head.as_ref(), requested_revision.as_ref())?;
		Ok(response)
	}

	/// Produces a structural summary from the exact revision pinned by `lease`.
	pub async fn summarize(
		&self,
		lease: &DocumentLease,
		options: pb::CodeSummaryOptions,
		cancel: &CancellationToken,
	) -> Result<pb::SummarizeDocumentResponse, DocumentError> {
		self
			.summarize_request(
				lease,
				pb::SummarizeDocumentRequest {
					document: Some(lease_target(lease)),
					revision: Some(lease.revision()?),
					options:  Some(options),
				},
				cancel,
			)
			.await
	}

	/// Forwards one canonical summary request after validating its
	/// connection-owned lease and optional requested revision.
	pub(crate) async fn summarize_request(
		&self,
		lease: &DocumentLease,
		request: pb::SummarizeDocumentRequest,
		cancel: &CancellationToken,
	) -> Result<pb::SummarizeDocumentResponse, DocumentError> {
		self.ensure_request_lease(lease, request.document.as_ref())?;
		if request.options.is_none() {
			return Err(unexpected("SummarizeDocumentRequest.options"));
		}
		let requested_revision = request.revision.clone();
		let body = self
			.request(client_frame::Body::SummarizeDocument(request), cancel)
			.await?;
		let server_frame::Body::DocumentSummarized(response) = body else {
			return Err(unexpected("SummarizeDocumentResponse"));
		};
		ensure_requested_head(response.head.as_ref(), requested_revision.as_ref())?;
		Ok(response)
	}

	/// Commits every rewrite as one document transaction.
	///
	/// Each item is `(path, previous, next)`. A rejected transaction changes
	/// nothing. A partial commit is rolled back to `previous` before this
	/// returns an error.
	pub(crate) fn read_base_blocking(&self, path: &Path) -> io::Result<(Vec<u8>, Vec<u8>)> {
		let host = self.clone();
		let path = path.to_path_buf();
		let work = async move { host.read_base(&path).await };
		let handle = tokio::runtime::Handle::try_current().map_err(|_| {
			io::Error::new(io::ErrorKind::Unsupported, "document authority has no runtime")
		})?;
		std::thread::spawn(move || handle.block_on(work))
			.join()
			.map_err(|_| io::Error::other("document authority read thread panicked"))?
	}

	async fn read_base(&self, path: &Path) -> io::Result<(Vec<u8>, Vec<u8>)> {
		let uri = url::Url::from_file_path(path)
			.map_err(|()| io::Error::new(io::ErrorKind::InvalidInput, "path has no file URI"))?;
		let cancel = CancellationToken::new();
		let lease = self
			.open(Str::new(uri.as_str()), None, &cancel)
			.await
			.map_err(|error| io::Error::other(error.to_string()))?;
		let revision = lease
			.revision()
			.map_err(|error| io::Error::other(error.to_string()))?;
		let response = self
			.read(
				&lease,
				pb::ReadSelection {
					selection: Some(read_selection::Selection::Whole(pb::WholeDocument {})),
				},
				&cancel,
			)
			.await;
		let closed = self.close(lease, &cancel).await;
		let response = response.map_err(|error| io::Error::other(error.to_string()))?;
		closed.map_err(|error| io::Error::other(error.to_string()))?;
		let bytes = match response.body {
			Some(read_document_response::Body::Content(content)) => content.to_vec(),
			_ => return Err(io::Error::other("document authority omitted the file bytes")),
		};
		let mut encoded = Vec::new();
		revision
			.encode(&mut encoded)
			.map_err(|error| io::Error::other(error.to_string()))?;
		Ok((bytes, encoded))
	}

	pub(crate) fn commit_files_text_blocking(
		&self,
		files: &[(&Path, &[u8], &[u8], &[u8])],
	) -> io::Result<()> {
		let host = self.clone();
		let owned = files
			.iter()
			.map(|(path, previous, next, revision)| {
				(
					(*path).to_path_buf(),
					Bytes::copy_from_slice(previous),
					Bytes::copy_from_slice(next),
					Bytes::copy_from_slice(revision),
				)
			})
			.collect::<Vec<_>>();
		let work = async move { host.commit_files_text(owned).await };
		let handle = tokio::runtime::Handle::try_current().map_err(|_| {
			io::Error::new(io::ErrorKind::Unsupported, "document authority has no runtime")
		})?;
		std::thread::spawn(move || handle.block_on(work))
			.join()
			.map_err(|_| io::Error::other("document authority commit thread panicked"))?
	}

	async fn commit_files_text(&self, files: Vec<(PathBuf, Bytes, Bytes, Bytes)>) -> io::Result<()> {
		if files.is_empty() {
			return Ok(());
		}
		let cancel = CancellationToken::new();
		let mut leases = Vec::with_capacity(files.len());
		let mut operations = Vec::with_capacity(files.len());
		for (path, _previous, next, pinned) in &files {
			if pinned.is_empty() {
				return Err(io::Error::other("ast_edit preview did not pin an authority revision"));
			}
			let revision = pb::Revision::decode(pinned.as_ref())
				.map_err(|error| io::Error::other(error.to_string()))?;
			let uri = url::Url::from_file_path(path)
				.map_err(|()| io::Error::new(io::ErrorKind::InvalidInput, "path has no file URI"))?;
			operations.push(pb::DocumentMutation {
				document:  Some(pb::DocumentTarget {
					target: Some(document_target::Target::Uri(uri.to_string())),
				}),
				operation: Some(pb::document_mutation::Operation::Text(pb::TextMutation {
					base_revision: Some(revision),
					change:        Some(pb::text_mutation::Change::ProposedContent(next.clone())),
					stale_policy:  pb::StalePolicy::RebaseNonOverlapping as i32,
					format_policy: pb::FormatPolicy::Disabled as i32,
				})),
			});
		}
		let transaction_id = file_commit_id();
		let response = self
			.commit_transaction(transaction_id, operations, &cancel)
			.await
			.map_err(|error| io::Error::other(error.to_string()));
		let response = match response {
			Ok(response) => response,
			Err(error) => {
				for lease in leases {
					let _ = self.close(lease, &cancel).await;
				}
				return Err(error);
			},
		};
		let settled = match response.outcome {
			Some(commit_transaction_response::Outcome::Committed(_)) => Ok(()),
			Some(commit_transaction_response::Outcome::Rejected(_)) => {
				Err(io::Error::other("document authority rejected the rewrite"))
			},
			Some(commit_transaction_response::Outcome::PartiallyCommitted(partial)) => {
				match self.rollback_landed_files(&files, &partial, &cancel).await {
					Ok(()) => Err(io::Error::other(
						"document authority rejected the rewrite and rolled back the files that landed",
					)),
					Err(error) => Err(error),
				}
			},
			None => Err(io::Error::other("document authority omitted the commit outcome")),
		};
		for lease in leases {
			if let Err(error) = self.close(lease, &cancel).await
				&& settled.is_ok()
			{
				return Err(io::Error::other(error.to_string()));
			}
		}
		settled
	}

	async fn rollback_landed_files(
		&self,
		files: &[(PathBuf, Bytes, Bytes, Bytes)],
		partial: &pb::TransactionPartiallyCommitted,
		cancel: &CancellationToken,
	) -> io::Result<()> {
		let mut operations = Vec::new();
		for operation in partial.committed_operations.iter().rev() {
			let Some((_, previous, ..)) = files.get(operation.operation_index as usize) else {
				return Err(io::Error::other(
					"partial transaction named an unknown file; rollback could not be planned",
				));
			};
			let head = operation
				.head
				.as_ref()
				.ok_or_else(|| io::Error::other("landed write omitted its head"))?;
			let revision = head
				.revision
				.clone()
				.ok_or_else(|| io::Error::other("landed write omitted its revision"))?;
			let uri = head
				.document
				.as_ref()
				.ok_or_else(|| io::Error::other("landed write omitted its URI"))?
				.uri
				.clone();
			operations.push(pb::DocumentMutation {
				document:  Some(pb::DocumentTarget { target: Some(document_target::Target::Uri(uri)) }),
				operation: Some(pb::document_mutation::Operation::Text(pb::TextMutation {
					base_revision: Some(revision),
					change:        Some(pb::text_mutation::Change::ProposedContent(previous.clone())),
					stale_policy:  pb::StalePolicy::Fail as i32,
					format_policy: pb::FormatPolicy::Disabled as i32,
				})),
			});
		}
		if operations.is_empty() {
			return Ok(());
		}
		let response = self
			.commit_transaction(file_commit_id(), operations, cancel)
			.await
			.map_err(|error| io::Error::other(error.to_string()))?;
		match response.outcome {
			Some(commit_transaction_response::Outcome::Committed(_)) => Ok(()),
			_ => Err(io::Error::other(
				"document authority partially committed a rewrite and the rollback failed",
			)),
		}
	}

	/// Commits one text mutation against the lease's pinned base revision.
	///
	/// The lease advances only after a committed operation; rejected and partial
	/// outcomes retain the old pin so callers cannot accidentally write from an
	/// unobserved head.
	pub async fn commit(
		&self,
		lease: &mut DocumentLease,
		transaction_id: Bytes,
		mut mutation: pb::TextMutation,
		cancel: &CancellationToken,
	) -> Result<pb::CommitTransactionResponse, DocumentError> {
		self.ensure_owned(lease)?;
		self.admit_document(lease.head())?;
		mutation.base_revision = Some(lease.revision()?);
		let body = self
			.request(
				client_frame::Body::CommitTransaction(pb::CommitTransactionRequest {
					transaction_id,
					operations: vec![pb::DocumentMutation {
						document:  Some(lease_target(lease)),
						operation: Some(pb::document_mutation::Operation::Text(mutation)),
					}],
				}),
				cancel,
			)
			.await?;
		let server_frame::Body::TransactionResult(response) = body else {
			return Err(unexpected("CommitTransactionResponse"));
		};
		record_transaction_conflict(&response);
		if let Some(commit_transaction_response::Outcome::Committed(committed)) = &response.outcome {
			let Some(head) = (committed.operations.len() == 1)
				.then(|| committed.operations[0].head.clone())
				.flatten()
			else {
				return Err(unexpected("one committed operation head"));
			};
			if head.revision.is_none() {
				return Err(unexpected("committed operation revision"));
			}
			lease.head = head;
		}
		Ok(response)
	}

	/// Commits several already revision-bound mutations as one document-server
	/// transaction. Operations are sent in declared order against the server's
	/// transaction-local overlay.
	pub async fn commit_transaction(
		&self,
		transaction_id: Bytes,
		operations: Vec<pb::DocumentMutation>,
		cancel: &CancellationToken,
	) -> Result<pb::CommitTransactionResponse, DocumentError> {
		self
			.commit_transaction_request(
				pb::CommitTransactionRequest { transaction_id, operations },
				cancel,
			)
			.await
	}

	/// Forwards one canonical document transaction request.
	pub(crate) async fn commit_transaction_request(
		&self,
		request: pb::CommitTransactionRequest,
		cancel: &CancellationToken,
	) -> Result<pb::CommitTransactionResponse, DocumentError> {
		for operation in &request.operations {
			self.admit_mutation(operation)?;
			if let Some(uri) = moved_uri(operation) {
				self.admit_move_uri(uri, false)?;
			}
		}
		let body = self
			.request(client_frame::Body::CommitTransaction(request), cancel)
			.await?;
		let server_frame::Body::TransactionResult(response) = body else {
			return Err(unexpected("CommitTransactionResponse"));
		};
		record_transaction_conflict(&response);
		Ok(response)
	}

	/// Resolves an existing path to its host-canonical file URI.
	pub async fn canonicalize(
		&self,
		request: pb::CanonicalizePathRequest,
		cancel: &CancellationToken,
	) -> Result<pb::CanonicalizePathResponse, DocumentError> {
		let body = self
			.request(client_frame::Body::CanonicalizePath(request), cancel)
			.await?;
		let server_frame::Body::PathCanonicalized(response) = body else {
			return Err(unexpected("CanonicalizePathResponse"));
		};
		Ok(response)
	}

	/// Reads stat or lstat metadata through the document authority.
	pub async fn stat(
		&self,
		request: pb::StatPathRequest,
		cancel: &CancellationToken,
	) -> Result<pb::StatPathResponse, DocumentError> {
		let body = self
			.request(client_frame::Body::StatPath(request), cancel)
			.await?;
		let server_frame::Body::PathStat(response) = body else {
			return Err(unexpected("StatPathResponse"));
		};
		Ok(response)
	}

	/// Enumerates one directory through the document authority.
	pub async fn list_directory(
		&self,
		request: pb::ListDirectoryRequest,
		cancel: &CancellationToken,
	) -> Result<pb::ListDirectoryResponse, DocumentError> {
		let body = self
			.request(client_frame::Body::ListDirectory(request), cancel)
			.await?;
		let server_frame::Body::DirectoryListed(response) = body else {
			return Err(unexpected("ListDirectoryResponse"));
		};
		Ok(response)
	}

	/// Creates a directory through the document authority.
	pub async fn create_directory(
		&self,
		request: pb::CreateDirectoryRequest,
		cancel: &CancellationToken,
	) -> Result<pb::CreateDirectoryResponse, DocumentError> {
		self.admit_uri(&request.uri)?;
		let body = self
			.request(client_frame::Body::CreateDirectory(request), cancel)
			.await?;
		let server_frame::Body::DirectoryCreated(response) = body else {
			return Err(unexpected("CreateDirectoryResponse"));
		};
		Ok(response)
	}

	/// Removes a path under the authority's active-document revision checks.
	pub async fn remove(
		&self,
		request: pb::RemovePathRequest,
		cancel: &CancellationToken,
	) -> Result<pb::RemovePathResponse, DocumentError> {
		self.admit_uri_removal(&request.uri)?;
		let body = self
			.request(client_frame::Body::RemovePath(request), cancel)
			.await?;
		let server_frame::Body::PathRemoved(response) = body else {
			return Err(unexpected("RemovePathResponse"));
		};
		Ok(response)
	}

	/// Renames a path under exact source and destination revision checks.
	pub async fn rename(
		&self,
		request: pb::RenamePathRequest,
		cancel: &CancellationToken,
	) -> Result<pb::RenamePathResponse, DocumentError> {
		self.admit_uri_removal(&request.source_uri)?;
		self.admit_uri(&request.destination_uri)?;
		self.admit_move_uri(&request.source_uri, false)?;
		let body = self
			.request(client_frame::Body::RenamePath(request), cancel)
			.await?;
		let server_frame::Body::PathRenamed(response) = body else {
			return Err(unexpected("RenamePathResponse"));
		};
		Ok(response)
	}

	/// Copies a regular file or symbolic link without bypassing the authority.
	pub async fn copy(
		&self,
		request: pb::CopyPathRequest,
		cancel: &CancellationToken,
	) -> Result<pb::CopyPathResponse, DocumentError> {
		self.admit_uri(&request.destination_uri)?;
		let body = self
			.request(client_frame::Body::CopyPath(request), cancel)
			.await?;
		let server_frame::Body::PathCopied(response) = body else {
			return Err(unexpected("CopyPathResponse"));
		};
		Ok(response)
	}

	/// Reads a symbolic-link target without dereferencing the final entry.
	pub async fn read_link(
		&self,
		request: pb::ReadLinkRequest,
		cancel: &CancellationToken,
	) -> Result<pb::ReadLinkResponse, DocumentError> {
		let body = self
			.request(client_frame::Body::ReadLink(request), cancel)
			.await?;
		let server_frame::Body::LinkRead(response) = body else {
			return Err(unexpected("ReadLinkResponse"));
		};
		Ok(response)
	}

	/// Creates a symbolic link through the document authority.
	pub async fn create_symlink(
		&self,
		request: pb::CreateSymlinkRequest,
		cancel: &CancellationToken,
	) -> Result<pb::CreateSymlinkResponse, DocumentError> {
		self.admit_uri(&request.link_uri)?;
		let body = self
			.request(client_frame::Body::CreateSymlink(request), cancel)
			.await?;
		let server_frame::Body::SymlinkCreated(response) = body else {
			return Err(unexpected("CreateSymlinkResponse"));
		};
		Ok(response)
	}

	/// Creates a hard link through the document authority.
	pub async fn create_hard_link(
		&self,
		request: pb::CreateHardLinkRequest,
		cancel: &CancellationToken,
	) -> Result<pb::CreateHardLinkResponse, DocumentError> {
		self.admit_uri(&request.link_uri)?;
		// A second name for a file outside the boundary would be inside it.
		if let Some(boundary) = self.write_boundary() {
			boundary.admit_uri(&request.source_uri)?;
		}
		self.admit_move_uri(&request.source_uri, true)?;
		let body = self
			.request(client_frame::Body::CreateHardLink(request), cancel)
			.await?;
		let server_frame::Body::HardLinkCreated(response) = body else {
			return Err(unexpected("CreateHardLinkResponse"));
		};
		Ok(response)
	}

	/// Applies a portable permission transition under revision checks.
	pub async fn set_permissions(
		&self,
		request: pb::SetPermissionsRequest,
		cancel: &CancellationToken,
	) -> Result<pb::SetPermissionsResponse, DocumentError> {
		self.admit_uri(&request.uri)?;
		let body = self
			.request(client_frame::Body::SetPermissions(request), cancel)
			.await?;
		let server_frame::Body::PermissionsSet(response) = body else {
			return Err(unexpected("SetPermissionsResponse"));
		};
		Ok(response)
	}

	/// Launches a DAP session and returns lifecycle/output events emitted before
	/// the launch response.
	pub async fn dap_launch(
		&self,
		request: pb::DapLaunchRequest,
		cancel: &CancellationToken,
	) -> Result<(pb::DapSessionResponse, Vec<DapRegistryEvent>), DocumentError> {
		let (body, connection) = self
			.request_with_connection(client_frame::Body::DapLaunch(request), cancel)
			.await?;
		let server_frame::Body::DapSession(response) = body else {
			return Err(unexpected("DAP session response"));
		};
		let events = self.take_dap_events(&connection, response.session.as_ref())?;
		Ok((response, events))
	}

	/// Attaches a DAP session and returns lifecycle/output events emitted before
	/// the attach response.
	pub async fn dap_attach(
		&self,
		request: pb::DapAttachRequest,
		cancel: &CancellationToken,
	) -> Result<(pb::DapSessionResponse, Vec<DapRegistryEvent>), DocumentError> {
		let (body, connection) = self
			.request_with_connection(client_frame::Body::DapAttach(request), cancel)
			.await?;
		let server_frame::Body::DapSession(response) = body else {
			return Err(unexpected("DAP session response"));
		};
		let events = self.take_dap_events(&connection, response.session.as_ref())?;
		Ok((response, events))
	}

	/// Executes one revision-fenced DAP action and returns the ordered events
	/// emitted before its terminal response.
	pub async fn dap_action(
		&self,
		request: pb::DapActionRequest,
		cancel: &CancellationToken,
	) -> Result<(pb::DapActionResponse, Vec<DapRegistryEvent>), DocumentError> {
		let (body, connection) = self
			.request_with_connection(client_frame::Body::DapAction(request), cancel)
			.await?;
		let server_frame::Body::DapAction(response) = body else {
			return Err(unexpected("DAP action response"));
		};
		let events = self.take_dap_events(&connection, response.session.as_ref())?;
		Ok((response, events))
	}

	fn take_dap_events(
		&self,
		connection: &ConnState,
		session: Option<&pb::DapSessionRef>,
	) -> Result<Vec<DapRegistryEvent>, DocumentError> {
		let session = session.ok_or_else(|| unexpected("DAP response session identity"))?;
		if session.session_id.is_empty() {
			return Err(unexpected("non-empty DAP response session identity"));
		}
		let connection_state = self.inner.connection.read();
		if !connection_state
			.current
			.as_deref()
			.is_some_and(|current| std::ptr::eq(current, connection))
		{
			return Err(DocumentError::Disconnected);
		}
		Ok(connection
			.pending_dap_events
			.lock()
			.remove(&session.session_id)
			.unwrap_or_default())
	}

	/// Returns the authority-resolved LSP bindings for a document.
	pub async fn get_lsp_bindings(
		&self,
		request: pb::GetLspBindingsRequest,
		cancel: &CancellationToken,
	) -> Result<pb::GetLspBindingsResponse, DocumentError> {
		let body = self
			.request(client_frame::Body::GetLspBindings(request), cancel)
			.await?;
		let server_frame::Body::LspBindings(response) = body else {
			return Err(unexpected("GetLspBindingsResponse"));
		};
		Ok(response)
	}

	/// Returns the native language-server roster and lifecycle stages.
	pub async fn lsp_status(
		&self,
		request: pb::LspStatusRequest,
		cancel: &CancellationToken,
	) -> Result<pb::LspStatusResponse, DocumentError> {
		let body = self
			.request(client_frame::Body::LspStatus(request), cancel)
			.await?;
		let server_frame::Body::LspStatus(response) = body else {
			return Err(unexpected("LspStatusResponse"));
		};
		Ok(response)
	}

	/// Forwards an arbitrary non-lifecycle LSP request through the authority.
	pub async fn lsp_request(
		&self,
		mut request: pb::LspRequest,
		cancel: &CancellationToken,
	) -> Result<pb::LspResponse, DocumentError> {
		// The daemon scopes the request by this field; an explicit scope wins,
		// otherwise the invocation's own write scope rides along.
		if request.write_scope.is_none() {
			request.write_scope = self.lsp_write_scope();
		}
		let body = self
			.request(client_frame::Body::LspRequest(request), cancel)
			.await?;
		let server_frame::Body::LspResponse(response) = body else {
			return Err(unexpected("LspResponse"));
		};
		Ok(response)
	}

	/// Enqueues a non-lifecycle LSP notification on the selected server lane.
	pub async fn lsp_notification(
		&self,
		mut request: pb::LspNotificationRequest,
		cancel: &CancellationToken,
	) -> Result<pb::LspNotificationResponse, DocumentError> {
		// The daemon scopes the notification by this field; an explicit scope
		// wins, otherwise the invocation's own write scope rides along.
		if request.write_scope.is_none() {
			request.write_scope = self.lsp_write_scope();
		}
		let body = self
			.request(client_frame::Body::LspNotification(request), cancel)
			.await?;
		let server_frame::Body::LspNotificationAccepted(response) = body else {
			return Err(unexpected("LspNotificationResponse"));
		};
		Ok(response)
	}

	/// Atomically acquires or dry-runs an exclusive workspace path reservation.
	pub async fn acquire_workspace_lease(
		&self,
		request: pb::AcquireWorkspaceLeaseRequest,
		cancel: &CancellationToken,
	) -> Result<(Option<WorkspaceLease>, pb::AcquireWorkspaceLeaseResponse), DocumentError> {
		let body = self
			.request(client_frame::Body::AcquireWorkspaceLease(request), cancel)
			.await?;
		let server_frame::Body::WorkspaceLeaseAcquired(response) = body else {
			return Err(unexpected("AcquireWorkspaceLeaseResponse"));
		};
		if response
			.workspace_lease_id
			.as_ref()
			.is_some_and(|lease_id| lease_id.len() != 16)
		{
			return Err(unexpected("16-byte workspace lease id"));
		}
		let lease = response
			.workspace_lease_id
			.as_ref()
			.map(|lease_id| WorkspaceLease {
				lease_id: lease_id.clone(),
				host:     Arc::clone(&self.inner),
				released: false,
			});
		Ok((lease, response))
	}

	/// Explicitly releases an exclusive workspace reservation.
	pub async fn release_workspace_lease(
		&self,
		mut lease: WorkspaceLease,
		cancel: &CancellationToken,
	) -> Result<pb::ReleaseWorkspaceLeaseResponse, DocumentError> {
		if !Arc::ptr_eq(&self.inner, &lease.host) {
			return Err(unexpected("connection-owned workspace lease"));
		}
		let body = self
			.request(
				client_frame::Body::ReleaseWorkspaceLease(pb::ReleaseWorkspaceLeaseRequest {
					workspace_lease_id: lease.lease_id.clone(),
				}),
				cancel,
			)
			.await?;
		let server_frame::Body::WorkspaceLeaseReleased(response) = body else {
			return Err(unexpected("ReleaseWorkspaceLeaseResponse"));
		};
		lease.released = true;
		Ok(response)
	}

	/// Releases a connection-owned document lease.
	pub async fn close(
		&self,
		mut lease: DocumentLease,
		cancel: &CancellationToken,
	) -> Result<(), DocumentError> {
		let request = pb::CloseDocumentRequest { lease_id: lease.lease_id.clone() };
		self.close_request(&mut lease, request, cancel).await?;
		Ok(())
	}

	/// Forwards one canonical close request for a connection-owned lease.
	pub(crate) async fn close_request(
		&self,
		lease: &mut DocumentLease,
		request: pb::CloseDocumentRequest,
		cancel: &CancellationToken,
	) -> Result<pb::CloseDocumentResponse, DocumentError> {
		self.ensure_owned(lease)?;
		if request.lease_id != lease.lease_id {
			return Err(unexpected("connection-owned CloseDocumentRequest.lease_id"));
		}
		let body = self
			.request(client_frame::Body::CloseDocument(request), cancel)
			.await?;
		match body {
			server_frame::Body::DocumentClosed(response) => {
				lease.released = true;
				Ok(response)
			},
			_ => Err(unexpected("CloseDocumentResponse")),
		}
	}

	fn ensure_request_lease(
		&self,
		lease: &DocumentLease,
		target: Option<&pb::DocumentTarget>,
	) -> Result<(), DocumentError> {
		self.ensure_owned(lease)?;
		let lease_target = matches!(
			target.and_then(|target| target.target.as_ref()),
			Some(omp_proto::document::v1::document_target::Target::LeaseId(id)) if id == lease.id()
		);
		if !lease_target {
			return Err(unexpected("connection-owned document lease"));
		}
		Ok(())
	}

	fn ensure_owned(&self, lease: &DocumentLease) -> Result<(), DocumentError> {
		if Arc::ptr_eq(&self.inner, &lease.host) {
			Ok(())
		} else {
			Err(DocumentError::MalformedResponse(MalformedReason::LeaseOtherConnection))
		}
	}

	async fn request(
		&self,
		body: client_frame::Body,
		cancel: &CancellationToken,
	) -> Result<server_frame::Body, DocumentError> {
		self
			.request_with_connection(body, cancel)
			.await
			.map(|(body, _)| body)
	}

	async fn request_with_connection(
		&self,
		body: client_frame::Body,
		cancel: &CancellationToken,
	) -> Result<(server_frame::Body, Arc<ConnState>), DocumentError> {
		let mut body = Some(body);
		let (connection, request_id, response_rx) = loop {
			let connection = self.connection_for_request(cancel).await?;
			let state = self.inner.connection.read();
			if !state
				.current
				.as_ref()
				.is_some_and(|current| Arc::ptr_eq(current, &connection))
			{
				continue;
			}
			let request_id = self.inner.next_request.fetch_add(1, Ordering::Relaxed);
			if request_id == 0 {
				return Err(DocumentError::Disconnected);
			}
			let (response_tx, response_rx) = flume::bounded(1);
			connection.pending.lock().insert(request_id, response_tx);
			if connection
				.writer
				.try_send(pb::ClientFrame { request_id, body: body.take() })
				.is_err()
			{
				connection.pending.lock().remove(&request_id);
				drop(state);
				Inner::disconnect_generation(&self.inner, connection.generation);
				return Err(DocumentError::Disconnected);
			}
			drop(state);
			break (connection, request_id, response_rx);
		};
		let mut pending = PendingRequest {
			inner: Arc::clone(&self.inner),
			connection: Arc::clone(&connection),
			request_id,
			armed: true,
		};
		let frame = tokio::select! {
			biased;
			() = cancel.cancelled() => return Err(DocumentError::Cancelled),
			result = response_rx.recv_async() => {
				result.map_err(|_| DocumentError::Disconnected)?
					.map_err(|()| DocumentError::Disconnected)?
			},
		};
		pending.armed = false;
		let body = match frame.body {
			Some(server_frame::Body::Error(error)) => {
				return Err(DocumentError::Protocol {
					code:    error.code,
					message: Str::from(error.message),
				});
			},
			Some(body) => body,
			None => return Err(unexpected("non-empty server frame")),
		};
		Ok((body, connection))
	}

	async fn connection_for_request(
		&self,
		cancel: &CancellationToken,
	) -> Result<Arc<ConnState>, DocumentError> {
		loop {
			let reconnect = {
				let state = self.inner.connection.read();
				if let Some(connection) = &state.current {
					return Ok(Arc::clone(connection));
				}
				if state.terminal {
					return Err(DocumentError::Disconnected);
				}
				state.reconnect.clone()
			};
			let Some(reconnect) = reconnect else {
				return Err(DocumentError::Disconnected);
			};
			tokio::select! {
				biased;
				() = cancel.cancelled() => return Err(DocumentError::Cancelled),
				() = reconnect.complete.cancelled() => {},
			}
		}
	}
}

impl Drop for Inner {
	fn drop(&mut self) {
		self.shutdown.cancel();
		let connection = self.connection.write().current.take();
		if let Some(connection) = connection {
			connection.shutdown.cancel();
		}
	}
}

#[must_use]
struct PendingRequest {
	inner:      Arc<Inner>,
	connection: Arc<ConnState>,
	request_id: u64,
	armed:      bool,
}

impl Drop for PendingRequest {
	fn drop(&mut self) {
		if !self.armed
			|| self
				.connection
				.pending
				.lock()
				.remove(&self.request_id)
				.is_none()
		{
			return;
		}
		let Some(connection) = self.inner.current_connection() else {
			return;
		};
		let _ = connection.writer.try_send(pb::ClientFrame {
			request_id: 0,
			body:       Some(client_frame::Body::Cancel(pb::CancelRequest {
				target_request_id: self.request_id,
			})),
		});
	}
}
impl Inner {
	fn observe_lsp_event(&self, event: &pb::LspEvent) {
		if event.method != "textDocument/publishDiagnostics" {
			return;
		}
		let Some(document) = event
			.document
			.as_ref()
			.filter(|document| !document.id.is_empty())
		else {
			return;
		};
		let Some(revision) = event.revision.as_ref() else {
			return;
		};
		let ready = self
			.late_diagnostics
			.lock()
			.get(&document.id)
			.is_some_and(|pending| &pending.revision == revision);
		if ready {
			self.publish_late_diagnostics(event.clone());
		} else if self.late_inflight.lock().contains(&document.id)
			|| self
				.late_inflight_uris
				.lock()
				.contains(document.uri.as_str())
		{
			self
				.recent_diagnostics
				.lock()
				.insert(document.id.clone(), event.clone());
		}
	}

	fn publish_late_diagnostics(&self, event: pb::LspEvent) {
		let Some(document) = event.document.as_ref() else {
			return;
		};
		let path = {
			let pending = self.late_diagnostics.lock();
			let Some(pending) = pending.get(&document.id) else {
				return;
			};
			if event.revision.as_ref() != Some(&pending.revision) {
				return;
			}
			pending.path.clone()
		};
		let Ok((_, _, diagnostics)) = parse_push(&event.params_json, "lsp") else {
			return;
		};
		let display_path = display_document_path(&document.uri, self.hello.root_uri.as_str());
		let mut file = late_diagnostics_file(path, display_path, diagnostics);
		{
			let mut pending = self.late_diagnostics.lock();
			let Some(pending) = pending.get_mut(&document.id) else {
				return;
			};
			if event.revision.as_ref() != Some(&pending.revision) {
				return;
			}
			file
				.messages
				.retain(|message| pending.delivered.insert(message.clone()));
		}
		file.recount();
		if file.messages.is_empty() {
			return;
		}
		let sink = self
			.late_sink
			.read()
			.as_ref()
			.map(|(_, sink)| Arc::clone(sink));
		if let Some(sink) = sink {
			sink(omp_session::late_diagnostics::LateDiagnostics { files: vec![file] });
		}
	}

	fn current_connection(&self) -> Option<Arc<ConnState>> {
		self.connection.read().current.clone()
	}

	fn disconnect_generation(inner: &Arc<Self>, generation: u64) {
		let (connection, reconnect) = {
			let mut state = inner.connection.write();
			let Some(current) = state.current.as_ref() else {
				return;
			};
			if current.generation != generation {
				return;
			}
			let connection = state
				.current
				.take()
				.expect("matched current document connection");
			if inner.endpoint.is_some() {
				let reconnect = Arc::new(ReconnectAttempt { complete: CancellationToken::new() });
				state.reconnect = Some(Arc::clone(&reconnect));
				(connection, Some(reconnect))
			} else {
				state.terminal = true;
				(connection, None)
			}
		};
		drain_connection(&connection);
		if let Some(reconnect) = reconnect {
			spawn_reconnect(Arc::downgrade(inner), reconnect);
		}
	}
}

async fn negotiate<S>(
	stream: S,
) -> Result<(DocumentHello, io::ReadHalf<S>, io::WriteHalf<S>, BytesMut, BytesMut), DocumentError>
where
	S: AsyncRead + AsyncWrite + Unpin,
{
	let config = FrameConfig::default();
	let (mut reader, mut writer) = io::split(stream);
	let mut write_scratch = BytesMut::new();
	wire::write_client_frame(
		&mut writer,
		&pb::ClientFrame {
			request_id: 0,
			body:       Some(client_frame::Body::Hello(pb::ClientHello {
				protocol_major: PROTOCOL_MAJOR,
				protocol_minor: PROTOCOL_MINOR,
				client_id:      Bytes::new(),
			})),
		},
		config,
		&mut write_scratch,
	)
	.await?;

	let mut read_scratch = BytesMut::new();
	let hello_frame = wire::read_server_frame(&mut reader, config, &mut read_scratch)
		.await?
		.ok_or(DocumentError::Disconnected)?;
	let hello = match hello_frame.body {
		Some(server_frame::Body::Hello(hello)) if hello_frame.request_id == 0 => hello,
		Some(server_frame::Body::Error(error)) => {
			return Err(DocumentError::Protocol {
				code:    error.code,
				message: Str::from(error.message),
			});
		},
		_ => {
			return Err(DocumentError::MalformedResponse(MalformedReason::ExpectedServerHello));
		},
	};
	if hello.protocol_major != PROTOCOL_MAJOR || hello.protocol_minor > PROTOCOL_MINOR {
		return Err(DocumentError::MalformedResponse(MalformedReason::UnsupportedProtocolVersion));
	}
	Ok((
		DocumentHello {
			protocol_major:  hello.protocol_major,
			protocol_minor:  hello.protocol_minor,
			workspace_id:    hello.workspace_id,
			root_uri:        Str::from(hello.root_uri),
			server_epoch:    hello.server_epoch,
			server_build:    Str::from(hello.server_build),
			workspace_trust: ServedWorkspaceTrust::from_wire(hello.workspace_trust),
		},
		reader,
		writer,
		read_scratch,
		write_scratch,
	))
}

fn install_connection<S>(
	inner: &Arc<Inner>,
	mut reader: io::ReadHalf<S>,
	mut writer: io::WriteHalf<S>,
	mut read_scratch: BytesMut,
	write_scratch: BytesMut,
	expected_reconnect: Option<&Arc<ReconnectAttempt>>,
) -> bool
where
	S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
	let (write_tx, write_rx) = flume::unbounded();
	let (lsp_event_sender, lsp_event_receiver) = terminal_event_channel();
	let (connection, completed_reconnect) = {
		let mut state = inner.connection.write();
		match expected_reconnect {
			Some(expected)
				if !state
					.reconnect
					.as_ref()
					.is_some_and(|current| Arc::ptr_eq(current, expected)) =>
			{
				return false;
			},
			None if state.current.is_some() => return false,
			_ => {},
		}
		let generation = state.next_generation;
		state.next_generation = state.next_generation.wrapping_add(1);
		let connection = Arc::new(ConnState {
			generation,
			writer: write_tx,
			pending: Mutex::new(HashMap::new()),
			document_events: Mutex::new(HashMap::new()),
			pending_document_events: Mutex::new(HashMap::new()),
			pending_dap_events: Mutex::new(HashMap::new()),
			document_event_sequences: Mutex::new(HashMap::new()),
			lsp_event_sender,
			lsp_events: Mutex::new(Some(LspEvents { receiver: lsp_event_receiver })),
			shutdown: CancellationToken::new(),
		});
		state.current = Some(Arc::clone(&connection));
		state.terminal = false;
		let completed_reconnect = state.reconnect.take();
		(connection, completed_reconnect)
	};

	let writer_connection = Arc::clone(&connection);
	let writer_inner = Arc::downgrade(inner);
	tokio::spawn(async move {
		let mut scratch = write_scratch;
		loop {
			let frame = tokio::select! {
				() = writer_connection.shutdown.cancelled() => break,
				result = write_rx.recv_async() => match result {
					Ok(frame) => frame,
					Err(_) => break,
				},
			};
			if wire::write_client_frame(&mut writer, &frame, FrameConfig::default(), &mut scratch)
				.await
				.is_err()
			{
				break;
			}
		}
		if let Some(inner) = writer_inner.upgrade() {
			Inner::disconnect_generation(&inner, writer_connection.generation);
		}
	});

	let reader_connection = Arc::clone(&connection);
	let reader_inner = Arc::downgrade(inner);
	tokio::spawn(async move {
		loop {
			let frame = tokio::select! {
				() = reader_connection.shutdown.cancelled() => break,
				result = wire::read_server_frame(
					&mut reader,
					FrameConfig::default(),
					&mut read_scratch,
				) => {
					match result {
						Ok(Some(frame)) => frame,
						Ok(None) | Err(_) => break,
					}
				},
			};
			if frame.request_id == 0 {
				if let Some(body) = frame.body {
					let Some(inner) = reader_inner.upgrade() else {
						break;
					};
					dispatch_event_frame(
						body,
						&reader_connection.document_events,
						&reader_connection.pending_document_events,
						&reader_connection.document_event_sequences,
						&reader_connection.pending_dap_events,
						&reader_connection.lsp_event_sender,
						&inner,
					);
				}
				continue;
			}
			let waiter = reader_connection.pending.lock().remove(&frame.request_id);
			if let Some(waiter) = waiter {
				let _ = waiter.send(Ok(frame));
			}
		}
		if let Some(inner) = reader_inner.upgrade() {
			Inner::disconnect_generation(&inner, reader_connection.generation);
		}
	});

	if let Some(reconnect) = completed_reconnect {
		reconnect.complete.cancel();
	}
	true
}

fn drain_connection(connection: &ConnState) {
	connection.shutdown.cancel();
	drop(mem::take(&mut *connection.pending.lock()));
	let closed = closed_stream_error(pb::EventStreamKind::Document);
	let document_events = mem::take(&mut *connection.document_events.lock());
	for (_, sender) in document_events.into_values() {
		let _ = sender.send(Err(closed.clone()));
	}
	connection.pending_document_events.lock().clear();
	connection.pending_dap_events.lock().clear();
	connection.document_event_sequences.lock().clear();
	let _ = connection
		.lsp_event_sender
		.send(Err(closed_stream_error(pb::EventStreamKind::LspRegistry)));
}

#[derive(Clone, Copy)]
enum RedialFailure {
	Rehostable,
	Other,
}

fn spawn_reconnect(inner: Weak<Inner>, reconnect: Arc<ReconnectAttempt>) {
	tokio::spawn(async move {
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			let Some(host) = inner.upgrade() else {
				return;
			};
			let Some(endpoint) = host.endpoint.clone() else {
				return;
			};
			let shutdown = host.shutdown.clone();
			drop(host);
			let result = tokio::select! {
				biased;
				() = shutdown.cancelled() => return,
				result = time::timeout_at(
					deadline,
					reconnect_endpoint(&inner, &endpoint, &reconnect),
				) => result,
			};
			match result {
				Ok(Ok(true)) => return,
				Ok(Ok(false)) => return,
				Ok(Err(RedialFailure::Rehostable)) => {
					let callback = inner.upgrade().and_then(|host| host.rehost.read().clone());
					if let Some(callback) = callback {
						let completed = tokio::select! {
							biased;
							() = shutdown.cancelled() => return,
							result = time::timeout_at(deadline, callback()) => result.is_ok(),
						};
						if !completed {
							break;
						}
					}
				},
				Ok(Err(RedialFailure::Other)) => {},
				Err(_) => break,
			}
			if Instant::now() >= deadline {
				break;
			}
			tokio::select! {
				biased;
				() = shutdown.cancelled() => return,
				() = time::sleep(Duration::from_millis(100)) => {},
			}
		}

		if let Some(host) = inner.upgrade() {
			let completed = {
				let mut state = host.connection.write();
				if !state
					.reconnect
					.as_ref()
					.is_some_and(|current| Arc::ptr_eq(current, &reconnect))
				{
					return;
				}
				state.terminal = true;
				state.reconnect.take()
			};
			if let Some(completed) = completed {
				completed.complete.cancel();
			}
		}
	});
}

#[cfg(unix)]
async fn reconnect_endpoint(
	inner: &Weak<Inner>,
	endpoint: &DocumentEndpoint,
	reconnect: &Arc<ReconnectAttempt>,
) -> Result<bool, RedialFailure> {
	let DocumentEndpoint::Unix(path) = endpoint;
	let stream = UnixStream::connect(path)
		.await
		.map_err(|error| match error.kind() {
			std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
				RedialFailure::Rehostable
			},
			_ => RedialFailure::Other,
		})?;
	let negotiated = negotiate(stream).await.map_err(|_| RedialFailure::Other)?;
	let Some(inner) = inner.upgrade() else {
		return Ok(false);
	};
	Ok(install_connection(
		&inner,
		negotiated.1,
		negotiated.2,
		negotiated.3,
		negotiated.4,
		Some(reconnect),
	))
}

#[cfg(windows)]
async fn reconnect_endpoint(
	inner: &Weak<Inner>,
	endpoint: &DocumentEndpoint,
	reconnect: &Arc<ReconnectAttempt>,
) -> Result<bool, RedialFailure> {
	let DocumentEndpoint::WindowsPipe(path) = endpoint;
	let stream =
		crate::docserver::windows::connect_owner_pipe(path).map_err(|error| match error.kind() {
			std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
				RedialFailure::Rehostable
			},
			_ => RedialFailure::Other,
		})?;
	let negotiated = negotiate(stream).await.map_err(|_| RedialFailure::Other)?;
	let Some(inner) = inner.upgrade() else {
		return Ok(false);
	};
	Ok(install_connection(
		&inner,
		negotiated.1,
		negotiated.2,
		negotiated.3,
		negotiated.4,
		Some(reconnect),
	))
}
fn record_transaction_conflict(response: &pb::CommitTransactionResponse) {
	match &response.outcome {
		Some(commit_transaction_response::Outcome::Rejected(rejected)) => {
			tracing::warn!(
				reason = rejected.reason,
				conflicts = rejected.conflicts.len(),
				"document transaction rejected",
			);
		},
		Some(commit_transaction_response::Outcome::PartiallyCommitted(partial)) => {
			tracing::warn!(
				reason = partial.reason,
				committed_operations = partial.committed_operations.len(),
				failed_operation_index = partial.failed_operation_index,
				"document transaction partially committed",
			);
		},
		Some(commit_transaction_response::Outcome::Committed(_)) | None => {},
	}
}

fn ensure_requested_head(
	head: Option<&pb::DocumentHead>,
	requested_revision: Option<&pb::Revision>,
) -> Result<(), DocumentError> {
	let revision = head
		.and_then(|head| head.revision.as_ref())
		.ok_or_else(|| unexpected("revision-pinned response head"))?;
	if requested_revision.is_some_and(|requested| requested != revision) {
		return Err(DocumentError::MalformedResponse(MalformedReason::RevisionMismatch));
	}
	Ok(())
}

/// The document a move names by path. Whoever moves a leased one asks
/// [`DocumentHost::admit_move_uri`] itself.
fn moved_uri(mutation: &pb::DocumentMutation) -> Option<&str> {
	use pb::document_mutation::Operation;

	let (Some(Operation::Move(_) | Operation::MoveWithContent(_)), Some(document)) =
		(&mutation.operation, &mutation.document)
	else {
		return None;
	};
	match &document.target {
		Some(document_target::Target::Uri(uri)) => Some(uri),
		_ => None,
	}
}

pub(crate) fn lease_target(lease: &DocumentLease) -> pb::DocumentTarget {
	pb::DocumentTarget { target: Some(document_target::Target::LeaseId(lease.lease_id.clone())) }
}
fn absolute_document_path(uri: &str) -> Str {
	url::Url::parse(uri)
		.ok()
		.and_then(|url| url.to_file_path().ok())
		.and_then(|path| path.to_str().map(Str::new))
		.unwrap_or_else(|| Str::new(uri))
}

fn display_document_path(uri: &str, root_uri: &str) -> Str {
	let Some(path) = url::Url::parse(uri)
		.ok()
		.and_then(|url| url.to_file_path().ok())
	else {
		return Str::new(uri);
	};
	let root = url::Url::parse(root_uri)
		.ok()
		.and_then(|url| url.to_file_path().ok());
	let display = root
		.as_deref()
		.and_then(|root| path.strip_prefix(root).ok())
		.unwrap_or(path.as_path());
	display
		.to_str()
		.map(Str::new)
		.unwrap_or_else(|| Str::new(uri))
}

fn late_diagnostics_file(
	path: Str,
	display_path: Str,
	diagnostics: Vec<Diagnostic>,
) -> omp_session::late_diagnostics::LateDiagnosticsFile {
	let mut counts = [0usize; 4];
	let mut messages = Vec::with_capacity(diagnostics.len());
	for diagnostic in diagnostics {
		let rank = match diagnostic.severity {
			Severity::Error => 0,
			Severity::Warning => 1,
			Severity::Information => 2,
			Severity::Hint => 3,
		};
		counts[rank] += 1;
		let severity: &'static str = diagnostic.severity.into();
		let mut message = StrMut::with_capacity(display_path.len() + diagnostic.message.len() + 48);
		let _ = write!(
			message,
			"{}:{}:{} [{severity}]",
			display_path,
			diagnostic.range.start.line + 1,
			diagnostic.range.start.character + 1
		);
		if !diagnostic.source.is_empty() {
			let _ = write!(message, " [{}]", diagnostic.source);
		}
		let _ = write!(message, " {}", diagnostic.message);
		if let Some(code) = diagnostic.code {
			let _ = write!(message, " ({code})");
		}
		messages.push(message.freeze());
	}
	let labels = ["error(s)", "warning(s)", "info(s)", "hint(s)"];
	let mut summary = StrMut::new("");
	for (count, label) in counts.into_iter().zip(labels) {
		if count == 0 {
			continue;
		}
		if !summary.is_empty() {
			summary.push_str(", ");
		}
		let _ = write!(summary, "{count} {label}");
	}
	if summary.is_empty() {
		summary.push_str("no issues");
	}
	omp_session::late_diagnostics::LateDiagnosticsFile {
		path,
		summary: summary.freeze(),
		errored: counts[0] > 0,
		messages,
	}
}

fn dispatch_event_frame(
	body: server_frame::Body,
	document_events: &Mutex<DocumentEventSubscribers>,
	pending_document_events: &Mutex<PendingDocumentEvents>,
	document_event_sequences: &Mutex<HashMap<Bytes, u64>>,
	dap_events: &Mutex<PendingDapEvents>,
	lsp_events: &flume::Sender<Result<LspRegistryEvent, EventStreamError>>,
	inner: &Inner,
) {
	match body {
		server_frame::Body::DocumentEvent(event) => {
			let Some(document_id) = event
				.head
				.as_ref()
				.and_then(|head| head.document.as_ref())
				.map(|document| document.id.clone())
				.filter(|id| !id.is_empty())
			else {
				return;
			};
			let mut sequences = document_event_sequences.lock();
			if sequences
				.get(&document_id)
				.is_some_and(|sequence| *sequence >= event.event_sequence)
			{
				return;
			}
			sequences.insert(document_id.clone(), event.event_sequence);
			drop(sequences);
			let mut delivered = false;
			document_events.lock().retain(|_, (subscribed_id, sender)| {
				if subscribed_id != &document_id {
					return true;
				}
				let alive = sender.send(Ok(event.clone())).is_ok();
				delivered |= alive;
				alive
			});
			if !delivered {
				pending_document_events
					.lock()
					.entry(document_id)
					.or_default()
					.push(Ok(event));
			}
		},
		server_frame::Body::DapOutput(output) => {
			if let Some(session) = output
				.session
				.as_ref()
				.filter(|session| !session.session_id.is_empty())
			{
				dap_events
					.lock()
					.entry(session.session_id.clone())
					.or_default()
					.push(DapRegistryEvent::Output(output));
			}
		},
		server_frame::Body::DapEvent(event) => {
			if let Some(session) = event
				.session
				.as_ref()
				.filter(|session| !session.session_id.is_empty())
			{
				dap_events
					.lock()
					.entry(session.session_id.clone())
					.or_default()
					.push(DapRegistryEvent::Event(event));
			}
		},
		server_frame::Body::LspEvent(event) => {
			inner.observe_lsp_event(&event);
			let _ = lsp_events.send(Ok(LspRegistryEvent::Event(event)));
		},
		server_frame::Body::LspBindingEvent(event) => {
			let _ = lsp_events.send(Ok(LspRegistryEvent::Binding(event)));
		},
		server_frame::Body::EventStreamError(error) => {
			let terminal = EventStreamError {
				stream:         pb::EventStreamKind::try_from(error.stream)
					.unwrap_or(pb::EventStreamKind::Unspecified),
				failure:        pb::EventStreamFailure::try_from(error.failure)
					.unwrap_or(pb::EventStreamFailure::Unspecified),
				skipped_events: error.skipped_events,
				message:        Str::from(error.message),
			};
			match terminal.stream {
				pb::EventStreamKind::Document => {
					let subscriber = document_events.lock().remove(&error.lease_id);
					if let Some((_, sender)) = subscriber {
						let _ = sender.send(Err(terminal));
					} else {
						pending_document_events
							.lock()
							.entry(error.lease_id)
							.or_default()
							.push(Err(terminal));
					}
				},
				pb::EventStreamKind::LspRegistry | pb::EventStreamKind::Unspecified => {
					let _ = lsp_events.send(Err(terminal));
				},
			}
		},
		_ => {},
	}
}

const fn closed_stream_error(stream: pb::EventStreamKind) -> EventStreamError {
	EventStreamError {
		stream,
		failure: pb::EventStreamFailure::Closed,
		skipped_events: 0,
		message: sf!("document-server connection closed"),
	}
}

fn unexpected(expected: &'static str) -> DocumentError {
	DocumentError::MalformedResponse(MalformedReason::Unexpected { expected })
}
#[cfg(all(test, unix))]
mod tests {
	use std::{path::Path, time::Duration};

	use omp_proto::document::v1::{read_document_response, read_selection};
	use tokio::{task::JoinHandle, time};

	use super::*;
	use crate::docserver::daemon::{self, ServeOptions, Transport};

	const TEST_TIMEOUT: Duration = Duration::from_secs(10);
	const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(2);
	const GAP_SETTLE: Duration = Duration::from_millis(100);

	#[test]
	fn late_diagnostics_payload_keeps_path_summary_and_message_order() {
		let file = late_diagnostics_file(
			Str::new_static("/workspace/src/lib.rs"),
			Str::new_static("src/lib.rs"),
			vec![
				Diagnostic {
					uri:      Str::new_static("file:///workspace/src/lib.rs"),
					range:    omp_proto::lsp::Range {
						start: omp_proto::lsp::Position { line: 9, character: 3 },
						end:   omp_proto::lsp::Position { line: 9, character: 4 },
					},
					severity: Severity::Warning,
					message:  Str::new_static("unused binding"),
					code:     Some(Str::new_static("unused")),
					source:   Str::new_static("rustc"),
				},
				Diagnostic {
					uri:      Str::new_static("file:///workspace/src/lib.rs"),
					range:    omp_proto::lsp::Range {
						start: omp_proto::lsp::Position { line: 1, character: 0 },
						end:   omp_proto::lsp::Position { line: 1, character: 1 },
					},
					severity: Severity::Error,
					message:  Str::new_static("mismatched types"),
					code:     Some(Str::new_static("E0308")),
					source:   Str::new_static("rustc"),
				},
			],
		);
		assert_eq!(file.path, "/workspace/src/lib.rs");
		assert_eq!(file.summary, "1 error(s), 1 warning(s)");
		assert!(file.errored);
		assert_eq!(file.messages.iter().map(Str::as_str).collect::<Vec<_>>(), [
			"src/lib.rs:10:4 [warning] [rustc] unused binding (unused)",
			"src/lib.rs:2:1 [error] [rustc] mismatched types (E0308)",
		]);
	}

	struct TestDocServer {
		shutdown: CancellationToken,
		task:     JoinHandle<daemon::Result>,
	}

	impl TestDocServer {
		async fn start(project: &Path, socket: &Path) -> (Self, DocumentHost) {
			let shutdown = CancellationToken::new();
			let serve_shutdown = shutdown.clone();
			let serve_project = project.to_path_buf();
			let serve_socket = socket.to_path_buf();
			let task = tokio::spawn(async move {
				daemon::serve(serve_project, Transport::Socket(serve_socket), ServeOptions {
					lsp_config_paths: Vec::new(),
					lsp:              crate::docserver::NativeLspOptions {
						enabled: false,
						lazy: true,
						..Default::default()
					},
					user_config_root: None,
					claude_plugins:   std::sync::Arc::default(),
					workspace_trust:  WorkspaceTrust::Untrusted,
					shutdown:         Some(serve_shutdown),
					protected_writes: Vec::new(),
					named_reads:      Vec::new(),
					server_build:     Str::from(omp_env::build_id::current()),
					connections:      None,
				})
				.await
			});
			let mut server = Self { shutdown, task };
			let socket = socket.to_path_buf();
			let ready = time::timeout(TEST_TIMEOUT, async {
				loop {
					if server.task.is_finished() {
						return Err("document server exited before accepting a connection");
					}
					match DocumentHost::connect_uds(&socket).await {
						Ok(host) => return Ok(host),
						Err(_) => time::sleep(Duration::from_millis(10)).await,
					}
				}
			})
			.await;
			match ready {
				Ok(Ok(host)) => (server, host),
				Ok(Err(message)) => {
					server.abort().await;
					panic!("{message}");
				},
				Err(_) => {
					server.abort().await;
					panic!("document server did not become ready within the deadline");
				},
			}
		}

		async fn stop(self) {
			let Self { shutdown, mut task } = self;
			shutdown.cancel();
			match time::timeout(TEST_TIMEOUT, &mut task).await {
				Ok(joined) => joined
					.expect("join document server")
					.expect("stop document server cleanly"),
				Err(_) => {
					task.abort();
					let _ = task.await;
					panic!("document server did not stop within the deadline");
				},
			}
		}

		async fn abort(&mut self) {
			self.shutdown.cancel();
			self.task.abort();
			let _ = (&mut self.task).await;
		}
	}

	async fn read_whole(host: &DocumentHost, uri: Str) -> Result<Bytes, DocumentError> {
		let cancel = CancellationToken::new();
		let lease = host.open(uri, None, &cancel).await?;
		let response = host
			.read(
				&lease,
				pb::ReadSelection {
					selection: Some(read_selection::Selection::Whole(pb::WholeDocument {})),
				},
				&cancel,
			)
			.await?;
		host.close(lease, &cancel).await?;
		match response.body {
			Some(read_document_response::Body::Content(content)) => Ok(content),
			_ => Err(unexpected("whole-document content")),
		}
	}

	#[tokio::test]
	async fn an_editor_change_after_preview_is_not_overwritten() {
		let project = tempfile::tempdir().expect("workspace");
		let project_root = std::fs::canonicalize(project.path()).expect("canonical workspace");
		let socket_dir = tempfile::tempdir().expect("socket directory");
		let socket = socket_dir.path().join("document.sock");
		let path = project_root.join("edited.txt");
		std::fs::write(&path, "fn old() {}\n").expect("seed");
		let (server, host) = TestDocServer::start(&project_root, &socket).await;
		let result = time::timeout(TEST_TIMEOUT, async {
			let config = crate::docserver::ServerConfig::new(&project_root).expect("config");
			let uri = Str::from(config.file_uri(&path).expect("uri").to_string());
			let (preview, revision) = host.read_base(&path).await.expect("preview pin");
			assert_eq!(preview, b"fn old() {}\n");
			let cancel = CancellationToken::new();
			let mut lease = host.open(uri, None, &cancel).await.expect("open");
			let edited = host
				.commit(
					&mut lease,
					file_commit_id(),
					pb::TextMutation {
						base_revision: None,
						change:        Some(pb::text_mutation::Change::ProposedContent(
							Bytes::from_static(b"fn edited() {}\n"),
						)),
						stale_policy:  pb::StalePolicy::Fail as i32,
						format_policy: pb::FormatPolicy::Disabled as i32,
					},
					&cancel,
				)
				.await
				.expect("editor change");
			assert!(matches!(
				edited.outcome,
				Some(commit_transaction_response::Outcome::Committed(_))
			));
			host.close(lease, &cancel).await.expect("close");
			let rejected = host
				.commit_files_text(vec![(
					path.clone(),
					Bytes::from_static(b"fn old() {}\n"),
					Bytes::from_static(b"fn new() {}\n"),
					Bytes::from(revision),
				)])
				.await;
			assert!(rejected.is_err(), "a preview pin must not replace the editor head");
			let (after, _) = host.read_base(&path).await.expect("authority bytes");
			assert_eq!(after, b"fn edited() {}\n");
		})
		.await;
		server.stop().await;
		result.expect("editor conflict test timed out");
	}

	#[tokio::test]
	async fn a_stale_second_file_does_not_leave_the_first_rewrite() {
		let project = tempfile::tempdir().expect("workspace");
		let project_root = std::fs::canonicalize(project.path()).expect("canonical workspace");
		let socket_dir = tempfile::tempdir().expect("socket directory");
		let socket = socket_dir.path().join("document.sock");
		let first_path = project_root.join("first.txt");
		let second_path = project_root.join("second.txt");
		std::fs::write(&first_path, "one\n").expect("first");
		std::fs::write(&second_path, "two\n").expect("second");
		let (server, host) = TestDocServer::start(&project_root, &socket).await;
		let result = time::timeout(TEST_TIMEOUT, async {
			let config = crate::docserver::ServerConfig::new(&project_root).expect("config");
			let first_uri = Str::from(config.file_uri(&first_path).expect("first uri").to_string());
			let second_uri = Str::from(
				config
					.file_uri(&second_path)
					.expect("second uri")
					.to_string(),
			);
			let cancel = CancellationToken::new();
			let mut second = host
				.open(second_uri.clone(), None, &cancel)
				.await
				.expect("open second");
			let stale = second.revision().expect("stale revision");
			let advanced = host
				.commit(
					&mut second,
					file_commit_id(),
					pb::TextMutation {
						base_revision: None,
						change:        Some(pb::text_mutation::Change::ProposedContent(
							Bytes::from_static(b"TWO\n"),
						)),
						stale_policy:  pb::StalePolicy::Fail as i32,
						format_policy: pb::FormatPolicy::Disabled as i32,
					},
					&cancel,
				)
				.await
				.expect("advance second");
			assert!(matches!(
				advanced.outcome,
				Some(commit_transaction_response::Outcome::Committed(_))
			));
			host.close(second, &cancel).await.expect("close second");
			let mut first = host
				.open(first_uri, None, &cancel)
				.await
				.expect("open first");
			let first_revision = first.revision().expect("first revision");
			let response = host
				.commit_transaction(
					file_commit_id(),
					vec![
						pb::DocumentMutation {
							document:  Some(lease_target(&first)),
							operation: Some(pb::document_mutation::Operation::Text(pb::TextMutation {
								base_revision: Some(first_revision),
								change:        Some(pb::text_mutation::Change::ProposedContent(
									Bytes::from_static(b"ONE\n"),
								)),
								stale_policy:  pb::StalePolicy::RebaseNonOverlapping as i32,
								format_policy: pb::FormatPolicy::Disabled as i32,
							})),
						},
						pb::DocumentMutation {
							document:  Some(pb::DocumentTarget {
								target: Some(document_target::Target::Uri(second_uri.to_string())),
							}),
							operation: Some(pb::document_mutation::Operation::Text(pb::TextMutation {
								base_revision: Some(stale),
								change:        Some(pb::text_mutation::Change::ProposedContent(
									Bytes::from_static(b"other\n"),
								)),
								stale_policy:  pb::StalePolicy::RebaseNonOverlapping as i32,
								format_policy: pb::FormatPolicy::Disabled as i32,
							})),
						},
					],
					&cancel,
				)
				.await
				.expect("two-file transaction");
			assert!(
				matches!(response.outcome, Some(commit_transaction_response::Outcome::Rejected(_))),
				"a stale second file must reject the whole transaction: {:?}",
				response.outcome
			);
			host.close(first, &cancel).await.expect("close first");
			assert_eq!(std::fs::read(&first_path).expect("first bytes"), b"one\n");
			assert_eq!(std::fs::read(&second_path).expect("second bytes"), b"TWO\n");
		})
		.await;
		server.stop().await;
		result.expect("conflict test timed out");
	}

	#[tokio::test]
	async fn a_partial_commit_is_rolled_back_on_the_live_server() {
		let project = tempfile::tempdir().expect("workspace");
		let project_root = std::fs::canonicalize(project.path()).expect("canonical workspace");
		let socket_dir = tempfile::tempdir().expect("socket directory");
		let socket = socket_dir.path().join("document.sock");
		let first_path = project_root.join("landed.txt");
		std::fs::write(&first_path, "one\n").expect("first");
		let (server, host) = TestDocServer::start(&project_root, &socket).await;
		let result = time::timeout(TEST_TIMEOUT, async {
			let config = crate::docserver::ServerConfig::new(&project_root).expect("config");
			let uri = Str::from(config.file_uri(&first_path).expect("uri").to_string());
			let cancel = CancellationToken::new();
			let mut lease = host.open(uri.clone(), None, &cancel).await.expect("open");
			let landed = host
				.commit(
					&mut lease,
					file_commit_id(),
					pb::TextMutation {
						base_revision: None,
						change:        Some(pb::text_mutation::Change::ProposedContent(
							Bytes::from_static(b"LANDED\n"),
						)),
						stale_policy:  pb::StalePolicy::Fail as i32,
						format_policy: pb::FormatPolicy::Disabled as i32,
					},
					&cancel,
				)
				.await
				.expect("land first file");
			let head = match landed.outcome {
				Some(commit_transaction_response::Outcome::Committed(committed)) => {
					committed.operations[0].head.clone().expect("landed head")
				},
				other => panic!("expected a committed head, got {other:?}"),
			};
			host.close(lease, &cancel).await.expect("close");
			let partial = pb::TransactionPartiallyCommitted {
				transaction_id:         file_commit_id(),
				committed_operations:   vec![pb::OperationResult {
					operation_index: 0,
					head:            Some(head),
					rebased:         false,
					formatted:       false,
					changed_ranges:  Vec::new(),
					previous_uri:    String::new(),
					diagnostics:     None,
					format_drift:    None,
				}],
				failed_operation_index: 1,
				reason:                 pb::TransactionRejectReason::OverlappingChange as i32,
				message:                String::new(),
			};
			host
				.rollback_landed_files(
					&[(
						first_path.clone(),
						Bytes::from_static(b"one\n"),
						Bytes::from_static(b"LANDED\n"),
						Bytes::new(),
					)],
					&partial,
					&cancel,
				)
				.await
				.expect("rollback");
			assert_eq!(std::fs::read(&first_path).expect("restored"), b"one\n");
		})
		.await;
		server.stop().await;
		result.expect("rollback test timed out");
	}

	#[tokio::test]
	async fn document_host_recovers_across_real_docserver_kill_gap_and_restart() {
		let project = tempfile::tempdir().expect("document workspace");
		let project_root =
			std::fs::canonicalize(project.path()).expect("canonical document workspace");
		let socket_dir = tempfile::tempdir().expect("document socket directory");
		let socket = socket_dir.path().join("document.sock");
		let file = project_root.join("restart.txt");
		let expected = "before restart: λ\n";
		std::fs::write(&file, expected).expect("write UTF-8 fixture");
		let config = crate::docserver::ServerConfig::new(&project_root).expect("document config");
		let uri = Str::from(
			config
				.file_uri(&file)
				.expect("fixture file URI")
				.to_string(),
		);

		let (first_server, host) = TestDocServer::start(&project_root, &socket).await;
		let initial = time::timeout(TEST_TIMEOUT, read_whole(&host, uri.clone()))
			.await
			.expect("initial document read timed out")
			.expect("initial document read");
		assert_eq!(initial.as_ref(), expected.as_bytes());

		let connection = host
			.inner
			.current_connection()
			.expect("live document connection");
		let request_id = host.inner.next_request.fetch_add(1, Ordering::Relaxed);
		let (response_tx, response_rx) = flume::bounded(1);
		connection.pending.lock().insert(request_id, response_tx);
		let mut pending_waiter = tokio::spawn(async move {
			match response_rx.recv_async().await {
				Ok(Ok(_)) => Ok(()),
				Ok(Err(())) | Err(_) => Err(DocumentError::Disconnected),
			}
		});

		first_server.stop().await;
		let disconnected = match time::timeout(DISCONNECT_TIMEOUT, &mut pending_waiter).await {
			Ok(joined) => joined.expect("join pending response waiter"),
			Err(_) => {
				pending_waiter.abort();
				let _ = pending_waiter.await;
				panic!("pending response waiter was not drained after disconnect");
			},
		};
		assert!(matches!(disconnected, Err(DocumentError::Disconnected)));

		let request_host = host.clone();
		let request_uri = uri.clone();
		let mut gap_request =
			tokio::spawn(async move { read_whole(&request_host, request_uri).await });
		assert!(
			time::timeout(GAP_SETTLE, &mut gap_request).await.is_err(),
			"document request completed while the endpoint was absent"
		);

		let (second_server, readiness_host) = TestDocServer::start(&project_root, &socket).await;
		drop(readiness_host);
		let recovered = match time::timeout(TEST_TIMEOUT, &mut gap_request).await {
			Ok(joined) => joined.expect("join request spanning document-server restart"),
			Err(_) => {
				gap_request.abort();
				let _ = gap_request.await;
				second_server.stop().await;
				panic!("document request did not recover after server restart");
			},
		};
		second_server.stop().await;
		let recovered = recovered.expect("read after document-server restart");
		assert_eq!(recovered.as_ref(), expected.as_bytes());
	}
}

fn file_commit_id() -> Bytes {
	static NEXT: AtomicU64 = AtomicU64::new(1);
	let n = NEXT.fetch_add(1, Ordering::Relaxed);
	let mut bytes = [0_u8; 16];
	bytes[..8].copy_from_slice(&n.to_le_bytes());
	bytes[8..12].copy_from_slice(&std::process::id().to_le_bytes());
	Bytes::copy_from_slice(&bytes)
}
