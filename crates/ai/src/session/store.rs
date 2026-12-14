//! Pluggable conversation persistence with in-memory and SQLite
//! implementations.

use std::{
	collections::HashMap,
	hash::{DefaultHasher, Hash, Hasher},
	marker,
	path::Path,
	sync::Arc,
	time::Duration,
};

use bytes::Bytes;
use omp_core::Str;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};

use super::{
	binding::{PendingServerStateBinding, ServerStateBinding},
	conversation::{
		ConversationError, ConversationState, RevisionNode, SharedState, TurnDraft, delta,
		is_ancestor, revision,
	},
	revision::{CommittedRevision, HistoryDelta},
};
use crate::id::{ConversationId, Revision, TurnId};

/// How long a connection waits for another writer's lock before SQLite gives
/// up with `SQLITE_BUSY`. Sibling processes open this store concurrently.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Maps a SQLite failure to [`ConversationError::Persistence`], keeping the
/// result code (the cause) and dropping statement and message text.
fn persistence(error: rusqlite::Error) -> ConversationError {
	let cause = match &error {
		rusqlite::Error::SqliteFailure(failure, _) => {
			Str::from(format!("sqlite {:?} (extended code {})", failure.code, failure.extended_code))
		},
		_ => Str::new_static("sqlite client error"),
	};
	ConversationError::Persistence(cause)
}

/// Exact terminal turn response retained for idempotent RPC replay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnReplay {
	/// Canonical opening request bytes used to reject turn-ID payload reuse.
	pub request: Bytes,
	/// Canonical terminal outcome bytes replayed without running inference.
	pub outcome: Bytes,
}

/// Append/fork conversation persistence contract.
pub trait ConversationStore<I>: Send + Sync {
	/// Private draft type used to stage an atomic turn.
	type Draft;

	/// Creates an empty conversation and its committed root revision.
	fn create(&self) -> Result<CommittedRevision<I>, ConversationError>;
	/// Returns the current committed head.
	fn head(
		&self,
		conversation: &ConversationId<str>,
	) -> Result<CommittedRevision<I>, ConversationError>;
	/// Returns one immutable committed revision.
	fn revision(&self, revision: &Revision<str>) -> Result<CommittedRevision<I>, ConversationError>;
	/// Creates a new branch whose head references an existing committed
	/// revision.
	fn fork(&self, at: &Revision<str>) -> Result<ConversationId, ConversationError>;
	/// Privately stages an append at the exact branch head.
	fn begin(
		&self,
		conversation: &ConversationId<str>,
		at: &Revision<str>,
		turn: TurnId,
		append: Arc<[I]>,
	) -> Result<Self::Draft, ConversationError>;
	/// Returns a committed revision by its conversation-scoped turn identity.
	fn committed_turn(
		&self,
		conversation: &ConversationId<str>,
		turn: &TurnId<str>,
	) -> Result<Option<CommittedRevision<I>>, ConversationError>;
	/// Extracts immutable items after `base`, or a complete replay from the
	/// root.
	fn delta(
		&self,
		base: Option<&Revision<str>>,
		head: &Revision<str>,
	) -> Result<HistoryDelta<I>, ConversationError>;
	/// Returns whether one committed revision is an ancestor of another.
	fn is_ancestor(
		&self,
		ancestor: &Revision<str>,
		descendant: &Revision<str>,
	) -> Result<bool, ConversationError>;
	/// Returns provider-side state atomically attached to the branch's last
	/// successful turn.
	fn server_state(
		&self,
		conversation: &ConversationId<str>,
	) -> Result<Option<ServerStateBinding>, ConversationError>;
}

/// Lock-efficient in-memory append-only conversation store.
pub struct InMemoryConversationStore<I> {
	state:   SharedState<I>,
	replays: Arc<Mutex<HashMap<TurnId, TurnReplay>>>,
}

impl<I> Default for InMemoryConversationStore<I> {
	fn default() -> Self {
		Self {
			state:   Arc::new(Mutex::new(ConversationState::default())),
			replays: Arc::new(Mutex::new(HashMap::new())),
		}
	}
}

impl<I> InMemoryConversationStore<I> {
	/// Creates an empty in-memory store.
	pub fn new() -> Self {
		Self::default()
	}

