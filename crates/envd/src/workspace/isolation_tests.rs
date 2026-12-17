//! ADR 0007 and ADR 0071 (OV1): the isolation-provider seam. The daemon picks
//! the provider that backs a worktree view by id; the built-in clone view is
//! the default and runs through the same contract as any other provider; a
//! later operation finds the provider that owns the worktree. An id nothing
//! registered is refused with a typed error, never answered by another
//! provider.

use std::{fs, path::Path, sync::Arc};

use async_trait::async_trait;
use omp_proto::env::v1::{CreateWorktree, DestroyWorktree, MergeMode, MergeWorktree, WorktreeInfo};
use parking_lot::Mutex;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::{
	WorkspaceHost, WorkspaceOperationError, WorkspaceOperations, WorktreeMerge,
	isolation::{BUILTIN_ISOLATION_PROVIDER, IsolationProvider, IsolationProviders},
};
use crate::{
	blobs::BlobHost,
	docs::DocumentHost,
	docserver::{
		Environment, ServerConfig,
		connection::{ConnectionConfig, serve_connection},
	},
};

/// The one worktree id [`Recording`] claims.
const RECORDED_VIEW: &str = "recorded-view";

async fn operations(root: &Path, state: &Path) -> WorkspaceOperations {
	let config = ServerConfig::new(root).expect("document config");
	let environment = Environment::new(config).expect("document authority");
	let (client, server) = tokio::io::duplex(256 * 1024);
	tokio::spawn(serve_connection(environment, server, ConnectionConfig::default()));
	let documents = DocumentHost::connect(client).await.expect("document host");
	let workspace = WorkspaceHost::open(root).expect("workspace host");
	let blobs = BlobHost::open(state.join("blobs")).expect("blob host");
	WorkspaceOperations::open(workspace, documents, blobs, state.join("worktrees"))
		.expect("workspace operations")
}

fn view_path(root_uri: &str) -> std::path::PathBuf {
	url::Url::parse(root_uri)
		.expect("view URI")
		.to_file_path()
		.expect("view file path")
}

/// A provider that only records which verbs reached it and claims one id.
struct Recording {
	id:    &'static str,
	calls: Mutex<Vec<&'static str>>,
}

impl Recording {
	fn new(id: &'static str) -> Arc<Self> {
		Arc::new(Self { id, calls: Mutex::new(Vec::new()) })
	}

	fn calls(&self) -> Vec<&'static str> {
		self.calls.lock().clone()
	}
}

#[async_trait]
impl IsolationProvider for Recording {
	fn id(&self) -> &str {
		self.id
	}

	fn owns(&self, worktree: &str) -> bool {
		worktree == RECORDED_VIEW
	}

	async fn create(
		&self,
		request: &CreateWorktree,
		_cancel: &CancellationToken,
	) -> Result<WorktreeInfo, WorkspaceOperationError> {
		self.calls.lock().push("create");
		Ok(WorktreeInfo {
			id: RECORDED_VIEW.to_owned(),
			base: request.name.clone(),
			..Default::default()
		})
	}

	async fn destroy(
		&self,
		request: &DestroyWorktree,
		_cancel: &CancellationToken,
	) -> Result<WorktreeInfo, WorkspaceOperationError> {
		self.calls.lock().push("destroy");
		Ok(WorktreeInfo { id: request.id.clone(), ..Default::default() })
	}

	async fn merge(
		&self,
		_request: &MergeWorktree,
		_cancel: &CancellationToken,
	) -> Result<WorktreeMerge, WorkspaceOperationError> {
		self.calls.lock().push("merge");
		Err(WorkspaceOperationError::InvalidGeneration(
			super::operations::WorkspaceGenerationError::TransitionInProgress,
		))
	}
}

async fn builtin_only() -> (TempDir, TempDir, IsolationProviders) {
	let root = TempDir::new().expect("workspace");
	let state = TempDir::new().expect("state");
	let providers = IsolationProviders::builtin(operations(root.path(), state.path()).await);
	(root, state, providers)
}

/// The provider-selection unit test: no request and the built-in id both
/// select the built-in view, which stays the default after another provider
/// registers.
#[tokio::test]
async fn an_absent_or_builtin_selection_is_the_builtin_view() {
	let (_root, _state, mut providers) = builtin_only().await;
	for requested in [None, Some(BUILTIN_ISOLATION_PROVIDER)] {
		let provider = providers
			.select(requested)
			.expect("the built-in view is always available");
		assert_eq!(provider.id(), BUILTIN_ISOLATION_PROVIDER);
	}
	providers
		.register(Recording::new("recording"))
		.expect("a new id registers");
	let provider = providers.select(None).expect("default selection");
	assert_eq!(provider.id(), BUILTIN_ISOLATION_PROVIDER, "registering must not change the default");
}

#[tokio::test]
async fn a_registered_provider_is_selected_by_its_id() {
	let (_root, _state, mut providers) = builtin_only().await;
	providers
		.register(Recording::new("recording"))
		.expect("a new id registers");
	let provider = providers
		.select(Some("recording"))
		.expect("a registered id selects its provider");
	assert_eq!(provider.id(), "recording");
}

#[tokio::test]
async fn an_unregistered_provider_is_refused_with_its_id() {
	let (_root, _state, providers) = builtin_only().await;
	for id in ["elsewhere", ""] {
		let Err(error) = providers.select(Some(id)) else {
			panic!("{id:?} selected a provider nothing registered");
		};
		assert!(
			matches!(&error, WorkspaceOperationError::UnknownIsolationProvider { id: named } if named.as_str() == id),
			"{error:?}"
		);
	}
}

