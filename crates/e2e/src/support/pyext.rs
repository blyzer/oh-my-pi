#![cfg(unix)]

//! Trusted workspace Python extension fixture: the P9 registration pattern as a
//! reusable harness piece. One module is written under the project root,
//! registered behind the environment authority's CONTROL extension host, and
//! checked against the host's frozen registry evidence.

use std::{fs, path::Path};

use omp_core::{ArtifactDigest, Provenance, Str};
use omp_envd::{
	EnvServer, ExtensionDataBinding,
	exthost::{
		ActivationTrigger, DeclarationSet, ExtensionManifest, HookDeclarationKey, ServiceManifest,
		ToolDeclarationKey,
	},
	policy::Grants,
	worker::{ExtHostSpec, HostKey},
};
use omp_ext::config::{StaticDeclaration, StaticDeclarations};

use crate::{Context as _, Result, error};

/// One single-module trusted workspace extension and the tools it registers
/// with `@omp.tool(name, rev=1)`.
#[derive(Clone, Copy, Debug)]
pub struct PythonExtension {
	module:      &'static str,
	source:      &'static str,
	tools:       &'static [&'static str],
	parents:     &'static [(&'static str, &'static str, u16)],
	hooks:       &'static [&'static str],
	trusted:     bool,
	data_grants: &'static [&'static str],
}

pub(super) struct ExtensionInstall {
	pub(super) spec:    ExtHostSpec,
	pub(super) binding: ExtensionDataBinding,
}