	/// Returns the number of live private drafts for rollback-law verification
	/// and diagnostics.
	pub fn active_drafts(&self) -> usize {
		self.state.lock().drafts.len()
	}

	/// Returns the terminal response for a globally unique logical turn.
	pub fn turn_replay(&self, turn: &TurnId<str>) -> Option<TurnReplay> {
		self.replays.lock().get(turn).cloned()
	}

	/// Retains one terminal response, rejecting reuse with different bytes.
	pub fn commit_turn_replay(
		&self,
		turn: TurnId,
		request: Bytes,
		outcome: Bytes,
	) -> Result<(), ConversationError> {
		let mut replays = self.replays.lock();
		validate_turn_replay(&replays, &turn, &request, &outcome)?;
		replays
			.entry(turn)
			.or_insert(TurnReplay { request, outcome });
		Ok(())
	}

	/// Commits history, provider state, and replay visibility as one in-memory
	/// operation. Replay readers remain blocked until the history commit is
	/// complete, and a replay conflict is checked before history can advance.
	pub(crate) fn commit_draft(
		&self,
		mut draft: TurnDraft<I>,
		replay: Option<(TurnId, Bytes, Bytes)>,
		binding: Option<PendingServerStateBinding>,
	) -> Result<CommittedRevision<I>, ConversationError>
	where
		I: PartialEq,
	{
		if let Some(binding) = binding {
			draft.capture_server_state(binding)?;
		}
		let mut replays = self.replays.lock();
		if let Some((turn, request, outcome)) = replay.as_ref() {
			if turn != &draft.turn {
				return Err(ConversationError::CorruptStore);
			}
			validate_turn_replay(&replays, turn, request, outcome)?;
		}
		let committed = draft.commit()?;
		if let Some((turn, request, outcome)) = replay {
			replays
				.entry(turn)
				.or_insert(TurnReplay { request, outcome });
		}
		Ok(committed)
	}
}

fn validate_turn_replay(
	replays: &HashMap<TurnId, TurnReplay>,
	turn: &TurnId<str>,
	request: &Bytes,
	outcome: &Bytes,
) -> Result<(), ConversationError> {
	if let Some(existing) = replays.get(turn)
		&& (existing.request.as_ref() != request.as_ref()
			|| existing.outcome.as_ref() != outcome.as_ref())
	{
		return Err(ConversationError::TurnConflict(turn.to_owned()));
	}
	Ok(())
}