#[tokio::test]
async fn an_id_registers_once_and_the_first_provider_keeps_it() {
	let (_root, _state, mut providers) = builtin_only().await;
	let first = Recording::new("recording");
	let second = Recording::new("recording");
	providers
		.register(first.clone())
		.expect("a new id registers");
	assert!(providers.register(second.clone()).is_err(), "a second provider took a registered id");
	assert!(
		providers
			.register(Recording::new(BUILTIN_ISOLATION_PROVIDER))
			.is_err(),
		"a provider replaced the built-in view"
	);

	let cancel = CancellationToken::new();
	let request = CreateWorktree {
		name: "child".to_owned(),
		provider: Some("recording".to_owned()),
		..Default::default()
	};
	providers
		.select(request.provider.as_deref())
		.expect("selected")
		.create(&request, &cancel)
		.await
		.expect("create");
	assert_eq!(first.calls(), ["create"]);
	assert!(second.calls().is_empty(), "the refused provider was called");
	assert_eq!(
		providers
			.select(Some(BUILTIN_ISOLATION_PROVIDER))
			.expect("built-in")
			.id(),
		BUILTIN_ISOLATION_PROVIDER
	);
}

#[tokio::test]
async fn later_operations_reach_the_provider_that_owns_the_worktree() {
	let (_root, _state, mut providers) = builtin_only().await;
	let recording = Recording::new("recording");
	providers
		.register(recording.clone())
		.expect("a new id registers");
	let cancel = CancellationToken::new();
	let request = CreateWorktree {
		name: "child".to_owned(),
		provider: Some("recording".to_owned()),
		..Default::default()
	};
	let created = providers
		.select(request.provider.as_deref())
		.expect("selected")
		.create(&request, &cancel)
		.await
		.expect("create");
	assert_eq!(created.id, RECORDED_VIEW);

	let owner = providers
		.owner_of(&created.id)
		.expect("the registry finds the owner of a worktree it created");
	assert_eq!(owner.id(), "recording");
	let merged = owner
		.merge(
			&MergeWorktree {
				id: created.id.clone(),
				mode: MergeMode::Patch as i32,
				..Default::default()
			},
			&cancel,
		)
		.await;
	assert!(matches!(merged, Err(WorkspaceOperationError::InvalidGeneration(_))));
	owner
		.destroy(
			&DestroyWorktree { id: created.id.clone(), force: true, ..Default::default() },
			&cancel,
		)
		.await
		.expect("destroy");
	assert_eq!(recording.calls(), ["create", "merge", "destroy"]);
}

#[tokio::test]
async fn a_worktree_nobody_owns_is_not_found() {
	let (_root, _state, providers) = builtin_only().await;
	let Err(error) = providers.owner_of("no-such-view") else {
		panic!("a worktree nothing created resolved to a provider");
	};
	assert!(matches!(error, WorkspaceOperationError::WorktreeNotFound { .. }), "{error:?}");
}

/// ADR 0007's built-in view through the seam, with the behavior the direct
/// path has: a copy of the workspace, a patch that applies cleanly with a
/// recovery artifact, and a destroy that removes the view and its record.
#[tokio::test]
async fn the_builtin_view_creates_merges_and_destroys_through_the_seam() {
	let (root, _state, providers) = builtin_only().await;
	fs::write(root.path().join("a.txt"), b"parent-a\n").expect("base file");
	let cancel = CancellationToken::new();
	let request = CreateWorktree {
		name: "seam".to_owned(),
		provider: Some(BUILTIN_ISOLATION_PROVIDER.to_owned()),
		..Default::default()
	};
	let created = providers
		.select(request.provider.as_deref())
		.expect("the built-in view")
		.create(&request, &cancel)
		.await
		.expect("create through the seam");
	let view = view_path(&created.root_uri);
	assert_eq!(
		fs::read(view.join("a.txt")).expect("view copy"),
		b"parent-a\n",
		"the view starts as a copy of the workspace"
	);
	fs::write(view.join("a.txt"), b"child-a\n").expect("child edit");
	assert_eq!(
		fs::read(root.path().join("a.txt")).expect("parent file"),
		b"parent-a\n",
		"the child writes into its view, never the parent"
	);

	let owner = providers
		.owner_of(&created.id)
		.expect("the built-in view owns what it created");
	assert_eq!(owner.id(), BUILTIN_ISOLATION_PROVIDER);
	let merge = owner
		.merge(
			&MergeWorktree {
				id: created.id.clone(),
				mode: MergeMode::Patch as i32,
				..Default::default()
			},
			&cancel,
		)
		.await
		.expect("patch merge through the seam");
	assert!(merge.conflicts.is_empty(), "{:?}", merge.conflicts);
	assert!(merge.artifact.is_some(), "a patch merge keeps its recovery artifact");
	assert_eq!(fs::read(root.path().join("a.txt")).expect("merged file"), b"child-a\n");

	owner
		.destroy(
			&DestroyWorktree { id: created.id.clone(), force: true, ..Default::default() },
			&cancel,
		)
		.await
		.expect("destroy through the seam");
	assert!(!view.exists(), "destroy removes the view");
	assert!(matches!(
		providers.owner_of(&created.id),
		Err(WorkspaceOperationError::WorktreeNotFound { .. })
	));
}