impl PythonExtension {
	/// Describes an extension whose module `module` has Python `source` and
	/// registers `tools`, each at revision 1.
	pub const fn new(
		module: &'static str,
		source: &'static str,
		tools: &'static [&'static str],
	) -> Self {
		Self { module, source, tools, parents: &[], hooks: &[], trusted: false, data_grants: &[] }
	}

	/// Lets the module publish hooks its manifest does not declare, as an
	/// operator-trusted module may.
	pub const fn trusting(mut self) -> Self {
		self.trusted = true;
		self
	}

	/// Declares these hooks in the manifest, each as `event/phase` with the
	/// failure class `fail-closed`.
	pub const fn declaring_guards(mut self, hooks: &'static [&'static str]) -> Self {
		self.hooks = hooks;
		self
	}

	/// Declares dynamic device parents (`omp.devices.parent`) in the manifest,
	/// each as `(name, family, rev)`, so their leaves can be mounted at runtime.
	pub const fn declaring_parents(
		mut self,
		parents: &'static [(&'static str, &'static str, u16)],
	) -> Self {
		self.parents = parents;
		self
	}

	/// Grants the extension's host these DATA capabilities, the host half of
	/// what the DATA gate checks; a tool's effect envelope is the other half.
	/// An extension built without this holds none.
	pub const fn with_data_grants(mut self, grants: &'static [&'static str]) -> Self {
		self.data_grants = grants;
		self
	}

	/// Returns the tool revision `InvokeTool.rev` must carry (`<module>.1`).
	pub fn revision(&self) -> String {
		format!("{}.1", self.module)
	}

	/// Writes the module under `root` and builds the host spec, for a
	/// composition that binds the DATA endpoint itself.
	pub fn host_spec(&self, root: &Path) -> Result<ExtHostSpec> {
		let entry = root.join(format!("{}.py", self.module));
		fs::write(&entry, self.source).context("install extension module")?;
		let key = HostKey::new("workspace", "trusted", self.module);
		let provenance = Provenance::new(
			Str::new_static("omp-e2e"),
			key.extension().clone(),
			Str::new_static("1.0.0"),
			ArtifactDigest::new([9; 32]),
			key.layer().clone(),
			key.tier().clone(),
			1,
		);
		let mut keys: Vec<ToolDeclarationKey> = self
			.tools
			.iter()
			.map(|name| ToolDeclarationKey::new(*name, self.module, 1))
			.collect();
		keys.extend(
			self
				.parents
				.iter()
				.map(|&(name, family, rev)| ToolDeclarationKey::new(name, family, rev)),
		);
		let declarations: Vec<StaticDeclaration> = keys
			.iter()
			.map(|tool| {
				let id = Str::from(format!("{}@{}.{}", tool.name, tool.family, tool.rev));
				StaticDeclaration {
					id: id.clone(),
					kind: Str::new_static("soft"),
					module: Str::new_static(self.module),
					trigger: Str::new_static("lazy"),
					key: id,
					api: 1,
					failure: Str::new_static("fault"),
					..StaticDeclaration::default()
				}
			})
			.collect();
		let hooks: Vec<StaticDeclaration> = self
			.hooks
			.iter()
			.map(|hook| StaticDeclaration {
				id: Str::new_static(hook),
				kind: Str::new_static("hook"),
				module: Str::new_static(self.module),
				key: Str::new_static(hook),
				trigger: Str::new_static("eager-prompt"),
				api: 1,
				failure: Str::new_static("fail-closed"),
				..StaticDeclaration::default()
			})
			.collect();
		let hook_keys = self
			.hooks
			.iter()
			.map(|hook| {
				let (event, phase) = hook.split_once('/').context("a hook key is event/phase")?;
				let phase = phase
					.parse()
					.map_err(|_| error(format!("unknown hook phase in {hook}")))?;
				Ok(HookDeclarationKey { event: Str::new_static(event), phase })
			})
			.collect::<Result<Vec<_>>>()?;
		let mut manifest = ExtensionManifest::new_with_static(
			provenance,
			Str::new_static(self.module),
			[],
			DeclarationSet::new(keys, hook_keys),
			ServiceManifest::default(),
			StaticDeclarations {
				ordered: declarations.iter().chain(&hooks).cloned().collect(),
				tools: declarations.into_boxed_slice(),
				hooks: hooks.into_boxed_slice(),
				..StaticDeclarations::default()
			},
			[],
			[ActivationTrigger::FirstReach],
		);
		if self.trusted {
			manifest.trust_runtime_declarations();
		}
		let mut spec = ExtHostSpec::new(key, manifest);
		spec.data_grants = Grants::supported(self.data_grants.iter().copied());
		spec.python_site = Some(root.to_path_buf());
		spec.entry_path = Some(entry);
		Ok(spec)
	}

	/// [`Self::host_spec`] with a DATA endpoint scoped to `session_id` and
	/// `generation`.
	pub(super) fn install(
		&self,
		root: &Path,
		state: &Path,
		session_id: &str,
		generation: u64,
	) -> Result<ExtensionInstall> {
		let mut spec = self.host_spec(root)?;
		let mut binding = ExtensionDataBinding::scoped(
			state,
			spec.key.clone(),
			session_id,
			generation,
			spec.data_grants.clone(),
		);
		binding
			.prepare_endpoint()
			.context("prepare scoped extension DATA socket")?;
		spec.data_socket = Some(binding.path().to_owned());
		Ok(ExtensionInstall { spec, binding })
	}

	/// Proves `server` authenticated exactly this extension's CONTROL child and
	/// that the child registered every declared tool.
	pub(super) fn verify(&self, server: &EnvServer) -> Result<()> {
		let identities = server.extension_control_identities();
		let [identity] = identities.as_slice() else {
			return Err(error(format!(
				"expected one authenticated CONTROL child, got {}",
				identities.len()
			)));
		};
		if identity.extension.as_str() != self.module {
			return Err(error(format!(
				"CONTROL child authenticated as unexpected extension {:?}",
				identity.extension
			)));
		}
		let evidence = server
			.extension_registry_evidence(identity)
			.context("CONTROL child omitted frozen registry evidence")?;
		for tool in self.tools {
			let registered = evidence.tools.iter().any(|declaration| {
				declaration
					.definition
					.as_ref()
					.is_some_and(|definition| definition.name == *tool)
			});
			if !registered {
				return Err(error(format!("CONTROL child did not register {tool}")));
			}
		}
		Ok(())
	}
}