impl<I: PartialEq + Send + Sync + 'static> ConversationStore<I> for InMemoryConversationStore<I> {
	type Draft = TurnDraft<I>;

	fn create(&self) -> Result<CommittedRevision<I>, ConversationError> {
		let mut state = self.state.lock();
		let conversation = state.allocate_conversation();
		let revision = ConversationState::<I>::revision_for(&conversation, None, None);
		state.revisions.insert(revision.clone(), RevisionNode {
			conversation: conversation.clone(),
			parent:       None,
			turn:         None,
			items:        Arc::from([]),
		});
		state.heads.insert(conversation.clone(), revision.clone());
		Ok(CommittedRevision::new(conversation, revision, None, None, Arc::from([])))
	}

	fn head(
		&self,
		conversation: &ConversationId<str>,
	) -> Result<CommittedRevision<I>, ConversationError> {
		let state = self.state.lock();
		let head = state.heads.get(conversation).ok_or_else(|| {
			ConversationError::UnknownConversation(ConversationId::from(conversation))
		})?;
		revision(&state, head)
	}

	fn revision(&self, id: &Revision<str>) -> Result<CommittedRevision<I>, ConversationError> {
		revision(&self.state.lock(), id)
	}

	fn fork(&self, at: &Revision<str>) -> Result<ConversationId, ConversationError> {
		let mut state = self.state.lock();
		if !state.revisions.contains_key(at) {
			return Err(ConversationError::UnknownRevision(Revision::from(at)));
		}
		let conversation = state.allocate_conversation();
		state.heads.insert(conversation.clone(), Revision::from(at));
		Ok(conversation)
	}

	fn begin(
		&self,
		conversation: &ConversationId<str>,
		at: &Revision<str>,
		turn: TurnId,
		append: Arc<[I]>,
	) -> Result<Self::Draft, ConversationError> {
		let mut state = self.state.lock();
		let head = state
			.heads
			.get(conversation)
			.ok_or_else(|| ConversationError::UnknownConversation(conversation.to_owned()))?;
		let existing = state
			.turns
			.contains_key(&(conversation.to_owned(), turn.clone()));
		if head != at && !existing {
			return Err(ConversationError::RevisionConflict {
				expected: head.clone(),
				actual:   at.to_owned(),
			});
		}
		let draft = state.next_draft;
		state.next_draft += 1;
		state.drafts.insert(draft);
		drop(state);
		Ok(TurnDraft {
			state: Arc::clone(&self.state),
			draft,
			conversation: conversation.to_owned(),
			base: at.to_owned(),
			turn,
			items: Some(append),
			binding: None,
		})
	}

	fn committed_turn(
		&self,
		conversation: &ConversationId<str>,
		turn: &TurnId<str>,
	) -> Result<Option<CommittedRevision<I>>, ConversationError> {
		let state = self.state.lock();
		let key = (ConversationId::from(conversation), TurnId::from(turn));
		let Some(committed) = state.turns.get(&key) else {
			return Ok(None);
		};
		revision(&state, committed).map(Some)
	}

	fn delta(
		&self,
		base: Option<&Revision<str>>,
		head: &Revision<str>,
	) -> Result<HistoryDelta<I>, ConversationError> {
		delta(&self.state.lock(), base, head)
	}

	fn is_ancestor(
		&self,
		ancestor: &Revision<str>,
		descendant: &Revision<str>,
	) -> Result<bool, ConversationError> {
		let state = self.state.lock();
		if !state.revisions.contains_key(ancestor) {
			return Err(ConversationError::UnknownRevision(Revision::from(ancestor)));
		}
		if !state.revisions.contains_key(descendant) {
			return Err(ConversationError::UnknownRevision(Revision::from(descendant)));
		}
		Ok(is_ancestor(&state, ancestor, descendant))
	}

	fn server_state(
		&self,
		conversation: &ConversationId<str>,
	) -> Result<Option<ServerStateBinding>, ConversationError> {
		let state = self.state.lock();
		if !state.heads.contains_key(conversation) {
			return Err(ConversationError::UnknownConversation(conversation.to_owned()));
		}
		Ok(state.bindings.get(conversation).cloned())
	}
}

/// Schema version of the postcard-encoded SQLite conversation tables, recorded
/// in the singleton row of the `conversation_meta` table.
///
/// `PRAGMA user_version` is deliberately not used: the conversation tables
/// share one database file with the credential store, which owns that single
/// per-file integer. A database with no `conversation_meta` table predates
/// versioning (or is new) and is adopted as version 1; the layout is
/// identical. Bump this whenever the tables or the postcard encoding of a
/// stored value changes incompatibly; [`SqliteConversationStore::open`]
/// refuses a database whose version is above this one instead of misdecoding
/// it.
pub const SQLITE_SCHEMA_VERSION: u32 = 1;

/// SQLite-backed append-only conversation store suitable for process restarts.
pub struct SqliteConversationStore<I> {
	connection: Arc<Mutex<Connection>>,
	marker:     marker::PhantomData<fn() -> I>,
}

impl<I> SqliteConversationStore<I> {
	/// Opens or creates a SQLite conversation database and validates its schema.
	pub fn open(path: impl AsRef<Path>) -> Result<Self, ConversationError> {
		let connection = Connection::open(path).map_err(persistence)?;
		// Before the schema statements: they write, and a sibling may hold the lock.
		connection.busy_timeout(BUSY_TIMEOUT).map_err(persistence)?;
		Self::from_connection(connection)
	}

	/// Creates an isolated SQLite conversation store in memory.
	pub fn open_in_memory() -> Result<Self, ConversationError> {
		let connection = Connection::open_in_memory().map_err(persistence)?;
		Self::from_connection(connection)
	}

