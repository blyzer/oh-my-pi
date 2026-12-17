//! The isolation-provider seam (ADR 0007, ADR 0071 OV1): which program backs
//! the view a worktree names.
//!
//! The built-in clone view runs through the same contract as any other
//! provider and stays the default. A request names a provider by id in
//! `CreateWorktree.provider`; an id nothing registered is refused with
//! [`WorkspaceOperationError::UnknownIsolationProvider`], never answered by
//! another provider. Later operations find the provider that owns the worktree
//! they name.

use std::sync::Arc;

use async_trait::async_trait;
use omp_core::Str;
use omp_proto::env::v1::{CreateWorktree, DestroyWorktree, MergeWorktree, WorktreeInfo};
use tokio_util::sync::CancellationToken;

use super::{WorkspaceOperationError, WorkspaceOperations, WorktreeMerge};

/// The id of the built-in clone-based view; selected when a request names no
/// provider.
pub const BUILTIN_ISOLATION_PROVIDER: &str = "builtin";

/// One backend for isolated worktree views.
#[async_trait]
pub trait IsolationProvider: Send + Sync {
	/// The stable id a request names to select this provider.
	fn id(&self) -> &str;

	/// Whether this provider created, and still holds, the worktree `worktree`.
	fn owns(&self, worktree: &str) -> bool;

	/// Creates a view of the current workspace.
	async fn create(
		&self,
		request: &CreateWorktree,
		cancel: &CancellationToken,
	) -> Result<WorktreeInfo, WorkspaceOperationError>;

	/// Destroys a view this provider owns.
	async fn destroy(
		&self,
		request: &DestroyWorktree,
		cancel: &CancellationToken,
	) -> Result<WorktreeInfo, WorkspaceOperationError>;

	/// Merges a view this provider owns back into the workspace.
	async fn merge(
		&self,
		request: &MergeWorktree,
		cancel: &CancellationToken,
	) -> Result<WorktreeMerge, WorkspaceOperationError>;
}

/// The built-in clone-based view behind the provider contract.
struct Builtin {
	operations: WorkspaceOperations,
}

#[async_trait]
impl IsolationProvider for Builtin {
	fn id(&self) -> &str {
		BUILTIN_ISOLATION_PROVIDER
	}

	fn owns(&self, worktree: &str) -> bool {
		self.operations.has_worktree(worktree)
	}

	async fn create(
		&self,
		request: &CreateWorktree,
		cancel: &CancellationToken,
	) -> Result<WorktreeInfo, WorkspaceOperationError> {
		self.operations.create_worktree(request, cancel)
	}

	async fn destroy(
		&self,
		request: &DestroyWorktree,
		cancel: &CancellationToken,
	) -> Result<WorktreeInfo, WorkspaceOperationError> {
		self.operations.destroy_worktree(request, cancel)
	}

	async fn merge(
		&self,
		request: &MergeWorktree,
		cancel: &CancellationToken,
	) -> Result<WorktreeMerge, WorkspaceOperationError> {
		self.operations.merge_worktree(request, cancel).await
	}
}

/// The registry of isolation providers one environment serves.
#[derive(Clone)]
pub struct IsolationProviders {
	builtin: Arc<dyn IsolationProvider>,
	others:  Vec<Arc<dyn IsolationProvider>>,
}

impl IsolationProviders {
	/// A registry holding only the built-in view over `operations`.
	#[must_use]
	pub fn builtin(operations: WorkspaceOperations) -> Self {
		Self { builtin: Arc::new(Builtin { operations }), others: Vec::new() }
	}

	/// Registers `provider` under its id. An id registers once: the built-in id
	/// and an id already taken are refused, so the first provider keeps its id.
	pub fn register(
		&mut self,
		provider: Arc<dyn IsolationProvider>,
	) -> Result<(), WorkspaceOperationError> {
		let id = provider.id();
		if id == BUILTIN_ISOLATION_PROVIDER || self.others.iter().any(|other| other.id() == id) {
			return Err(WorkspaceOperationError::DuplicateIsolationProvider { id: Str::from(id) });
		}
		self.others.push(provider);
		Ok(())
	}

	/// The provider a create request names. No id selects the built-in view; an
	/// id nothing registered, the empty string included, is refused.
	pub fn select(
		&self,
		requested: Option<&str>,
	) -> Result<Arc<dyn IsolationProvider>, WorkspaceOperationError> {
		match requested {
			None | Some(BUILTIN_ISOLATION_PROVIDER) => Ok(self.builtin.clone()),
			Some(id) => self
				.others
				.iter()
				.find(|provider| provider.id() == id)
				.cloned()
				.ok_or_else(|| WorkspaceOperationError::UnknownIsolationProvider { id: Str::from(id) }),
		}
	}

	/// The provider that owns the worktree `worktree`.
	pub fn owner_of(
		&self,
		worktree: &str,
	) -> Result<Arc<dyn IsolationProvider>, WorkspaceOperationError> {
		self
			.others
			.iter()
			.chain(std::iter::once(&self.builtin))
			.find(|provider| provider.owns(worktree))
			.cloned()
			.ok_or_else(|| WorkspaceOperationError::WorktreeNotFound { name: Str::from(worktree) })
	}
}
