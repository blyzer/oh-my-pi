//! ADR 0007 and ADR 0071 (OV1): a worktree create names its isolation provider
//! over the real client and daemon. An absent id and the built-in id both get
//! the built-in view; an id the daemon has not registered is refused as
//! unsupported before any view exists.

#![cfg(unix)]

use std::process;

use omp_e2e::{
	Context as _, Result, error,
	support::{DEFAULT_TIMEOUT, EnvHarness, Scratch, within},
};
use omp_env::ClientError;
use omp_proto::env::v1::{CreateWorktree, ProtocolErrorCode};
use omp_tool::Registry;

fn create(name: &str, provider: Option<&str>) -> CreateWorktree {
	CreateWorktree {
		name: name.to_owned(),
		provider: provider.map(str::to_owned),
		owner_pid: process::id(),
		..CreateWorktree::default()
	}
}

#[tokio::test]
async fn worktree_create_routes_by_provider_id() -> Result<()> {
	let parent = Scratch::new().context("create parent project")?;
	parent.write("parent-only.txt", b"parent\n")?;
	let env = EnvHarness::spawn(&parent, Registry::new()).await?;

	for (name, provider) in [("default-view", None), ("named-view", Some("builtin"))] {
		let created = within(
			"create a built-in view",
			DEFAULT_TIMEOUT,
			env.client().create_worktree(create(name, provider)),
		)
		.await??;
		created
			.worktree
			.context("environment omitted worktree identity")?;
	}

	let refused = within(
		"create with an unavailable provider",
		DEFAULT_TIMEOUT,
		env.client()
			.create_worktree(create("nowhere", Some("not-installed"))),
	)
	.await?;
	match refused {
		Err(ClientError::Protocol(refusal)) => assert_eq!(
			refusal.code,
			ProtocolErrorCode::Unsupported as i32,
			"an unregistered provider must be refused as unsupported: {refusal:?}"
		),
		other => {
			return Err(error(format!("an unregistered provider was not refused: {other:?}")));
		},
	}
	Ok(())
}