	fn from_connection(connection: Connection) -> Result<Self, ConversationError> {
		// Read the recorded version before any statement that writes
		// (`journal_mode=WAL`, `CREATE TABLE`), so a database from a newer omp
		// is refused byte-identical. No `conversation_meta` table means the
		// database is new or predates versioning.
		let has_meta = connection
			.query_row(
				"SELECT 1 FROM sqlite_master WHERE type='table' AND name='conversation_meta'",
				[],
				|_| Ok(()),
			)
			.optional()
			.map_err(persistence)?
			.is_some();
		if has_meta {
			let found: i64 = connection
				.query_row(
					"SELECT schema_version FROM conversation_meta WHERE singleton = 1",
					[],
					|row| row.get(0),
				)
				.map_err(|_| ConversationError::CorruptStore)?;
			let found = u32::try_from(found).map_err(|_| ConversationError::CorruptStore)?;
			if found > SQLITE_SCHEMA_VERSION {
				return Err(ConversationError::UnsupportedSchema {
					found,
					supported: SQLITE_SCHEMA_VERSION,
				});
			}
		}
		connection
			.execute_batch(
				"PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;
			CREATE TABLE IF NOT EXISTS conversation_meta (
				singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
				schema_version INTEGER NOT NULL
			);
			CREATE TABLE IF NOT EXISTS conversations (id TEXT PRIMARY KEY, head TEXT NOT NULL);
			CREATE TABLE IF NOT EXISTS revisions (id TEXT PRIMARY KEY, conversation TEXT NOT NULL, parent \
				 TEXT, turn TEXT, items BLOB NOT NULL);
			CREATE UNIQUE INDEX IF NOT EXISTS revisions_turn ON revisions(conversation, turn) WHERE turn IS \
				 NOT NULL;
			CREATE TABLE IF NOT EXISTS bindings (conversation TEXT PRIMARY KEY, binding BLOB NOT NULL);
			CREATE TABLE IF NOT EXISTS turn_replays (
				turn TEXT PRIMARY KEY,
				request BLOB NOT NULL,
				outcome BLOB NOT NULL
			);",
			)
			.map_err(persistence)?;
		connection
			.execute(
				"INSERT OR IGNORE INTO conversation_meta(singleton, schema_version) VALUES (1, ?1)",
				[SQLITE_SCHEMA_VERSION],
			)
			.map_err(persistence)?;
		Ok(Self { connection: Arc::new(Mutex::new(connection)), marker: marker::PhantomData })
	}

	/// Returns the exact terminal response for a globally unique logical turn.
	pub fn turn_replay(&self, turn: &TurnId<str>) -> Result<Option<TurnReplay>, ConversationError> {
		self
			.connection
			.lock()
			.query_row(
				"SELECT request,outcome FROM turn_replays WHERE turn=?1",
				[turn.as_str()],
				|row| {
					Ok(TurnReplay {
						request: Bytes::from(row.get::<_, Vec<u8>>(0)?),
						outcome: Bytes::from(row.get::<_, Vec<u8>>(1)?),
					})
				},
			)
			.optional()
			.map_err(persistence)
	}

	/// Atomically retains one terminal response, rejecting turn-ID payload
	/// reuse with different bytes.
	pub fn commit_turn_replay(
		&self,
		turn: TurnId,
		request: Bytes,
		outcome: Bytes,
	) -> Result<(), ConversationError> {
		let mut connection = self.connection.lock();
		let transaction = connection
			.transaction_with_behavior(TransactionBehavior::Immediate)
			.map_err(persistence)?;
		if let Some(existing) = transaction
			.query_row(
				"SELECT request,outcome FROM turn_replays WHERE turn=?1",
				[turn.as_str()],
				|row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
			)
			.optional()
			.map_err(persistence)?
		{
			if existing.0.as_slice() != request.as_ref() || existing.1.as_slice() != outcome.as_ref() {
				return Err(ConversationError::TurnConflict(turn));
			}
			transaction.commit().map_err(persistence)?;
			return Ok(());
		}
		transaction
			.execute("INSERT INTO turn_replays(turn,request,outcome) VALUES (?1,?2,?3)", params![
				turn.as_str(),
				request.as_ref(),
				outcome.as_ref()
			])
			.map_err(persistence)?;
		transaction.commit().map_err(persistence)?;
		Ok(())
	}
}

