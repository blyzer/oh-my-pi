//! Live proof that the curated tiny-model catalog is downloadable and
//! verifiable.
//!
//! No GGUF text generator exists in this tree (ADR 0023, "Status in omp"), so
//! there is nothing to run inference on. This test proves the part that does
//! exist: the real network fetcher and artifact store acquire the smallest
//! curated artifact from its revision-pinned Hugging Face source, and the bytes
//! match the catalog's exact length and SHA-256.
//!
//! It downloads about 229 MB, so it is `#[ignore]`d and also refuses to run
//! unless `LIVE_TINY_MODEL_TESTS=1`. `just remote-live-tiny-models` runs it on
//! a `BuildBuddy` Linux runner. It needs no credential: the runner keeps
//! `BUILDBUDDY_API_KEY` unset for this recipe.

#![cfg(feature = "local")]

use std::{
	fs::File,
	io::Read as _,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
};

use omp_ai::local::{
	ArtifactCacheStatus, ArtifactFetchRequest, ArtifactFetcher, ArtifactStore, LocalCancellation,
	SystemArtifactFetcher, tiny_model,
};
use sha2::{Digest as _, Sha256};

/// The smallest curated artifact (229,309,376 bytes).
const MODEL_ID: &str = "lfm2-350m";

/// Delegates to the real fetcher and counts network requests.
struct CountingFetcher {
	inner: SystemArtifactFetcher,
	calls: Arc<AtomicUsize>,
}

impl ArtifactFetcher for CountingFetcher {
	type Body = <SystemArtifactFetcher as ArtifactFetcher>::Body;
	type FetchFuture<'a>
		= <SystemArtifactFetcher as ArtifactFetcher>::FetchFuture<'a>
	where
		Self: 'a;

	fn fetch(&self, request: ArtifactFetchRequest) -> Self::FetchFuture<'_> {
		self.calls.fetch_add(1, Ordering::SeqCst);
		self.inner.fetch(request)
	}
}

#[tokio::test]
#[ignore = "live: downloads ~229 MB from Hugging Face; set LIVE_TINY_MODEL_TESTS=1 (just \
            remote-live-tiny-models)"]
async fn lfm2_350m_downloads_and_verifies_against_the_catalog() {
	assert_eq!(
		std::env::var("LIVE_TINY_MODEL_TESTS").as_deref(),
		Ok("1"),
		"set LIVE_TINY_MODEL_TESTS=1: this test downloads ~229 MB from Hugging Face",
	);

	let spec = tiny_model(MODEL_ID).expect("lfm2-350m is in the curated catalog");
	let manifest = spec.manifest().expect("valid curated manifest");
	let root = tempfile::tempdir().expect("temporary artifact root");
	let store = ArtifactStore::open(root.path()).expect("artifact store");
	let cancel = LocalCancellation::new();

	let cold = store
		.inspect_manifest(&manifest, &cancel)
		.expect("inspect empty cache");
	assert_eq!(cold.status, ArtifactCacheStatus::Missing);

	let calls = Arc::new(AtomicUsize::new(0));
	let fetcher = CountingFetcher { inner: SystemArtifactFetcher::new(), calls: Arc::clone(&calls) };

	let mut downloaded = Vec::new();
	let receipt = store
		.acquire(&manifest, &fetcher, &cancel, |update| downloaded.push(update.downloaded_bytes))
		.await
		.expect("download and verify lfm2-350m");

	assert_eq!(calls.load(Ordering::SeqCst), 1, "one cold download is one request");
	assert!(downloaded.windows(2).all(|pair| pair[0] <= pair[1]), "progress never decreases");
	assert_eq!(downloaded.last().copied(), Some(spec.artifact.bytes));
	assert_eq!(receipt.artifacts.len(), 1);
	assert_eq!(receipt.artifacts[0].bytes, spec.artifact.bytes);
	assert_eq!(receipt.artifacts[0].sha256, spec.artifact.sha256);

	let warm = store
		.inspect_manifest(&manifest, &cancel)
		.expect("inspect warm cache");
	assert_eq!(warm.status, ArtifactCacheStatus::Ready);
	assert_eq!(warm.verified_artifacts, warm.total_artifacts);
	assert_eq!(warm.total_bytes, spec.artifact.bytes);

	// Re-hash the published file independently of the store's own verification.
	let mut file =
		File::open(store.root().join(spec.artifact.path)).expect("open published artifact");
	let mut hasher = Sha256::new();
	let mut buffer = vec![0_u8; 1 << 20];
	let mut length = 0_u64;
	loop {
		let read = file.read(&mut buffer).expect("read published artifact");
		if read == 0 {
			break;
		}
		hasher.update(&buffer[..read]);
		length += u64::try_from(read).expect("read length fits u64");
	}
	assert_eq!(length, spec.artifact.bytes);
	assert_eq!(hasher.finalize().as_slice(), spec.artifact.sha256.as_slice());

	// A second acquire over a Ready cache is a no-op: the network is not touched
	// again.
	store
		.acquire(&manifest, &fetcher, &cancel, |_| {})
		.await
		.expect("acquire over a ready cache");
	assert_eq!(calls.load(Ordering::SeqCst), 1, "a ready cache is not downloaded again");
}
