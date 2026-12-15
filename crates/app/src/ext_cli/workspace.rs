//! `omp ext grant <id> --workspace`: the operator's DATA grant for a
//! workspace-layer extension (ADR 0049).
//!
//! A trusted workspace's own extension holds its DATA capabilities only through
//! a record that binds this workspace, its manifest and its code tree; an edit
//! to any of them voids the record. The record is written to the same protected
//! store as the CONTROL grants and is checked again under the store lock, so an
//! extension that changed after the operator confirmed it is never granted.

use std::path::{Path, PathBuf};

use miette::miette;
use omp_core::Str;
use omp_ext::{
	Layer, WorkspaceUri,
	trust::{Grant, GrantDuration, GrantScope, GrantsFile},
	workspace_trust::inventory::EXTENSIONS_DIR,
};

use super::{ExtGrantArgs, GrantRefusal, StatePaths, create_private_store, grants_update_failure};

/// Writes, or with `--revoke` withdraws, the DATA grant of the workspace
/// extension `args.id` for this workspace.
pub(super) fn grant_with(
	state: &StatePaths,
	data_dir: &Path,
	home: &Path,
	writable_roots: &[PathBuf],
	args: &ExtGrantArgs,
	consent: impl FnOnce(&str) -> miette::Result<bool>,
) -> miette::Result<()> {
	let ship = Str::new_static(omp_driver::discovery::native::PATH_GRANT_SHIP);
	let workspace = WorkspaceUri::for_directory(&state.project);
	let extension_root = omp_driver::discovery::native::user_extension_root(home)
		.map_err(|error| miette!("{error}"))?;
	// Grant and revoke both rewrite grants.toml: refuse either on an unsafe store.
	omp_driver::discovery::native::check_grant_locations(
		data_dir,
		&extension_root,
		&state.project,
		writable_roots,
	)
	.map_err(|error| miette!("refusing to change workspace grants for `{}`: {error}", args.id))?;
	let is_workspace_grant = |grant: &Grant| {
		grant.id == args.id
			&& grant.layer == Layer::Workspace
			&& grant.workspace.as_ref() == Some(&workspace)
			&& grant.ship == ship
	};
	if args.revoke {
		let removed = GrantsFile::update(&state.grants, |grants| {
			let before = grants.grants.len();
			grants.grants.retain(|grant| !is_workspace_grant(grant));
			before - grants.grants.len()
		})
		.map_err(grants_update_failure)?;
		println!("{}: withdrew {removed} workspace DATA grant(s) for this workspace", args.id);
		return Ok(());
	}
	// A grant is refused on a store or extension root that group or others can
	// write. Revoke stays allowed: it only removes authority.
	omp_driver::discovery::native::check_grant_directory_modes(data_dir, &extension_root)
		.map_err(|error| miette::Report::new(GrantRefusal::from(error)))?;
	let identity = omp_driver::discovery::native::workspace_extension_grant_identity(
		&state.project,
		args.id.as_str(),
	)
	.map_err(|error| miette!("{error}"))?
	.ok_or_else(|| {
		miette!(
			"workspace grants are workspace-layer only: `{}` is not installed under {}",
			args.id,
			state.project.join(EXTENSIONS_DIR).display()
		)
	})?;
	if identity.data.is_empty() {
		return Err(miette!("`{}` declares no DATA capabilities", args.id));
	}
	let data = identity
		.data
		.iter()
		.map(Str::as_str)
		.collect::<Vec<_>>()
		.join(", ");
	if !consent(&format!(
		"Grant DATA {data} to workspace extension `{}` at {}? It takes effect only under a \
		 kernel-enforced exec sandbox.",
		args.id,
		identity.path.root.display()
	))? {
		return Err(miette!(
			"workspace DATA grant for `{}` needs consent: pass --yes or answer the prompt in a \
			 terminal",
			args.id
		));
	}
	if let Some(parent) = state.grants.parent() {
		create_private_store(parent).map_err(|error| miette!("{error}"))?;
	}
	let record = Grant {
		id:                identity.path.id.clone(),
		publisher:         identity.path.publisher.clone(),
		layer:             Layer::Workspace,
		workspace:         Some(workspace.clone()),
		scope:             GrantScope::Exact,
		capability_digest: identity.path.capability_digest.clone(),
		tier:              omp_ext::TrustTier::Sandboxed,
		ship:              ship.clone(),
		granted_at:        Str::new(jiff::Timestamp::now().to_string()),
		granted_by:        Str::new_static("explicit-grant"),
		duration:          GrantDuration::Persistent,
	};
	// The checks above ran before the prompt and before the lock. Run them again
	// under the lock, where no other grant writer can change the file, and write
	// only if the store and the extension still match what the operator confirmed.
	GrantsFile::try_update(&state.grants, |grants| {
		omp_driver::discovery::native::check_grant_locations(
			data_dir,
			&extension_root,
			&state.project,
			writable_roots,
		)
		.map_err(GrantRefusal::from)?;
		omp_driver::discovery::native::check_grant_directory_modes(data_dir, &extension_root)
			.map_err(GrantRefusal::from)?;
		let current = omp_driver::discovery::native::workspace_extension_grant_identity(
			&state.project,
			args.id.as_str(),
		)?
		.ok_or_else(|| GrantRefusal::WorkspaceGone { id: args.id.clone() })?;
		if current.path.root != identity.path.root {
			return Err(GrantRefusal::Moved {
				id:  args.id.clone(),
				was: identity.path.root.clone(),
				now: current.path.root,
			});
		}
		if current != identity {
			return Err(GrantRefusal::Changed {
				id:   args.id.clone(),
				root: identity.path.root.clone(),
			});
		}
		grants.grants.retain(|grant| !is_workspace_grant(grant));
		grants.grants.push(record);
		Ok::<(), GrantRefusal>(())
	})
	.map_err(grants_update_failure)?
	.map_err(miette::Report::new)?;
	println!("{}: granted DATA {data} in this workspace", args.id);
	Ok(())
}