/// A private SQLite turn transaction staged entirely outside committed tables.
#[must_use]
pub struct SqliteTurnDraft<I> {
	connection:   Arc<Mutex<Connection>>,
	conversation: ConversationId,
	base:         Revision,
	turn:         TurnId,
	items:        Option<Arc<[I]>>,
	binding:      Option<PendingServerStateBinding>,
	replay:       Option<(TurnId, Bytes, Bytes)>,
}

impl<I> SqliteTurnDraft<I> {
	/// Associates a successful provider-state capture with this turn's atomic
	/// commit.
	pub fn capture_server_state(
		&mut self,
		binding: PendingServerStateBinding,
	) -> Result<(), ConversationError> {
		if binding.conversation != self.conversation {
			return Err(ConversationError::CorruptStore);
		}
		self.binding = Some(binding);
		Ok(())
	}

	/// Stages an exact logical-turn response in the same transaction as the
	/// provider-history commit.
	pub fn capture_turn_replay(
		&mut self,
		turn: TurnId,
		request: Bytes,
		outcome: Bytes,
	) -> Result<(), ConversationError> {
		if turn != self.turn {
			return Err(ConversationError::CorruptStore);
		}
		self.replay = Some((turn, request, outcome));
		Ok(())
	}

	/// Appends additional private items before atomic commit.
	pub fn append(&mut self, items: Arc<[I]>)
	where
		I: Clone,
	{
		let current = self.items.take().unwrap_or_default();
		self.items = Some(
			current
				.iter()
				.cloned()
				.chain(items.iter().cloned())
				.collect::<Vec<_>>()
				.into(),
		);
	}
}

impl<I: Serialize + DeserializeOwned> SqliteTurnDraft<I> {
	/// Atomically commits a successful turn and its captured provider state.
	pub fn commit_successful_turn(
		mut self,
		binding: PendingServerStateBinding,
	) -> Result<CommittedRevision<I>, ConversationError>
	where
		I: Serialize + DeserializeOwned,
	{
		self.capture_server_state(binding)?;
		self.commit()
	}

	/// Atomically commits history, provider state, and any staged terminal
	/// replay, idempotently by conversation and turn ID.
	pub fn commit(mut self) -> Result<CommittedRevision<I>, ConversationError> {
		let items = self.items.take().ok_or(ConversationError::CorruptStore)?;
		let encoded =
			postcard::to_allocvec(items.as_ref()).map_err(|_| ConversationError::CorruptStore)?;
		let mut connection = self.connection.lock();
		let transaction = connection
			.transaction_with_behavior(TransactionBehavior::Immediate)
			.map_err(persistence)?;
		if let Some(existing) = transaction
			.query_row(
				"SELECT id,parent,items FROM revisions WHERE conversation=?1 AND turn=?2",
				params![self.conversation.as_str(), self.turn.as_str()],
				|row| {
					Ok((
						row.get::<_, String>(0)?,
						row.get::<_, Option<String>>(1)?,
						row.get::<_, Vec<u8>>(2)?,
					))
				},
			)
			.optional()
			.map_err(persistence)?
		{
			if existing.1.as_deref() != Some(self.base.as_str()) || existing.2 != encoded {
				return Err(ConversationError::TurnConflict(self.turn));
			}
			let decoded: Arc<[I]> =
				postcard::from_bytes(&existing.2).map_err(|_| ConversationError::CorruptStore)?;
			sqlite_commit_turn_replay(&transaction, self.replay.take())?;
			transaction.commit().map_err(persistence)?;
			return Ok(CommittedRevision::new(
				self.conversation,
				Revision::new(existing.0),
				Some(self.base),
				Some(self.turn),
				decoded,
			));
		}
		let current: String = transaction
			.query_row(
				"SELECT head FROM conversations WHERE id=?1",
				[self.conversation.as_str()],
				|row| row.get(0),
			)
			.map_err(|_| ConversationError::UnknownConversation(self.conversation.clone()))?;
		if current != self.base.as_str() {
			return Err(ConversationError::RevisionConflict {
				expected: Revision::new(current),
				actual:   self.base,
			});
		}
		let revision = sqlite_revision_id(&self.conversation, Some(&self.base), Some(&self.turn));
		transaction
			.execute(
				"INSERT INTO revisions(id,conversation,parent,turn,items) VALUES (?1,?2,?3,?4,?5)",
				params![
					revision.as_str(),
					self.conversation.as_str(),
					self.base.as_str(),
					self.turn.as_str(),
					encoded
				],
			)
			.map_err(persistence)?;
		transaction
			.execute("UPDATE conversations SET head=?1 WHERE id=?2 AND head=?3", params![
				revision.as_str(),
				self.conversation.as_str(),
				self.base.as_str()
			])
			.map_err(persistence)?;
		if let Some(binding) = self.binding.take() {
			let binding = binding.commit(revision.clone());
			let encoded =
				postcard::to_allocvec(&binding).map_err(|_| ConversationError::CorruptStore)?;
			transaction
				.execute(
					"INSERT INTO bindings(conversation,binding) VALUES (?1,?2) ON \
					 CONFLICT(conversation) DO UPDATE SET binding=excluded.binding",
					params![self.conversation.as_str(), encoded],
				)
				.map_err(persistence)?;
		}
		sqlite_commit_turn_replay(&transaction, self.replay.take())?;
		transaction.commit().map_err(persistence)?;
		Ok(CommittedRevision::new(
			self.conversation,
			revision,
			Some(self.base),
			Some(self.turn),
			items,
		))
	}
}

fn sqlite_commit_turn_replay(
	transaction: &rusqlite::Transaction<'_>,
	replay: Option<(TurnId, Bytes, Bytes)>,
) -> Result<(), ConversationError> {
	let Some((turn, request, outcome)) = replay else {
		return Ok(());
	};
	if let Some(existing) = transaction
		.query_row("SELECT request,outcome FROM turn_replays WHERE turn=?1", [turn.as_str()], |row| {
			Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
		})
		.optional()
		.map_err(persistence)?
	{
		if existing.0.as_slice() != request.as_ref() || existing.1.as_slice() != outcome.as_ref() {
			return Err(ConversationError::TurnConflict(turn));
		}
		return Ok(());
	}
	transaction
		.execute("INSERT INTO turn_replays(turn,request,outcome) VALUES (?1,?2,?3)", params![
			turn.as_str(),
			request.as_ref(),
			outcome.as_ref()
		])
		.map_err(persistence)?;
	Ok(())
}

fn sqlite_next_conversation_id(connection: &Connection) -> Result<i64, ConversationError> {
	connection
		.query_row("SELECT COALESCE(MAX(rowid),0)+1 FROM conversations", [], |row| row.get(0))
		.map_err(persistence)
}

fn sqlite_revision_id(
	conversation: &ConversationId<str>,
	parent: Option<&Revision<str>>,
	turn: Option<&TurnId<str>>,
) -> Revision {
	let mut hasher = DefaultHasher::new();
	conversation.hash(&mut hasher);
	parent.hash(&mut hasher);
	turn.hash(&mut hasher);
	Revision::new(format!("revision-{:016x}", hasher.finish()))
}

impl<I: Serialize + DeserializeOwned + Send + Sync + 'static> ConversationStore<I>
	for SqliteConversationStore<I>
{
	type Draft = SqliteTurnDraft<I>;

	fn create(&self) -> Result<CommittedRevision<I>, ConversationError> {
		let mut connection = self.connection.lock();
		let transaction = connection
			.transaction_with_behavior(TransactionBehavior::Immediate)
			.map_err(persistence)?;
		let conversation = ConversationId::new(format!(
			"conversation-{}",
			sqlite_next_conversation_id(&transaction)?
		));
		let revision = sqlite_revision_id(&conversation, None, None);
		let empty: Arc<[I]> = Arc::from([]);
		let items =
			postcard::to_allocvec(empty.as_ref()).map_err(|_| ConversationError::CorruptStore)?;
		transaction
			.execute(
				"INSERT INTO revisions(id,conversation,parent,turn,items) VALUES (?1,?2,NULL,NULL,?3)",
				params![revision.as_str(), conversation.as_str(), items],
			)
			.map_err(persistence)?;
		transaction
			.execute("INSERT INTO conversations(id,head) VALUES (?1,?2)", params![
				conversation.as_str(),
				revision.as_str()
			])
			.map_err(persistence)?;
		transaction.commit().map_err(persistence)?;
		Ok(CommittedRevision::new(conversation, revision, None, None, empty))
	}

	fn head(
		&self,
		conversation: &ConversationId<str>,
	) -> Result<CommittedRevision<I>, ConversationError> {
		let connection = self.connection.lock();
		let head: String = connection
			.query_row("SELECT head FROM conversations WHERE id=?1", [conversation.as_str()], |row| {
				row.get(0)
			})
			.map_err(|_| ConversationError::UnknownConversation(ConversationId::from(conversation)))?;
		sqlite_revision(&connection, Revision::from_ref(&head))
	}

	fn revision(&self, revision: &Revision<str>) -> Result<CommittedRevision<I>, ConversationError> {
		sqlite_revision(&self.connection.lock(), revision)
	}

	fn fork(&self, at: &Revision<str>) -> Result<ConversationId, ConversationError> {
		let connection = self.connection.lock();
		let exists: bool = connection
			.query_row("SELECT EXISTS(SELECT 1 FROM revisions WHERE id=?1)", [at.as_str()], |row| {
				row.get(0)
			})
			.map_err(persistence)?;
		if !exists {
			return Err(ConversationError::UnknownRevision(Revision::from(at)));
		}
		let conversation =
			ConversationId::new(format!("conversation-{}", sqlite_next_conversation_id(&connection)?));
		connection
			.execute("INSERT INTO conversations(id,head) VALUES (?1,?2)", params![
				conversation.as_str(),
				at.as_str()
			])
			.map_err(persistence)?;
		Ok(conversation)
	}

	fn begin(
		&self,
		conversation: &ConversationId<str>,
		at: &Revision<str>,
		turn: TurnId,
		append: Arc<[I]>,
	) -> Result<Self::Draft, ConversationError> {
		let connection = self.connection.lock();
		let head: String = connection
			.query_row("SELECT head FROM conversations WHERE id=?1", [conversation.as_str()], |row| {
				row.get(0)
			})
			.map_err(|_| ConversationError::UnknownConversation(conversation.to_owned()))?;
		let existing: bool = connection
			.query_row(
				"SELECT EXISTS(SELECT 1 FROM revisions WHERE conversation=?1 AND turn=?2)",
				params![conversation.as_str(), turn.as_str()],
				|row| row.get(0),
			)
			.map_err(persistence)?;
		if head != at.as_str() && !existing {
			return Err(ConversationError::RevisionConflict {
				expected: Revision::new(head),
				actual:   at.to_owned(),
			});
		}
		drop(connection);
		Ok(SqliteTurnDraft {
			connection: Arc::clone(&self.connection),
			conversation: conversation.to_owned(),
			base: at.to_owned(),
			turn,
			items: Some(append),
			binding: None,
			replay: None,
		})
	}

	fn committed_turn(
		&self,
		conversation: &ConversationId<str>,
		turn: &TurnId<str>,
	) -> Result<Option<CommittedRevision<I>>, ConversationError> {
		let connection = self.connection.lock();
		let revision = connection
			.query_row(
				"SELECT id FROM revisions WHERE conversation=?1 AND turn=?2",
				params![conversation.as_str(), turn.as_str()],
				|row| row.get::<_, String>(0),
			)
			.optional()
			.map_err(persistence)?;
		revision
			.map(|revision| sqlite_revision(&connection, Revision::from_ref(&revision)))
			.transpose()
	}

	fn delta(
		&self,
		base: Option<&Revision<str>>,
		head: &Revision<str>,
	) -> Result<HistoryDelta<I>, ConversationError> {
		let connection = self.connection.lock();
		let mut cursor = Some(head.to_owned());
		let mut segments = Vec::new();
		while let Some(revision) = cursor.as_ref() {
			if base.is_some_and(|base| base.as_str() == revision.as_str()) {
				break;
			}
			let committed: CommittedRevision<I> = sqlite_revision(&connection, revision)?;
			segments.push(committed.shared_items());
			cursor = committed.parent().map(ToOwned::to_owned);
		}
		if let (Some(base), None) = (base, cursor.as_ref()) {
			return Err(ConversationError::RevisionConflict {
				expected: head.to_owned(),
				actual:   base.to_owned(),
			});
		}
		segments.reverse();
		Ok(HistoryDelta::new(base.map(ToOwned::to_owned), head.to_owned(), segments))
	}

	fn is_ancestor(
		&self,
		ancestor: &Revision<str>,
		descendant: &Revision<str>,
	) -> Result<bool, ConversationError> {
		let connection = self.connection.lock();
		let mut cursor = Some(Revision::from(descendant));
		while let Some(revision) = cursor {
			if revision.as_str() == ancestor.as_str() {
				return Ok(true);
			}
			cursor = sqlite_revision::<I>(&connection, &revision)?
				.parent()
				.map(ToOwned::to_owned);
		}
		Ok(false)
	}

	fn server_state(
		&self,
		conversation: &ConversationId<str>,
	) -> Result<Option<ServerStateBinding>, ConversationError> {
		let connection = self.connection.lock();
		let bytes: Option<Vec<u8>> = connection
			.query_row(
				"SELECT binding FROM bindings WHERE conversation=?1",
				[conversation.as_str()],
				|row| row.get(0),
			)
			.optional()
			.map_err(persistence)?;
		bytes
			.map(|bytes| postcard::from_bytes(&bytes).map_err(|_| ConversationError::CorruptStore))
			.transpose()
	}
}

fn sqlite_revision<I: DeserializeOwned>(
	connection: &Connection,
	revision: &Revision<str>,
) -> Result<CommittedRevision<I>, ConversationError> {
	let row = connection
		.query_row(
			"SELECT conversation,parent,turn,items FROM revisions WHERE id=?1",
			[revision.as_str()],
			|row| {
				Ok((
					row.get::<_, String>(0)?,
					row.get::<_, Option<String>>(1)?,
					row.get::<_, Option<String>>(2)?,
					row.get::<_, Vec<u8>>(3)?,
				))
			},
		)
		.optional()
		.map_err(persistence)?
		.ok_or_else(|| ConversationError::UnknownRevision(Revision::from(revision)))?;
	let items = postcard::from_bytes(&row.3).map_err(|_| ConversationError::CorruptStore)?;
	Ok(CommittedRevision::new(
		ConversationId::new(row.0),
		Revision::from(revision),
		row.1.map(Revision::new),
		row.2.map(TurnId::new),
		items,
	))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn hold_write_lock(path: &Path) -> Connection {
		let holder = Connection::open(path).expect("holder");
		holder
			.execute_batch("BEGIN IMMEDIATE")
			.expect("hold the write lock");
		holder
	}

	#[test]
	fn a_busy_failure_names_the_sqlite_result_code() {
		let directory = tempfile::tempdir().expect("directory");
		let path = directory.path().join("conversations.db");
		let store = SqliteConversationStore::<String>::open(&path).expect("open");
		store
			.connection
			.lock()
			.busy_timeout(Duration::ZERO)
			.expect("fail fast");
		let holder = hold_write_lock(&path);
		let error = store
			.create()
			.expect_err("the other connection holds the write lock");
		assert!(matches!(error, ConversationError::Persistence(_)));
		let message = error.to_string();
		assert!(message.contains("DatabaseBusy"), "cause missing from: {message}");
		drop(holder);
	}

	/// Sibling processes open this store concurrently; one that finds the write
	/// lock taken waits for it instead of failing with `SQLITE_BUSY`.
	#[test]
	fn open_queues_behind_a_competing_writer() {
		let directory = tempfile::tempdir().expect("directory");
		let path = directory.path().join("conversations.db");
		drop(SqliteConversationStore::<String>::open(&path).expect("create"));
		let holder = hold_write_lock(&path);
		let opening = std::thread::spawn({
			let path = path.clone();
			move || SqliteConversationStore::<String>::open(path).map(drop)
		});
		std::thread::sleep(Duration::from_millis(100));
		holder
			.execute_batch("COMMIT")
			.expect("release the write lock");
		opening
			.join()
			.expect("open thread")
			.expect("open waited for the writer instead of failing SQLITE_BUSY");
	}
}
