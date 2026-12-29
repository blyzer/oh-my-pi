use std::{
	collections::BTreeMap,
	ffi::CString,
	fmt::{self, Display},
	process,
	sync::{
		Arc, OnceLock,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
	time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt as _;
use im::OrdSet;
pub use omp_contract::eval_bridge::{
	BridgeHost, BridgeHostError, BridgeProgressSink, EvalSessionConfig, NoopBridgeProgress,
	ParentBindingLease, ParentSessionHost,
};
use omp_contract::{CallRules, eval_bridge::ParentRegistry};
use omp_core::{ExposeSecret as _, SecretString, Str, Ulid, sf};
use omp_proto::toolhost::v1::PreludeParamKind;
use omp_tool::{
	CapsBase, Diag, DiagEnvelope, ErasedEv, ErasedOutcome, IncomingParams, ModelClass, Part,
	PromptCaps, Registry, Rev, ToolIdentity, ToolRestrictions, ToolRoute,
};
use omp_tools::eval::{RuntimeSnapshot, idle_timeout::TimeoutHandle, kernel::NamespaceInstaller};
use parking_lot::Mutex;
use pyo3::{
	exceptions::PyRuntimeError,
	prelude::*,
	types::{PyAny, PyDict, PyModule},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::{runtime::Handle, time};
use tokio_util::sync::CancellationToken;

use super::{PYTHON_PRELUDE, agent_start::AgentStart};
use crate::admission::ApprovalPolicy;

/// The tool whose hooks also judge the agents a cell starts.
const TASK: &str = "task";
const COMPLETION: &str = "__completion__";
const AGENT: &str = "__agent__";
const WORKPOOL: &str = "__workpool__";
const CONCURRENCY: &str = "__concurrency__";
const BUDGET: &str = "__budget__";
const DYN: &str = "__dyn__";
const EVALGATE: &str = "__evalgate__";

omp_con::var! {
	/// Enables the held-out evaluation gate behind `/ratchet` (ADR 0061). Default
	/// off: the `evalgate` helper and `__evalgate__` operation are absent.
	pub static SV_EVALGATE_ENABLED = sv_evalgate_enabled: bool {
		default: false,
		flags: archive,
	};
}
/// Wire prefix reserved for extension-provided eval prelude helpers.
pub const PRELUDE_PREFIX: &str = "__prelude__:";

/// Names installed by the built-in Python prelude and unavailable to
/// extensions.
pub const PRELUDE_RESERVED_NAMES: &[&str] = &[
	"display",
	"read",
	"write",
	"env",
	"output",
	"tool",
	"completion",
	"agent",
	"workpool",
	"WorkPool",
	"parallel",
	"pipeline",
	"log",
	"phase",
	"budget",
	"dyn",
	"evalgate",
	"Path",
	"os",
	"json",
	"math",
	"re",
	"unquote",
];
/// Hard Python keywords that cannot be called as Python helper names.
pub const PRELUDE_PYTHON_KEYWORDS: &[&str] = &[
	"and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
	"else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
	"nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "False", "None",
	"True", "yield",
];

/// One structured parameter in an extension-provided prelude helper.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreludeParamStub {
	/// Parameter name.
	pub name:         Str,
	/// Supported Python parameter kind.
	pub kind:         PreludeParamKind,
	/// JSON-encoded default, or `None` when the parameter is required.
	pub default_json: Option<Str>,
	/// Display-only annotation text.
	pub annotation:   Option<Str>,
}

/// An extension-provided helper projected into the Python eval namespace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreludeHelper {
	/// Eval-namespace helper name.
	pub name:      Str,
	/// Worker revision string in the `prelude.<n>` family.
	pub rev:       Str,
	/// Complete Python docstring.
	pub doc:       Str,
	/// One-line prompt description.
	pub summary:   Str,
	/// Structured Python parameters.
	pub params:    Vec<PreludeParamStub>,
	/// Pre-rendered prompt signature.
	pub signature: Str,
}

impl PreludeHelper {
	/// Creates a helper and renders its stable prompt signature.
	pub fn new(name: Str, rev: Str, doc: Str, summary: Str, params: Vec<PreludeParamStub>) -> Self {
		let mut signature = String::with_capacity(
			name.len()
				+ params
					.iter()
					.map(|param| param.name.len() + 4)
					.sum::<usize>()
				+ 2,
		);
		signature.push_str(name.as_str());
		signature.push('(');
		let mut first = true;
		let mut keyword_only = false;
		for param in &params {
			if matches!(param.kind, PreludeParamKind::KeywordOnly) && !keyword_only {
				if !first {
					signature.push_str(", ");
				}
				signature.push('*');
				first = false;
				keyword_only = true;
			}
			if !first {
				signature.push_str(", ");
			}
			signature.push_str(param.name.as_str());
			if let Some(annotation) = &param.annotation {
				signature.push_str(": ");
				signature.push_str(annotation.as_str());
			}
			if let Some(default_json) = &param.default_json {
				signature.push('=');
				let value = serde_json::from_str(default_json.as_str())
					.expect("prelude defaults are validated before helper construction");
				push_python_literal(&mut signature, &value);
			}
			first = false;
		}
		signature.push(')');
		Self { name, rev, doc, summary, params, signature: Str::from(signature) }
	}
}
fn push_python_literal(output: &mut String, value: &Value) {
	match value {
		Value::Null => output.push_str("None"),
		Value::Bool(true) => output.push_str("True"),
		Value::Bool(false) => output.push_str("False"),
		Value::Number(number) => fmt::Write::write_fmt(output, format_args!("{number}"))
			.expect("writing to a String cannot fail"),
		Value::String(text) => {
			output.push_str(
				serde_json::to_string(text)
					.expect("JSON strings always serialize")
					.as_str(),
			);
		},
		Value::Array(items) => {
			output.push('[');
			for (index, item) in items.iter().enumerate() {
				if index > 0 {
					output.push_str(", ");
				}
				push_python_literal(output, item);
			}
			output.push(']');
		},
		Value::Object(fields) => {
			output.push('{');
			for (index, (name, field)) in fields.iter().enumerate() {
				if index > 0 {
					output.push_str(", ");
				}
				output.push_str(
					serde_json::to_string(name)
						.expect("JSON object keys always serialize")
						.as_str(),
				);
				output.push_str(": ");
				push_python_literal(output, field);
			}
			output.push('}');
		},
	}
}

/// Immutable-at-bind table of extension-provided prelude helpers.
#[derive(Debug, Default)]
pub struct PreludeTable {
	helpers: BTreeMap<Str, Arc<PreludeHelper>>,
}

impl PreludeTable {
	/// Creates an empty helper table.
	pub const fn new() -> Self {
		Self { helpers: BTreeMap::new() }
	}

	/// Inserts a helper, returning the previous declaration for the same name.
	pub fn insert(&mut self, helper: PreludeHelper) -> Option<Arc<PreludeHelper>> {
		self.helpers.insert(helper.name.clone(), Arc::new(helper))
	}

	/// Looks up a helper without allocating a query key.
	pub fn get(&self, name: &str) -> Option<&Arc<PreludeHelper>> {
		self.helpers.get(name)
	}

	/// Iterates helpers in deterministic name order.
	pub fn helpers(&self) -> impl DoubleEndedIterator<Item = &PreludeHelper> + ExactSizeIterator {
		self.helpers.values().map(Arc::as_ref)
	}
}

/// Serializable helper metadata sent once when an eval child starts.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreludeStubWire {
	pub(crate) name:   Str,
	pub(crate) doc:    Str,
	pub(crate) params: Vec<PreludeParamWire>,
}

/// Serializable helper parameter metadata sent to the eval child.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreludeParamWire {
	pub(crate) name:         Str,
	pub(crate) keyword_only: bool,
	pub(crate) default_json: Option<Str>,
	pub(crate) annotation:   Option<Str>,
}

impl From<&PreludeHelper> for PreludeStubWire {
	fn from(helper: &PreludeHelper) -> Self {
		Self {
			name:   helper.name.clone(),
			doc:    helper.doc.clone(),
			params: helper
				.params
				.iter()
				.map(|param| PreludeParamWire {
					name:         param.name.clone(),
					keyword_only: matches!(param.kind, PreludeParamKind::KeywordOnly),
					default_json: param.default_json.clone(),
					annotation:   param.annotation.clone(),
				})
				.collect(),
		}
	}
}

/// Capabilities granted to one eval cell. Tool names are explicit: possessing a
/// bridge grant never implies access to every tool registered in the session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BridgeCapabilities {
	tools:       OrdSet<Str>,
	prelude:     OrdSet<Str>,
	completion:  bool,
	agent:       bool,
	workpool:    bool,
	concurrency: bool,
	budget:      bool,
	dynamic:     bool,
	evalgate:    bool,
}

impl BridgeCapabilities {
	pub(crate) fn new(tools: impl IntoIterator<Item = Str>) -> Self {
		Self { tools: tools.into_iter().collect(), ..Self::default() }
	}

	pub(crate) const fn with_completion(mut self) -> Self {
		self.completion = true;
		self
	}

	pub(crate) const fn with_agent(mut self) -> Self {
		self.agent = true;
		self
	}

	pub(crate) const fn with_workpool(mut self) -> Self {
		self.workpool = true;
		self
	}

	pub(crate) const fn with_concurrency(mut self) -> Self {
		self.concurrency = true;
		self
	}

	pub(crate) const fn with_budget(mut self) -> Self {
		self.budget = true;
		self
	}

	pub(crate) const fn with_dyn(mut self) -> Self {
		self.dynamic = true;
		self
	}

	pub(crate) const fn with_evalgate(mut self) -> Self {
		self.evalgate = true;
		self
	}

	pub(crate) fn with_prelude(mut self, helpers: impl IntoIterator<Item = Str>) -> Self {
		self.prelude.extend(helpers);
		self
	}

	pub(super) fn allows(&self, name: &str) -> bool {
		if let Some(helper) = name.strip_prefix(PRELUDE_PREFIX) {
			return self
				.prelude
				.iter()
				.any(|allowed| allowed.as_str() == helper);
		}
		match name {
			COMPLETION => self.completion,
			AGENT => self.agent,
			WORKPOOL => self.workpool,
			CONCURRENCY => self.concurrency,
			BUDGET => self.budget,
			DYN => self.dynamic,
			EVALGATE => self.evalgate,
			_ => self.tools.iter().any(|tool| tool.as_str() == name),
		}
	}

	pub(super) fn allowed_names(&self) -> Vec<Str> {
		let mut names = self.tools.iter().cloned().collect::<Vec<_>>();
		names.extend(
			self
				.prelude
				.iter()
				.map(|helper| sf!("{PRELUDE_PREFIX}{helper}")),
		);
		if self.completion {
			names.push(sf!(COMPLETION));
		}
		if self.agent {
			names.push(sf!(AGENT));
		}
		if self.workpool {
			names.push(sf!(WORKPOOL));
		}
		if self.concurrency {
			names.push(sf!(CONCURRENCY));
		}
		if self.budget {
			names.push(sf!(BUDGET));
		}
		if self.dynamic {
			names.push(sf!(DYN));
		}
		if self.evalgate {
			names.push(sf!(EVALGATE));
		}
		names
	}

	pub(super) fn from_allowed_names(names: impl IntoIterator<Item = Str>) -> Self {
		let mut capabilities = Self::default();
		for name in names {
			if let Some(helper) = name.strip_prefix(PRELUDE_PREFIX) {
				capabilities.prelude.insert(Str::new(helper));
				continue;
			}
			match name.as_str() {
				COMPLETION => capabilities.completion = true,
				AGENT => capabilities.agent = true,
				WORKPOOL => capabilities.workpool = true,
				CONCURRENCY => capabilities.concurrency = true,
				BUDGET => capabilities.budget = true,
				DYN => capabilities.dynamic = true,
				EVALGATE => capabilities.evalgate = true,
				_ => {
					capabilities.tools.insert(name);
				},
			}
		}
		capabilities
	}
}

#[derive(Clone)]
pub struct BridgeGrant {
	session:    Str,
	run:        Str,
	token:      SecretString,
	generation: Ulid,
}

impl fmt::Debug for BridgeGrant {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("BridgeGrant")
			.field("session", &self.session)
			.field("run", &self.run)
			.field("token", &"[REDACTED]")
			.field("generation", &self.generation)
			.finish()
	}
}

/// Cold worker-IPC boundary for extension-provided prelude helpers.
#[async_trait]
pub trait PreludeInvoker: Send + Sync {
	/// Invokes one revision-pinned helper with signature-bound arguments.
	async fn invoke(&self, name: &str, rev: &str, args: Value) -> Result<Value, BridgeHostError>;
}

#[async_trait]
pub(super) trait ChildBridgeTransport: Send + Sync {
	fn capabilities(&self) -> BridgeCapabilities;
	async fn call(
		&self,
		name: &str,
		args: Value,
		progress: &dyn BridgeProgressSink,
	) -> Result<Value, BridgeHostError>;
}

struct Registration {
	grant:        BridgeGrant,
	capabilities: BridgeCapabilities,
	host:         Arc<dyn BridgeHost>,
	timeout:      TimeoutHandle,
}

struct DispatcherInner {
	registrations: Mutex<BTreeMap<(Str, Str), Registration>>,
}

/// Cloneable dispatcher for generation-fenced eval bridge registrations.
///
/// Registrations remain live through their separate registration leases;
/// cloning this handle only shares access to the routing table and does not
/// extend a registration's lifetime.
#[derive(Clone)]
pub struct BridgeDispatcher {
	inner: Arc<DispatcherInner>,
}

impl BridgeDispatcher {
	pub(crate) fn new() -> Self {
		Self { inner: Arc::new(DispatcherInner { registrations: Mutex::new(BTreeMap::new()) }) }
	}

	pub(crate) fn register(
		&self,
		session: Str,
		run: Str,
		capabilities: BridgeCapabilities,
		host: Arc<dyn BridgeHost>,
		timeout: TimeoutHandle,
	) -> Result<BridgeRegistration, BridgeCallError> {
		if session.is_empty() || run.is_empty() {
			return Err(BridgeCallError::InvalidRegistration);
		}
		let key = (session.clone(), run.clone());
		let mut registrations = self.inner.registrations.lock();
		if registrations.contains_key(&key) {
			return Err(BridgeCallError::AlreadyRegistered { session, run });
		}
		let grant = BridgeGrant {
			session,
			run,
			token: SecretString::from(Ulid::generate().to_string()),
			generation: Ulid::generate(),
		};
		registrations.insert(key, Registration {
			grant: grant.clone(),
			capabilities: capabilities.clone(),
			host,
			timeout,
		});
		drop(registrations);
		Ok(BridgeRegistration {
			lease: Arc::new(RegistrationLease { dispatcher: self.clone(), grant, capabilities }),
		})
	}

	async fn dispatch(
		&self,
		grant: &BridgeGrant,
		name: &str,
		args: Value,
		progress: &dyn BridgeProgressSink,
	) -> Result<Value, BridgeCallError> {
		let (host, timeout) = {
			let registrations = self.inner.registrations.lock();
			let entry = registrations
				.get(&(grant.session.clone(), grant.run.clone()))
				.ok_or_else(|| BridgeCallError::NoActiveSession {
					session: grant.session.clone(),
					run:     grant.run.clone(),
				})?;
			if entry.grant.generation != grant.generation
				|| entry.grant.token.expose_secret() != grant.token.expose_secret()
			{
				return Err(BridgeCallError::AuthenticationFailed);
			}
			if !entry.capabilities.allows(name) {
				return Err(BridgeCallError::CapabilityDenied { name: Str::from(name) });
			}
			(Arc::clone(&entry.host), entry.timeout.clone())
		};

		timeout
			.host_wait(host.call(name, args, progress))
			.await
			.map_err(BridgeCallError::host)
	}

	fn unregister(&self, grant: &BridgeGrant) {
		let key = (grant.session.clone(), grant.run.clone());
		let mut registrations = self.inner.registrations.lock();
		if registrations
			.get(&key)
			.is_some_and(|entry| entry.grant.generation == grant.generation)
		{
			registrations.remove(&key);
		}
	}
}

#[must_use]
struct RegistrationLease {
	dispatcher:   BridgeDispatcher,
	grant:        BridgeGrant,
	capabilities: BridgeCapabilities,
}

impl Drop for RegistrationLease {
	fn drop(&mut self) {
		self.dispatcher.unregister(&self.grant);
	}
}

pub struct BridgeRegistration {
	lease: Arc<RegistrationLease>,
}

impl BridgeRegistration {
	pub(crate) fn client(&self) -> BridgeClient {
		BridgeClient {
			dispatcher: self.lease.dispatcher.clone(),
			grant:      self.lease.grant.clone(),
			abort:      None,
			_lease:     Arc::clone(&self.lease),
		}
	}
}

#[derive(Default)]
struct CellAbort {
	active: Mutex<Option<(Bytes, CancellationToken)>>,
}

impl CellAbort {
	fn begin(&self, cell_id: &Bytes) {
		let stale = self
			.active
			.lock()
			.replace((cell_id.clone(), CancellationToken::new()));
		if let Some((_, stale)) = stale {
			stale.cancel();
		}
	}

	fn end(&self, cell_id: &Bytes) {
		let mut active = self.active.lock();
		if active
			.as_ref()
			.is_some_and(|(current, _)| current == cell_id)
			&& let Some((_, token)) = active.take()
		{
			token.cancel();
		}
	}

	fn cancel(&self, cell_id: &Bytes) {
		let token = self
			.active
			.lock()
			.as_ref()
			.filter(|(current, _)| current == cell_id)
			.map(|(_, token)| token.clone());
		if let Some(token) = token {
			token.cancel();
		}
	}

	fn cancel_active(&self) {
		let active = self.active.lock().take();
		if let Some((_, token)) = active {
			token.cancel();
		}
	}

	fn token(&self) -> Option<CancellationToken> {
		self.active.lock().as_ref().map(|(_, token)| token.clone())
	}
}

#[derive(Clone)]
pub struct BridgeClient {
	dispatcher: BridgeDispatcher,
	grant:      BridgeGrant,
	abort:      Option<Arc<CellAbort>>,
	_lease:     Arc<RegistrationLease>,
}

impl BridgeClient {
	pub(crate) async fn call_with_progress(
		&self,
		name: &str,
		args: Value,
		progress: &dyn BridgeProgressSink,
	) -> Result<Value, BridgeCallError> {
		let Some(abort) = &self.abort else {
			return self
				.dispatcher
				.dispatch(&self.grant, name, args, progress)
				.await;
		};
		let token = abort.token().ok_or(BridgeCallError::NoActiveCell)?;
		tokio::select! {
			result = self.dispatcher.dispatch(&self.grant, name, args, progress) => result,
			() = token.cancelled() => Err(BridgeCallError::CellCancelled),
		}
	}

	fn with_abort(mut self, abort: Arc<CellAbort>) -> Self {
		self.abort = Some(abort);
		self
	}

	fn session(&self) -> &str {
		self.grant.session.as_str()
	}

	fn allowed_names(&self) -> Vec<Str> {
		self._lease.capabilities.allowed_names()
	}

	fn revoke(&self) {
		self.dispatcher.unregister(&self.grant);
	}
}

#[derive(Debug, Error)]
pub enum BridgeCallError {
	#[error("eval bridge registration requires non-empty session and run ids")]
	InvalidRegistration,
	#[error("eval bridge session is already registered: {session}:{run}")]
	AlreadyRegistered { session: Str, run: Str },
	#[error("No active Python tool bridge session: {session}:{run}")]
	NoActiveSession { session: Str, run: Str },
	#[error("eval bridge authentication failed")]
	AuthenticationFailed,
	#[error("eval bridge call has no active cell")]
	NoActiveCell,
	#[error("eval bridge host call cancelled")]
	CellCancelled,
	#[error("bridge capability denied: {name}")]
	CapabilityDenied { name: Str },
	#[error("{0}")]
	Host(#[source] BridgeHostError),
}

// `BridgeHostError` is not `Eq`; rendered text is the stable comparison the
// bridge tests assert on.
impl PartialEq for BridgeCallError {
	fn eq(&self, other: &Self) -> bool {
		self.to_string() == other.to_string()
	}
}

impl Eq for BridgeCallError {}

impl BridgeCallError {
	/// Constructs a host-call failure from the typed host error.
	fn host(cause: BridgeHostError) -> Self {
		Self::Host(cause)
	}
}

/// One request to the reserved `__dyn__` discovery bridge. Eval gets list,
/// search and help only; a device call is not a request shape.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum DynRequest {
	List,
	Search { query: String },
	Help { name: String },
}

/// One device in the session catalog. `list_only` devices are listed and
/// described but never invoked from Eval.
#[derive(Debug, Serialize)]
struct DynDevice {
	name:      String,
	summary:   String,
	place:     String,
	list_only: bool,
}

/// Help for one device: its summary, Eval call policy and complete JSON Schema.
#[derive(Debug, Serialize)]
struct DynHelp {
	name:      String,
	summary:   String,
	place:     String,
	list_only: bool,
	schema:    Value,
}

/// Reply shapes for `__dyn__`: list and search return devices, help returns
/// one.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum DynReply {
	Devices { devices: Vec<DynDevice> },
	Help(DynHelp),
}

fn dyn_place(route: &ToolRoute) -> String {
	match route {
		ToolRoute::Native => "env".to_owned(),
		ToolRoute::Remote => "remote".to_owned(),
		ToolRoute::Worker { name, .. } => format!("worker:{name}"),
	}
}

fn dyn_devices(
	registry: &Registry,
	keep: impl Fn(&omp_tool::MountedDevice<'_>) -> bool,
) -> Result<DynReply, BridgeHostError> {
	let mut devices = Vec::new();
	for device in registry.devices().filter(|device| keep(device)) {
		devices.push(DynDevice {
			name:      device.name.to_string(),
			summary:   device.summary.to_string(),
			place:     dyn_place(device.route),
			list_only: registry
				.list_only(device.name.as_str())
				.map_err(registry_error)?,
		});
	}
	devices.sort_by(|left, right| left.name.cmp(&right.name));
	Ok(DynReply::Devices { devices })
}

fn dyn_catalog(registry: &Registry, request: DynRequest) -> Result<DynReply, BridgeHostError> {
	match request {
		DynRequest::List => dyn_devices(registry, |_| true),
		DynRequest::Search { query } => {
			let needle = query.trim().to_lowercase();
			if needle.is_empty() {
				return Err(BridgeHostError::message("dyn search needs a non-empty query"));
			}
			dyn_devices(registry, |device| {
				device.name.as_str().to_lowercase().contains(&needle)
					|| device.summary.as_str().to_lowercase().contains(&needle)
			})
		},
		DynRequest::Help { name } => {
			let device = registry
				.devices()
				.find(|device| device.name.as_str() == name)
				.ok_or_else(|| {
					BridgeHostError::message(format!("Unknown device from py runtime: {name}"))
				})?;
			let schema: Value = serde_json::from_slice(device.schema).map_err(|error| {
				// lintx-allow: error-format render-once dyn message
				BridgeHostError::message(format!("device `{name}` has an invalid JSON schema: {error}"))
			})?;
			Ok(DynReply::Help(DynHelp {
				name: name.clone(),
				summary: device.summary.to_string(),
				place: dyn_place(device.route),
				list_only: registry.list_only(&name).map_err(registry_error)?,
				schema,
			}))
		},
	}
}

/// Adapter for the native tools in the exact environment registry. Privileged
/// names such as `__agent__` remain separate host capabilities and are never
/// silently translated into ordinary registry tools.
pub struct RegistryBridgeHost {
	registry: Arc<Registry>,
}

impl RegistryBridgeHost {
	pub(crate) const fn new(registry: Arc<Registry>) -> Self {
		Self { registry }
	}

	/// Runs exactly the revision that `identity` names, also when another
	/// claimant wins its name.
	async fn run(
		&self,
		identity: &ToolIdentity,
		mut args: Value,
		progress: &dyn BridgeProgressSink,
	) -> Result<Value, BridgeHostError> {
		let name = &identity.name;
		let tool = self
			.registry
			.claimed(identity)
			.ok_or_else(|| unknown_tool(name))?;
		// Owner decision 2026-12-11 (ADR 0058 C1 P1-5): a list-only entry (the
		// config device) is listed but never invoked from Eval.
		if tool.list_only() {
			return Err(BridgeHostError::message(format!(
				"Device tool from py runtime is list-only from Eval and cannot be invoked: {name}"
			)));
		}
		if !matches!(tool.route(), ToolRoute::Native) {
			return Err(BridgeHostError::message(format!(
				"Tool from py runtime is not available through the native eval bridge: {name}"
			)));
		}
		if let Some(object) = args.as_object_mut() {
			object.remove("i");
		}
		let raw = serde_json::to_string(&args)
			.map_err(|error| BridgeHostError::because("bridge arguments are not JSON", error))?;
		let (feed, params) = IncomingParams::channel();
		feed
			.arg_text(Str::from(raw.as_str()))
			.map_err(BridgeHostError::caused)?;
		feed
			.args_committed(Str::from(raw))
			.map_err(BridgeHostError::caused)?;
		let mut events = tool.invoke(params).map_err(registry_error)?;
		let mut diags = Vec::<Diag>::new();
		while let Some(event) = events.next().await {
			match event.map_err(registry_error)? {
				ErasedEv::Update(update) => {
					if let Ok(envelope) = serde_json::from_slice::<DiagEnvelope>(&update) {
						diags.push(envelope.diag);
						continue;
					}
					let update: Value = serde_json::from_slice(&update).map_err(|error| {
						BridgeHostError::because(
							format!("tool {name} returned invalid update JSON"),
							error,
						)
					})?;
					progress.progress(json!({ "op": "tool", "name": name, "update": update }))?;
				},
				ErasedEv::Done(ErasedOutcome::Detached(job)) => {
					let value = serde_json::to_value(job).map_err(BridgeHostError::caused)?;
					return attach_diags(value, diags);
				},
				ErasedEv::Done(ErasedOutcome::Done { verdict, .. }) => {
					let projected = self
						.registry
						.project_verdict(
							identity,
							&verdict,
							false,
							&PromptCaps::for_tool(
								CapsBase {
									maximum_parts:      u16::MAX,
									maximum_text_bytes: u32::MAX,
									media:              true,
									model_class:        ModelClass::Standard,
								},
								&identity.rev,
							),
						)
						.map_err(registry_error)?;
					let mut value = projected_parts(projected.parts.as_ref().to_vec())?;
					if projected.is_error {
						match &mut value {
							Value::Object(object) => {
								object.insert("hasError".to_owned(), Value::Bool(true));
							},
							_ => value = json!({ "text": value, "hasError": true }),
						}
					}
					return attach_diags(value, diags);
				},
			}
		}
		Err(BridgeHostError::message(format!("tool {name} ended without a terminal result")))
	}
}

fn unknown_tool(name: &str) -> BridgeHostError {
	BridgeHostError::message(format!("Unknown tool from py runtime: {name}"))
}

#[async_trait]
impl BridgeHost for RegistryBridgeHost {
	async fn call(
		&self,
		name: &str,
		args: Value,
		progress: &dyn BridgeProgressSink,
	) -> Result<Value, BridgeHostError> {
		let Some((name, rev)) = self.registry.live_identity(name) else {
			return Err(unknown_tool(name));
		};
		let identity = ToolIdentity { name: name.clone(), rev: rev.clone() };
		self.run(&identity, args, progress).await
	}
}

fn attach_diags(mut value: Value, diags: Vec<Diag>) -> Result<Value, BridgeHostError> {
	if diags.is_empty() {
		return Ok(value);
	}
	let diags = serde_json::to_value(diags).map_err(BridgeHostError::caused)?;
	match &mut value {
		Value::Object(object) => {
			object.insert("diags".to_owned(), diags);
		},
		_ => value = json!({ "result": value, "diags": diags }),
	}
	Ok(value)
}

fn runtime_snapshot(config: &EvalSessionConfig) -> RuntimeSnapshot {
	RuntimeSnapshot {
		cwd:          Some(config.cwd.clone()),
		managed_env:  [(sf!("OMP_EVAL_LOCAL_ROOTS"), config.local_roots_json.clone())]
			.into_iter()
			.collect(),
		restrictions: None,
	}
}

/// The rules for the calls of one cell ([`SessionBridgeHost::admit_nested`]),
/// whatever helper makes them.
struct CellRules<'a> {
	host:         &'a SessionBridgeHost,
	/// The roster of the invocation that started the cell.
	restrictions: Option<&'a ToolRestrictions>,
}

impl CallRules<BridgeHostError> for CellRules<'_> {
	fn check(&self, tool: &str, args: &Value) -> Result<(), BridgeHostError> {
		self.host.admit_nested(tool, args, self.restrictions)
	}
}

#[derive(Clone)]
struct RuntimeLease {
	binding_owner: Str,
	generation:    Ulid,
	parent:        Arc<dyn ParentSessionHost>,
}

/// Late-bound host used to break the registry/eval construction cycle.
///
/// The registry is immutable, while parent routes are revocable and keyed by
/// authenticated owner. A frozen runtime holds the exact parent selected for
/// that owner until the eval session is released.
pub struct SessionBridgeHost {
	registry:          OnceLock<Arc<Registry>>,
	/// Explicit per-tool approval overrides frozen at composition; a nested
	/// call to a tool resolved to `deny` is refused.
	approval:          OnceLock<Arc<BTreeMap<Str, ApprovalPolicy>>>,
	prelude:           OnceLock<(Arc<PreludeTable>, Arc<dyn PreludeInvoker>)>,
	parents:           ParentRegistry,
	/// A session was bound to this bridge. Its hooks judge nested calls, so a
	/// call without a live session is refused from then on.
	owned:             AtomicBool,
	runtime_snapshots: Mutex<BTreeMap<(Str, Bytes), RuntimeLease>>,
}

fn revoked() -> BridgeHostError {
	BridgeHostError::message("eval bridge parent lease was revoked")
}

impl SessionBridgeHost {
	pub(crate) fn new() -> Self {
		Self {
			registry:          OnceLock::new(),
			approval:          OnceLock::new(),
			prelude:           OnceLock::new(),
			parents:           ParentRegistry::new(),
			owned:             AtomicBool::new(false),
			runtime_snapshots: Mutex::new(BTreeMap::new()),
		}
	}

	pub(crate) fn bind_registry(&self, registry: Arc<Registry>) -> Result<(), BridgeHostError> {
		self
			.registry
			.set(registry)
			.map_err(|_| BridgeHostError::message("eval bridge registry is already bound"))
	}

	/// Binds the explicit per-tool approval overrides (`sv_tools_approval`)
	/// nested native calls obey. Only `deny` is enforced here: nested calls
	/// never prompt (the eval invocation's own admission is the prompt).
	pub(crate) fn bind_approval_overrides(
		&self,
		overrides: BTreeMap<Str, ApprovalPolicy>,
	) -> Result<(), BridgeHostError> {
		self
			.approval
			.set(Arc::new(overrides))
			.map_err(|_| BridgeHostError::message("eval bridge approval policy is already bound"))
	}

	/// Admits one nested native tool call: an explicit per-tool `deny`
	/// refuses it, then the calling invocation's roster restrictions apply.
	/// Never prompts.
	fn admit_nested(
		&self,
		name: &str,
		args: &Value,
		restrictions: Option<&ToolRestrictions>,
	) -> Result<(), BridgeHostError> {
		if self
			.approval
			.get()
			.and_then(|overrides| overrides.get(name))
			.is_some_and(|policy| *policy == ApprovalPolicy::Deny)
		{
			tracing::info!(tool = name, "eval bridge refused a nested call denied by approval policy");
			return Err(BridgeHostError::ApprovalDenied { tool: Str::new(name) });
		}
		if let Some(restrictions) = restrictions
			&& let Err(denial) = restrictions.check_call(name, args)
		{
			tracing::info!(tool = name, rule = %denial.rule(), "eval bridge refused a restricted nested call");
			return Err(BridgeHostError::RosterRestricted(denial));
		}
		Ok(())
	}

	/// Runs one nested call against the bound native registry, if it may run.
	///
	/// The session that owns the cell decides ([`ParentSessionHost`]): this
	/// environment's rules first, then the session's mandatory hooks. A bare
	/// in-process bridge, to which no session was ever bound, has only the
	/// rules.
	async fn call_native(
		&self,
		name: &str,
		mut args: Value,
		lease: Option<&RuntimeLease>,
		restrictions: Option<&ToolRestrictions>,
		progress: &dyn BridgeProgressSink,
	) -> Result<Value, BridgeHostError> {
		let registry = self
			.registry
			.get()
			.ok_or_else(|| BridgeHostError::message("eval bridge registry is not bound"))?;
		// The prelude's own marker is not an argument of the tool: the hooks see
		// what the tool gets.
		if let Some(object) = args.as_object_mut() {
			object.remove("i");
		}
		// An unknown name reaches no hook and no tool.
		let identity = registry
			.live_identity(name)
			.map(|(name, rev)| ToolIdentity { name: name.clone(), rev: rev.clone() });
		let (identity, args) = match (lease, identity) {
			(Some(lease), Some(identity)) => {
				let (identity, args) = lease
					.parent
					.authorize_call(identity, args, &CellRules { host: self, restrictions })
					.await?;
				// The session can have ended while its hooks ran.
				self.check_lease(lease)?;
				(identity, args)
			},
			(None, _) if self.owned.load(Ordering::Acquire) => return Err(revoked()),
			(_, identity) => {
				// The rules know a tool by its bare name.
				let known = identity
					.as_ref()
					.map_or(name, |identity| identity.name.as_str());
				self.admit_nested(known, &args, restrictions)?;
				(identity.ok_or_else(|| unknown_tool(name))?, args)
			},
		};
		// The name alone would select its winning claimant, which can be another
		// one than the hooks judged.
		RegistryBridgeHost::new(Arc::clone(registry))
			.run(&identity, args, progress)
			.await
	}

	fn check_lease(&self, lease: &RuntimeLease) -> Result<(), BridgeHostError> {
		self
			.parents
			.generation_matches(lease.binding_owner.as_str(), lease.generation)
			.then_some(())
			.ok_or_else(revoked)
	}

	/// Holds agents that a cell starts without the `task` tool to the rules and
	/// the hooks for that tool, with the arguments of that tool
	/// ([`AgentStart`]). The host's own spawn policy still applies.
	async fn judge_spawn(
		&self,
		lease: &RuntimeLease,
		start: AgentStart,
		args: Value,
		restrictions: Option<&ToolRestrictions>,
	) -> Result<Value, BridgeHostError> {
		let task = ToolIdentity {
			name: Str::new_static(TASK),
			rev:  self
				.registry
				.get()
				.and_then(|registry| registry.live_identity(TASK))
				.map_or(Rev { family: Str::default(), n: 0 }, |(_, rev)| rev.clone()),
		};
		let (judged, args) = lease
			.parent
			.authorize_call(task, args, &CellRules { host: self, restrictions })
			.await?;
		self.check_lease(lease)?;
		if judged.name != TASK {
			return Err(BridgeHostError::message("a hook replaced an agent start with another tool"));
		}
		start.into_args(args)
	}

	pub(crate) fn bind_prelude(
		&self,
		table: Arc<PreludeTable>,
		invoker: Arc<dyn PreludeInvoker>,
	) -> Result<(), BridgeHostError> {
		self
			.prelude
			.set((table, invoker))
			.map_err(|_| BridgeHostError::message("eval bridge prelude is already bound"))
	}

	/// Binds a parent session scoped to its exact SDK owner.
	///
	/// Eval runs presenting any other owner id are rejected, preventing
	/// sequential or concurrent embedders from routing cells through the wrong
	/// parent.
	pub(crate) fn bind_sdk_parent(
		&self,
		owner: Str,
		parent: Arc<dyn ParentSessionHost>,
	) -> Result<ParentBindingLease, BridgeHostError> {
		let lease = self.parents.bind(owner, parent)?;
		self.owned.store(true, Ordering::Release);
		Ok(lease)
	}

	fn parent_for(
		&self,
		owner: &str,
	) -> Result<(Str, Ulid, Arc<dyn ParentSessionHost>), BridgeHostError> {
		self.parents.parent_for(owner)
	}

	pub(super) fn freeze_runtime(
		&self,
		owner: &str,
		session: &Bytes,
	) -> Result<RuntimeSnapshot, BridgeHostError> {
		let (binding_owner, generation, parent) = self.parent_for(owner)?;
		let config = parent.eval_session_config()?;
		self
			.runtime_snapshots
			.lock()
			.insert((Str::new(owner), session.clone()), RuntimeLease {
				binding_owner,
				generation,
				parent,
			});
		Ok(runtime_snapshot(&config))
	}

	pub(super) fn release_runtime(&self, owner: &str, session: &Bytes) {
		self
			.runtime_snapshots
			.lock()
			.remove(&(Str::new(owner), session.clone()));
	}

	pub(super) fn clear_runtimes(&self) {
		self.runtime_snapshots.lock().clear();
	}

	pub(super) fn capabilities(&self) -> Result<BridgeCapabilities, BridgeHostError> {
		let registry = self
			.registry
			.get()
			.ok_or_else(|| BridgeHostError::message("eval bridge registry is not bound"))?;
		let tools = registry
			.live_identities()
			.filter(|&(name, _)| {
				name.as_str() != "eval"
					&& registry
						.route(name.as_str())
						.is_ok_and(|route| matches!(route, ToolRoute::Native))
					&& registry
						.list_only(name.as_str())
						.is_ok_and(|list_only| !list_only)
			})
			.map(|(name, _)| name.clone());
		let capabilities = BridgeCapabilities::new(tools);
		let capabilities = if let Some((table, _)) = self.prelude.get() {
			capabilities.with_prelude(table.helpers().map(|helper| helper.name.clone()))
		} else {
			capabilities
		};
		let capabilities = capabilities.with_dyn();
		if self.parents.is_empty() {
			return Ok(capabilities);
		}
		let has_completion = self.parents.all(|parent| parent.completion_available());
		let has_agent = self.parents.all(|parent| parent.agent_available());
		let has_concurrency = self.parents.all(|parent| parent.concurrency_available());
		let has_budget = self.parents.all(|parent| parent.budget_available());
		let has_workpool = self.parents.all(|parent| parent.workpool_available());
		let capabilities = if has_completion {
			capabilities.with_completion()
		} else {
			capabilities
		};
		let capabilities = if has_agent {
			capabilities.with_agent()
		} else {
			capabilities
		};
		let capabilities = if has_concurrency {
			capabilities.with_concurrency()
		} else {
			capabilities
		};
		let capabilities = if has_budget {
			capabilities.with_budget()
		} else {
			capabilities
		};
		let capabilities = if self.parents.all(|parent| parent.evalgate_available()) {
			capabilities.with_evalgate()
		} else {
			capabilities
		};
		Ok(if has_workpool {
			capabilities.with_workpool()
		} else {
			capabilities
		})
	}

	pub(super) fn prelude_stubs(&self) -> Vec<PreludeStubWire> {
		self
			.prelude
			.get()
			.map_or_else(Vec::new, |(table, _)| table.helpers().map(PreludeStubWire::from).collect())
	}

	/// Dispatches one authenticated bridge call for `owner`'s eval session.
	/// `restrictions` are the roster restrictions of the invocation that
	/// started the calling cell; nested native calls obey them.
	pub(super) async fn call_for(
		&self,
		owner: &str,
		session: &Bytes,
		name: &str,
		args: Value,
		restrictions: Option<&ToolRestrictions>,
		progress: &dyn BridgeProgressSink,
	) -> Result<Value, BridgeHostError> {
		if let Some(helper_name) = name.strip_prefix(PRELUDE_PREFIX) {
			let (table, invoker) = self.prelude.get().ok_or_else(|| {
				BridgeHostError::message(sf!("unknown prelude helper: {helper_name}"))
			})?;
			let helper = table.get(helper_name).ok_or_else(|| {
				BridgeHostError::message(sf!("unknown prelude helper: {helper_name}"))
			})?;
			return invoker.invoke(helper_name, helper.rev.as_str(), args).await;
		}
		if name == DYN {
			return self.call_dyn(args);
		}
		let lease = self
			.runtime_snapshots
			.lock()
			.get(&(Str::new(owner), session.clone()))
			.cloned();
		let Some(lease) = lease else {
			// Bare in-process sessions carry no parent lease: registry-backed
			// native tools stay available while parent-scoped helpers fail with
			// their typed absence below.
			if matches!(name, COMPLETION | AGENT | WORKPOOL | CONCURRENCY | BUDGET | EVALGATE) {
				return Err(BridgeHostError::message(
					"eval bridge parent session is not bound for this owner",
				));
			}
			return self
				.call_native(name, args, None, restrictions, progress)
				.await;
		};
		self.check_lease(&lease)?;
		self
			.call_with_parent(&lease, name, args, restrictions, progress)
			.await
	}

	async fn call_with_parent(
		&self,
		lease: &RuntimeLease,
		name: &str,
		args: Value,
		restrictions: Option<&ToolRestrictions>,
		progress: &dyn BridgeProgressSink,
	) -> Result<Value, BridgeHostError> {
		let parent = &lease.parent;
		match name {
			COMPLETION => parent.completion(args, progress).await,
			AGENT => {
				let (start, args) = AgentStart::agent(args)?;
				let args = self.judge_spawn(lease, start, args, restrictions).await?;
				parent.agent(args, progress).await
			},
			WORKPOOL => {
				let (start, args) = AgentStart::workpool(args, parent.as_ref())?;
				let args = match start {
					Some(start) => self.judge_spawn(lease, start, args, restrictions).await?,
					None => args,
				};
				parent.workpool(args, progress).await
			},
			CONCURRENCY => parent.concurrency(args).await,
			BUDGET => parent.budget(args).await,
			EVALGATE => parent.evalgate(args).await,
			DYN => self.call_dyn(args),
			_ => {
				self
					.call_native(name, args, Some(lease), restrictions, progress)
					.await
			},
		}
	}
}

impl SessionBridgeHost {
	/// Serves the reserved `__dyn__` discovery bridge from the bound session
	/// registry. Only list, search and help exist; no device call is reachable.
	fn call_dyn(&self, args: Value) -> Result<Value, BridgeHostError> {
		let registry = self
			.registry
			.get()
			.ok_or_else(|| BridgeHostError::message("eval bridge registry is not bound"))?;
		let request = serde_json::from_value::<DynRequest>(args)
			// lintx-allow: error-format model-facing dyn message, rendered once at the bridge boundary
			.map_err(|error| BridgeHostError::message(format!("invalid dyn request: {error}")))?;
		serde_json::to_value(dyn_catalog(registry, request)?)
			// lintx-allow: error-format model-facing dyn message, rendered once at the bridge boundary
			.map_err(|error| BridgeHostError::message(format!("failed to encode dyn reply: {error}")))
	}
}

#[async_trait]
impl BridgeHost for SessionBridgeHost {
	async fn call(
		&self,
		name: &str,
		args: Value,
		progress: &dyn BridgeProgressSink,
	) -> Result<Value, BridgeHostError> {
		let (binding_owner, generation, parent) = self.parent_for("__unscoped_eval_bridge__")?;
		let lease = RuntimeLease { binding_owner, generation, parent };
		self
			.call_with_parent(&lease, name, args, None, progress)
			.await
	}
}

struct NamespaceBridge {
	abort:    Arc<CellAbort>,
	client:   BridgeClient,
	watchdog: TimeoutHandle,
}

struct NamespaceHost(Arc<dyn ChildBridgeTransport>);

impl NamespaceHost {
	fn capabilities(&self) -> BridgeCapabilities {
		self.0.capabilities()
	}
}

#[async_trait]
impl BridgeHost for NamespaceHost {
	async fn call(
		&self,
		name: &str,
		args: Value,
		progress: &dyn BridgeProgressSink,
	) -> Result<Value, BridgeHostError> {
		self.0.call(name, args, progress).await
	}
}

/// Installs namespace-local bridge grants and tracks cancellation per active
/// cell.
pub struct BridgeNamespaceInstaller {
	dispatcher: BridgeDispatcher,
	host:       Arc<NamespaceHost>,
	runtime:    Handle,
	stubs:      Vec<PreludeStubWire>,
	session:    Str,
	next_run:   AtomicU64,
	namespaces: Mutex<BTreeMap<usize, NamespaceBridge>>,
	cells:      Mutex<BTreeMap<Bytes, Arc<CellAbort>>>,
}

impl BridgeNamespaceInstaller {
	pub(super) fn new_child(
		host: Arc<dyn ChildBridgeTransport>,
		runtime: Handle,
		stubs: Vec<PreludeStubWire>,
	) -> Self {
		Self::with_host(Arc::new(NamespaceHost(host)), runtime, stubs)
	}

	fn with_host(host: Arc<NamespaceHost>, runtime: Handle, stubs: Vec<PreludeStubWire>) -> Self {
		Self {
			dispatcher: BridgeDispatcher::new(),
			host,
			runtime,
			stubs,
			session: Str::from(format!("envd-eval-{}", Ulid::generate())),
			next_run: AtomicU64::new(1),
			namespaces: Mutex::new(BTreeMap::new()),
			cells: Mutex::new(BTreeMap::new()),
		}
	}
}

impl NamespaceInstaller for BridgeNamespaceInstaller {
	fn install(&self, py: Python<'_>, globals: &Bound<'_, PyDict>) -> PyResult<()> {
		let run = Str::from(format!("namespace-{}", self.next_run.fetch_add(1, Ordering::Relaxed)));
		let capabilities = self.host.capabilities();
		let host: Arc<dyn BridgeHost> = self.host.clone();
		let watchdog = TimeoutHandle::new(None);
		let registration = self
			.dispatcher
			.register(self.session.clone(), run, capabilities, host, watchdog.clone())
			.map_err(py_error)?;
		let abort = Arc::new(CellAbort::default());
		let client = registration.client().with_abort(Arc::clone(&abort));
		install_python_bridge(py, globals, client.clone(), self.runtime.clone())?;
		install_python_prelude(py, globals)?;
		if !self.stubs.is_empty() {
			let encoded = serde_json::to_string(&self.stubs).map_err(py_error)?;
			let specs = PyModule::import(py, "json")?.call_method1("loads", (encoded,))?;
			let installer = globals
				.get_item("__omp_install_prelude_helpers__")?
				.ok_or_else(|| PyRuntimeError::new_err("Python prelude helper installer is missing"))?;
			installer.call1((specs,))?;
		}
		self
			.namespaces
			.lock()
			.insert(globals.as_ptr() as usize, NamespaceBridge { abort, client, watchdog });
		Ok(())
	}

	fn uninstall(&self, _py: Python<'_>, globals: &Bound<'_, PyDict>) -> PyResult<()> {
		let Some(namespace) = self.namespaces.lock().remove(&(globals.as_ptr() as usize)) else {
			return Ok(());
		};
		namespace.abort.cancel_active();
		namespace.watchdog.dispose();
		self
			.cells
			.lock()
			.retain(|_, abort| !Arc::ptr_eq(abort, &namespace.abort));
		namespace.client.revoke();
		Ok(())
	}

	fn begin_cell(
		&self,
		_py: Python<'_>,
		globals: &Bound<'_, PyDict>,
		cell_id: &Bytes,
		timeout: Option<Duration>,
	) -> PyResult<TimeoutHandle> {
		let state = self.namespaces.lock();
		let namespace = state.get(&(globals.as_ptr() as usize)).ok_or_else(|| {
			PyRuntimeError::new_err("eval namespace has no bridge cancellation scope")
		})?;
		let abort = Arc::clone(&namespace.abort);
		let watchdog = namespace.watchdog.clone();
		drop(state);
		watchdog.restart(timeout);
		let generation = watchdog.generation();
		let expiry = watchdog.clone();
		self.runtime.spawn(async move {
			expiry.expired().await;
			time::sleep(Duration::from_millis(25)).await;
			if expiry.is_current(generation) {
				process::exit(124);
			}
		});
		abort.begin(cell_id);
		let stale = self
			.cells
			.lock()
			.insert(cell_id.clone(), Arc::clone(&abort));
		if let Some(stale) = stale {
			stale.cancel(cell_id);
		}
		Ok(watchdog)
	}

	fn end_cell(
		&self,
		_py: Python<'_>,
		_globals: &Bound<'_, PyDict>,
		cell_id: &Bytes,
	) -> PyResult<()> {
		let abort = self.cells.lock().remove(cell_id);
		if let Some(abort) = abort {
			abort.end(cell_id);
		}
		Ok(())
	}

	fn cancel_cell(&self, cell_id: &Bytes) {
		let abort = self.cells.lock().get(cell_id).cloned();
		if let Some(abort) = abort {
			abort.cancel(cell_id);
		}
	}
}

fn registry_error(error: impl Display) -> BridgeHostError {
	BridgeHostError::message(error.to_string())
}

/// Converts a failure into a Python runtime error, rendering the cause once
/// at this model-facing fault boundary.
fn py_error(cause: impl Display) -> PyErr {
	PyRuntimeError::new_err(cause.to_string())
}

/// Converts a failed operation into a Python runtime error, rendering the
/// cause once at this model-facing fault boundary.
fn py_error_in(operation: impl Display, cause: impl Display) -> PyErr {
	PyRuntimeError::new_err(format!("{operation}: {cause}"))
}

fn projected_parts(parts: Vec<Part>) -> Result<Value, BridgeHostError> {
	let mut text = String::new();
	let mut json_parts: Vec<Value> = Vec::new();
	let mut blobs: Vec<Value> = Vec::new();
	for part in parts {
		match part {
			Part::Text { text: value } => text.push_str(value.as_str()),
			Part::Json { json } => {
				json_parts
					.push(serde_json::from_slice(&json).map_err(|error| {
						BridgeHostError::because("tool returned invalid JSON", error)
					})?);
			},
			Part::Blob { blob, alt } => blobs.push(json!({ "blob": blob, "alt": alt })),
		}
	}
	if json_parts.is_empty() && blobs.is_empty() {
		return Ok(Value::String(text));
	}
	Ok(json!({ "text": text, "json": json_parts, "blobs": blobs }))
}

struct PythonProgressSink {
	globals: Py<PyDict>,
	name:    Str,
}

impl BridgeProgressSink for PythonProgressSink {
	fn progress(&self, event: Value) -> Result<(), BridgeHostError> {
		let encoded = serde_json::to_string(&event).map_err(BridgeHostError::caused)?;
		Python::attach(|py| {
			let globals = self.globals.bind(py);
			let consumer = globals
				.get_item("__omp_consume_bridge_progress__")
				.map_err(BridgeHostError::caused)?
				.ok_or_else(|| {
					BridgeHostError::message("Python bridge progress consumer is missing")
				})?;
			let json_module = PyModule::import(py, "json").map_err(BridgeHostError::caused)?;
			let event = json_module
				.call_method1("loads", (encoded,))
				.map_err(BridgeHostError::caused)?;
			consumer
				.call1((self.name.as_str(), event))
				.map_err(BridgeHostError::caused)?;
			Ok(())
		})
	}
}

#[pyclass(frozen)]
struct PythonBridgeCallable {
	client:  BridgeClient,
	runtime: Handle,
	globals: Py<PyDict>,
}

#[pymethods]
impl PythonBridgeCallable {
	fn __call__<'py>(
		&self,
		py: Python<'py>,
		name: &str,
		args: &Bound<'py, PyAny>,
	) -> PyResult<Py<PyAny>> {
		let json_module = PyModule::import(py, "json")?;
		let encoded: String = json_module.call_method1("dumps", (args,))?.extract()?;
		let args = serde_json::from_str(&encoded)
			.map_err(|error| py_error_in("bridge arguments are not JSON", error))?;
		let progress =
			PythonProgressSink { globals: self.globals.clone_ref(py), name: Str::new(name) };
		let value = py
			.detach(|| {
				self
					.runtime
					.block_on(self.client.call_with_progress(name, args, &progress))
			})
			.map_err(py_error)?;
		let encoded = serde_json::to_string(&value)
			.map_err(|error| py_error_in("bridge result is not JSON", error))?;
		Ok(json_module.call_method1("loads", (encoded,))?.unbind())
	}
}

/// Installs the authenticated direct bridge callable in one persistent Python
/// namespace. The callable owns a single session/run grant; Python code cannot
/// supply or swap credentials.
pub fn install_python_bridge(
	py: Python<'_>,
	globals: &Bound<'_, PyDict>,
	client: BridgeClient,
	runtime: Handle,
) -> PyResult<()> {
	globals.set_item("__omp_bridge_session__", client.session())?;
	let allowed_names = client.allowed_names();
	globals.set_item(
		"__omp_bridge_capabilities__",
		allowed_names.iter().map(Str::as_str).collect::<Vec<_>>(),
	)?;
	globals.set_item(
		"__omp_bridge_call__",
		Py::new(py, PythonBridgeCallable { client, runtime, globals: globals.clone().unbind() })?,
	)
}

/// Loads the normative helper prelude once into a persistent namespace.
pub fn install_python_prelude(py: Python<'_>, globals: &Bound<'_, PyDict>) -> PyResult<()> {
	let source = CString::new(PYTHON_PRELUDE)
		.map_err(|_| PyRuntimeError::new_err("embedded Python prelude contains a NUL byte"))?;
	py.run(source.as_c_str(), Some(globals), Some(globals))
}

#[cfg(test)]
mod tests {
	use std::{
		path::PathBuf,
		sync::{
			Arc,
			atomic::{AtomicUsize, Ordering},
		},
	};

	use async_stream::stream;
	use futures::Stream;
	use omp_contract::eval_bridge::WorkpoolTerms;
	use omp_tool::{
		Claims, Constraint, DiagKind, Effects, Ev, Precedence, Presentation, Rev, Tool, ToolSpec,
		ToolTerminal, Unit,
	};
	use serde::{Deserialize, Deserializer, Serialize, ser};

	use super::*;

	struct RecordingHost {
		calls: AtomicUsize,
		fail:  bool,
	}

	#[async_trait]
	impl BridgeHost for RecordingHost {
		async fn call(
			&self,
			name: &str,
			args: Value,
			_progress: &dyn BridgeProgressSink,
		) -> Result<Value, BridgeHostError> {
			self.calls.fetch_add(1, Ordering::Relaxed);
			if self.fail {
				return Err(BridgeHostError::message("host exploded"));
			}
			Ok(json!({ "name": name, "args": args }))
		}
	}
	struct RecordingPrelude {
		calls: Mutex<Vec<(Str, Str, Value)>>,
	}

	#[async_trait]
	impl PreludeInvoker for RecordingPrelude {
		async fn invoke(&self, name: &str, rev: &str, args: Value) -> Result<Value, BridgeHostError> {
			self
				.calls
				.lock()
				.push((Str::new(name), Str::new(rev), args.clone()));
			Ok(args)
		}
	}

	struct RecordingParent {
		calls:    AtomicUsize,
		releases: AtomicUsize,
	}

	impl RecordingParent {
		fn response(&self, operation: &str, args: Value) -> Value {
			self.calls.fetch_add(1, Ordering::Relaxed);
			json!({ "operation": operation, "args": args })
		}
	}

	#[async_trait]
	impl ParentSessionHost for RecordingParent {
		async fn authorize_call(
			&self,
			identity: omp_tool::ToolIdentity,
			args: Value,
			rules: &omp_contract::eval_bridge::NestedRules<'_>,
		) -> Result<(omp_tool::ToolIdentity, Value), BridgeHostError> {
			rules.check(identity.name.as_str(), &args)?;
			Ok((identity, args))
		}

		fn eval_session_config(&self) -> Result<EvalSessionConfig, BridgeHostError> {
			Ok(EvalSessionConfig {
				cwd:              PathBuf::from("/runtime"),
				local_roots_json: Some(Str::new_static(r#"{"local":"/runtime/local"}"#)),
			})
		}

		fn release_eval_owner(&self) {
			self.releases.fetch_add(1, Ordering::Relaxed);
		}

		async fn completion(
			&self,
			args: Value,
			_progress: &dyn BridgeProgressSink,
		) -> Result<Value, BridgeHostError> {
			Ok(self.response("completion", args))
		}

		async fn agent(
			&self,
			args: Value,
			_progress: &dyn BridgeProgressSink,
		) -> Result<Value, BridgeHostError> {
			Ok(self.response("agent", args))
		}

		fn workpool_available(&self) -> bool {
			true
		}

		async fn workpool(
			&self,
			args: Value,
			_progress: &dyn BridgeProgressSink,
		) -> Result<Value, BridgeHostError> {
			Ok(self.response("workpool", args))
		}

		async fn concurrency(&self, args: Value) -> Result<Value, BridgeHostError> {
			Ok(self.response("concurrency", args))
		}

		async fn budget(&self, args: Value) -> Result<Value, BridgeHostError> {
			Ok(self.response("budget", args))
		}
	}

	enum ProbeUpdate {
		Value(Value),
		Invalid,
	}

	impl Serialize for ProbeUpdate {
		fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
			match self {
				Self::Value(value) => value.serialize(serializer),
				Self::Invalid => Err(<S::Error as ser::Error>::custom("invalid probe update")),
			}
		}
	}

	impl<'de> Deserialize<'de> for ProbeUpdate {
		fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
			Value::deserialize(deserializer).map(Self::Value)
		}
	}

	struct StreamingProbe {
		spec:    ToolSpec,
		invalid: bool,
	}

	impl StreamingProbe {
		fn new(name: &'static str, invalid: bool) -> Self {
			Self {
				spec: ToolSpec {
					name:            sf!(name),
					rev:             Rev { family: Str::default(), n: 1 },
					description:     sf!("eval bridge update probe"),
					schema:          Bytes::from_static(
						br#"{"type":"object","additionalProperties":false}"#,
					),
					constraint:      Constraint::None,
					effects:         Effects::empty(),
					confinement:     omp_tool::Confinement::Host,
					projection_code: [0; 32],
				},
				invalid,
			}
		}
	}

	impl Tool for StreamingProbe {
		type Fault = Value;
		type Params = Value;
		type Payload = Value;
		type Update = ProbeUpdate;

		fn spec(&self) -> &ToolSpec {
			&self.spec
		}

		fn call<'c>(
			&'c self,
			mut params: IncomingParams<'c>,
		) -> impl Stream<Item = Ev<Self::Update, Self::Payload, Self::Fault>> + Send + 'c {
			stream! {
				params.whole::<Value>().await.expect("probe arguments");
				params.committed().await.expect("probe commitment");
				if self.invalid {
					yield Ev::Update(ProbeUpdate::Invalid);
				} else {
					yield Ev::Update(ProbeUpdate::Value(json!({"step": 1})));
					yield Ev::Diag(
						Diag::info(DiagKind::Pagination, "more results")
							.continuation("skip=2")
							.omitted(3, Unit::Items),
					);
					yield Ev::Update(ProbeUpdate::Value(json!({"step": 2})));
				}
				yield Ev::Done(ToolTerminal::Done {
					result: Ok(json!({"terminal": "done"})),
					useless: false,
				});
			}
		}

		fn prompt(
			&self,
			view: Result<&Self::Payload, &Self::Fault>,
			_caps: &PromptCaps,
		) -> Vec<Part> {
			let value = match view {
				Ok(value) => value["terminal"].as_str().unwrap_or("missing"),
				Err(_) => "fault",
			};
			vec![Part::Text { text: Str::from(value) }]
		}
	}

	fn dispatcher() -> BridgeDispatcher {
		BridgeDispatcher::new()
	}

	#[test]
	fn prelude_capabilities_round_trip_through_init_names() {
		let capabilities =
			BridgeCapabilities::new([sf!("read")]).with_prelude([sf!("merge_patches")]);
		assert_eq!(
			BridgeCapabilities::from_allowed_names(capabilities.allowed_names()),
			capabilities
		);
		assert!(capabilities.allows("__prelude__:merge_patches"));
		assert!(!capabilities.allows("__prelude__:denied_helper"));
	}
	#[tokio::test]
	async fn prelude_dispatch_does_not_require_a_parent_runtime_lease() {
		let mut table = PreludeTable::new();
		table.insert(PreludeHelper::new(
			sf!("merge_patches"),
			sf!("prelude.1"),
			Str::default(),
			Str::default(),
			Vec::new(),
		));
		let invoker = Arc::new(RecordingPrelude { calls: Mutex::new(Vec::new()) });
		let host = SessionBridgeHost::new();
		host
			.bind_prelude(Arc::new(table), invoker.clone())
			.expect("bind prelude");
		let args = json!({ "patches": ["a"] });
		assert_eq!(
			host
				.call_for(
					"unbound-owner",
					&Bytes::from_static(b"unbound-session"),
					"__prelude__:merge_patches",
					args.clone(),
					None,
					&NoopBridgeProgress,
				)
				.await
				.expect("invoke prelude without a parent"),
			args
		);
		assert_eq!(invoker.calls.lock().as_slice(), &[(
			sf!("merge_patches"),
			sf!("prelude.1"),
			json!({ "patches": ["a"] }),
		)]);
	}

	#[test]
	fn helper_signatures_render_json_defaults_as_python_literals() {
		let helper = PreludeHelper::new(
			sf!("merge_patches"),
			sf!("prelude.1"),
			Str::default(),
			Str::default(),
			vec![
				PreludeParamStub {
					name:         sf!("enabled"),
					kind:         PreludeParamKind::PositionalOrKeyword,
					default_json: Some(sf!("true")),
					annotation:   None,
				},
				PreludeParamStub {
					name:         sf!("options"),
					kind:         PreludeParamKind::KeywordOnly,
					default_json: Some(Str::from(r#"[null,{"ready":false}]"#)),
					annotation:   None,
				},
			],
		);
		assert_eq!(
			helper.signature,
			r#"merge_patches(enabled=True, *, options=[None, {"ready": False}])"#
		);
	}

	#[tokio::test]
	async fn authenticates_and_scopes_calls() {
		let dispatcher = dispatcher();
		let host = Arc::new(RecordingHost { calls: AtomicUsize::new(0), fail: false });
		let registration = dispatcher
			.register(
				sf!("session"),
				sf!("run"),
				BridgeCapabilities::new([sf!("read")]).with_budget(),
				host.clone(),
				TimeoutHandle::new(None),
			)
			.expect("register bridge");
		let client = registration.client();
		assert_eq!(
			client
				.call_with_progress("read", json!({ "path": "x" }), &NoopBridgeProgress)
				.await
				.expect("allowed call"),
			json!({ "name": "read", "args": { "path": "x" } })
		);
		assert_eq!(host.calls.load(Ordering::Relaxed), 1);
		assert_eq!(
			client
				.call_with_progress("write", json!({}), &NoopBridgeProgress)
				.await,
			Err(BridgeCallError::CapabilityDenied { name: sf!("write") })
		);
		assert_eq!(host.calls.load(Ordering::Relaxed), 1, "denied calls never reach host");
	}

	#[tokio::test]
	async fn rejects_tampered_grants_and_keeps_registration_alive_with_the_client() {
		let dispatcher = dispatcher();
		let host = Arc::new(RecordingHost { calls: AtomicUsize::new(0), fail: false });
		let registration = dispatcher
			.register(
				sf!("session"),
				sf!("run"),
				BridgeCapabilities::new([sf!("read")]),
				host,
				TimeoutHandle::new(None),
			)
			.expect("register bridge");
		let client = registration.client();
		let mut forged = client.clone();
		forged.grant.token = SecretString::from("wrong".to_owned());
		assert_eq!(
			forged
				.call_with_progress("read", json!({}), &NoopBridgeProgress)
				.await,
			Err(BridgeCallError::AuthenticationFailed)
		);
		drop(registration);
		assert!(
			client
				.call_with_progress("read", json!({}), &NoopBridgeProgress)
				.await
				.is_ok()
		);
		assert_eq!(dispatcher.inner.registrations.lock().len(), 1);
		drop(client);
		drop(forged);
		assert!(dispatcher.inner.registrations.lock().is_empty());
	}

	struct TestChildTransport;

	#[async_trait]
	impl ChildBridgeTransport for TestChildTransport {
		fn capabilities(&self) -> BridgeCapabilities {
			BridgeCapabilities::new([])
		}

		async fn call(
			&self,
			_name: &str,
			_args: Value,
			_progress: &dyn BridgeProgressSink,
		) -> Result<Value, BridgeHostError> {
			Ok(Value::Null)
		}
	}

	#[tokio::test]
	async fn cancelling_one_worker_cell_does_not_cancel_another_namespace() {
		let installer = BridgeNamespaceInstaller::new_child(
			Arc::new(TestChildTransport),
			Handle::current(),
			Vec::new(),
		);
		let first_id = Bytes::from_static(b"session-a:cell-1");
		let second_id = Bytes::from_static(b"session-b:cell-2");
		let first = Arc::new(CellAbort::default());
		let second = Arc::new(CellAbort::default());
		first.begin(&first_id);
		second.begin(&second_id);
		let first_token = first.token().expect("first token");
		let second_token = second.token().expect("second token");
		installer.cells.lock().insert(first_id.clone(), first);
		installer.cells.lock().insert(second_id.clone(), second);

		NamespaceInstaller::cancel_cell(&installer, &first_id);
		assert!(first_token.is_cancelled());
		assert!(!second_token.is_cancelled(), "another worker's host call remains active");
		NamespaceInstaller::cancel_cell(&installer, &second_id);
		assert!(second_token.is_cancelled());
	}

	#[tokio::test]
	async fn propagates_host_errors() {
		let dispatcher = dispatcher();
		let registration = dispatcher
			.register(
				sf!("session"),
				sf!("run"),
				BridgeCapabilities::new([sf!("read")]),
				Arc::new(RecordingHost { calls: AtomicUsize::new(0), fail: true }),
				TimeoutHandle::new(None),
			)
			.expect("register bridge");
		assert_eq!(
			registration
				.client()
				.call_with_progress("read", json!({}), &NoopBridgeProgress)
				.await,
			Err(BridgeCallError::Host(BridgeHostError::message("host exploded")))
		);
	}

	#[test]
	fn runtime_snapshots_are_keyed_by_owner_and_eval_session() {
		let parent =
			Arc::new(RecordingParent { calls: AtomicUsize::new(0), releases: AtomicUsize::new(0) });
		let host = SessionBridgeHost::new();
		let _binding = host
			.bind_sdk_parent(sf!("owner-a"), parent.clone())
			.expect("bind parent");
		let _other_binding = host
			.bind_sdk_parent(sf!("owner-b"), parent)
			.expect("bind parent");
		let first = Bytes::from_static(b"eval-a");
		let second = Bytes::from_static(b"eval-b");
		let snapshot = host
			.freeze_runtime("owner-a", &first)
			.expect("freeze first");
		host
			.freeze_runtime("owner-a", &second)
			.expect("freeze second");
		host
			.freeze_runtime("owner-b", &first)
			.expect("freeze other owner");
		assert_eq!(snapshot.cwd, Some(PathBuf::from("/runtime")));
		assert_eq!(host.runtime_snapshots.lock().len(), 3);
		host.release_runtime("owner-a", &first);
		assert_eq!(host.runtime_snapshots.lock().len(), 2);
	}
	#[test]
	fn runtime_snapshot_rejects_an_unbound_transport_owner() {
		let host = SessionBridgeHost::new();
		let error = host
			.freeze_runtime("env-connection-1", &Bytes::from_static(b"eval-a"))
			.expect_err("transport identity must not receive daemon runtime authority");
		assert!(matches!(
			error,
			BridgeHostError::Message(message)
				if message == "eval bridge parent session is not bound for this owner"
		));
	}
	#[tokio::test]
	async fn composite_principals_share_parent_authority_but_isolate_runtime_keys() {
		let parent =
			Arc::new(RecordingParent { calls: AtomicUsize::new(0), releases: AtomicUsize::new(0) });
		let host = SessionBridgeHost::new();
		host
			.bind_registry(Arc::new(Registry::new()))
			.expect("bind registry");
		let _binding = host
			.bind_sdk_parent(sf!("session"), parent)
			.expect("bind parent session");
		let parent_owner = r#"["session","session"]"#;
		let child_owner = r#"["session","child"]"#;
		let parent_eval = Bytes::from_static(b"parent-eval");
		let child_eval = Bytes::from_static(b"child-eval");
		host
			.freeze_runtime(parent_owner, &parent_eval)
			.expect("freeze parent runtime");
		host
			.freeze_runtime(child_owner, &child_eval)
			.expect("freeze child runtime");
		let snapshots = host.runtime_snapshots.lock();
		assert!(snapshots.contains_key(&(Str::new(parent_owner), parent_eval)));
		assert!(snapshots.contains_key(&(Str::new(child_owner), child_eval.clone())));
		assert_eq!(snapshots.len(), 2);
		drop(snapshots);
		assert_eq!(
			host
				.call_for(
					child_owner,
					&child_eval,
					BUDGET,
					json!({"op":"spent"}),
					None,
					&NoopBridgeProgress,
				)
				.await
				.expect("composite owner routes to bound parent"),
			json!({"operation":"budget","args":{"op":"spent"}})
		);
	}

	#[tokio::test]
	async fn dropping_parent_binding_revokes_frozen_runtime_routes() {
		let parent =
			Arc::new(RecordingParent { calls: AtomicUsize::new(0), releases: AtomicUsize::new(0) });
		let host = SessionBridgeHost::new();
		host
			.bind_registry(Arc::new(Registry::new()))
			.expect("bind registry");
		let binding = host
			.bind_sdk_parent(sf!("owner"), parent.clone())
			.expect("bind parent");
		let session = Bytes::from_static(b"eval-a");
		host
			.freeze_runtime("owner", &session)
			.expect("freeze runtime");
		drop(binding);
		assert_eq!(parent.releases.load(Ordering::Relaxed), 1);
		assert!(matches!(
			host.call_for("owner", &session, BUDGET, json!({}), None, &NoopBridgeProgress).await,
			Err(BridgeHostError::Message(message)) if message == "eval bridge parent lease was revoked"
		));
	}

	#[tokio::test]
	async fn parent_helpers_use_only_the_bound_session_host() {
		let parent =
			Arc::new(RecordingParent { calls: AtomicUsize::new(0), releases: AtomicUsize::new(0) });
		let host = Arc::new(SessionBridgeHost::new());
		host
			.bind_registry(Arc::new(Registry::new()))
			.expect("bind registry");
		let _binding = host
			.bind_sdk_parent(sf!("owner"), parent.clone())
			.expect("bind parent");
		let session = Bytes::from_static(b"eval");
		host
			.freeze_runtime("owner", &session)
			.expect("freeze owner runtime");
		assert!(
			host
				.capabilities()
				.expect("parent capabilities")
				.allows(WORKPOOL)
		);
		for (name, operation) in [
			(COMPLETION, "completion"),
			(AGENT, "agent"),
			(WORKPOOL, "workpool"),
			(CONCURRENCY, "concurrency"),
			(BUDGET, "budget"),
		] {
			assert_eq!(
				host
					.call_for(
						"owner",
						&session,
						name,
						json!({ "marker": operation }),
						None,
						&NoopBridgeProgress,
					)
					.await
					.expect("parent call"),
				json!({ "operation": operation, "args": { "marker": operation } })
			);
		}
		assert_eq!(parent.calls.load(Ordering::Relaxed), 5);
	}

	#[tokio::test]
	async fn absent_parent_capabilities_are_typed_denials() {
		let host = Arc::new(SessionBridgeHost::new());
		host
			.bind_registry(Arc::new(Registry::new()))
			.expect("bind registry");
		let capabilities = host.capabilities().expect("bound capabilities");
		assert!(!capabilities.allows(WORKPOOL));
		assert!(capabilities.allows(DYN), "dyn is session-served, so it needs no parent");
		assert!(!capabilities.allows(EVALGATE), "evalgate needs a parent that offers it");
		let registration = dispatcher()
			.register(sf!("owner"), sf!("cell"), capabilities, host, TimeoutHandle::new(None))
			.expect("register owner");
		assert_eq!(
			registration
				.client()
				.call_with_progress(COMPLETION, json!({}), &NoopBridgeProgress)
				.await,
			Err(BridgeCallError::CapabilityDenied { name: sf!(COMPLETION) })
		);
	}

	fn test_claims() -> Claims {
		Claims { precedence: Precedence::CORE, claimant: sf!("omp/core"), replaces: None }
	}

	struct RecordingProgress(Mutex<Vec<Value>>);

	impl BridgeProgressSink for RecordingProgress {
		fn progress(&self, event: Value) -> Result<(), BridgeHostError> {
			self.0.lock().push(event);
			Ok(())
		}
	}

	#[test]
	fn op_withheld_unless_grant_names_it() {
		let without = BridgeCapabilities::from_allowed_names([sf!(DYN)]);
		assert!(!without.allows(EVALGATE), "a grant that does not name the op withholds it");
		let with = BridgeCapabilities::from_allowed_names([sf!(EVALGATE)]);
		assert!(with.allows(EVALGATE), "a grant that names the op admits it");
	}

	#[test]
	fn extension_cannot_shadow_evalgate() {
		assert!(
			PRELUDE_RESERVED_NAMES.contains(&"evalgate"),
			"the reserved list refuses an extension helper named evalgate"
		);
	}

	#[tokio::test]
	async fn registry_bridge_collects_diags_and_streams_ordered_updates_before_its_response() {
		let mut registry = Registry::new();
		registry
			.register(StreamingProbe::new("update_probe", false), Presentation::Slot, test_claims())
			.expect("register update probe");
		let host = RegistryBridgeHost::new(Arc::new(registry));
		let progress = RecordingProgress(Mutex::new(Vec::new()));
		assert_eq!(
			host
				.call("update_probe", json!({"i":"py prelude"}), &progress)
				.await
				.expect("bridge probe call"),
			json!({
				"result": "done",
				"diags": [{
					"severity": "info",
					"kind": "pagination",
					"text": "more results",
					"continuation": "skip=2",
					"omitted": {"count": 3, "unit": "items"},
				}],
			})
		);
		assert_eq!(*progress.0.lock(), vec![
			json!({"op":"tool","name":"update_probe","update":{"step":1}}),
			json!({"op":"tool","name":"update_probe","update":{"step":2}}),
		]);
	}

	fn restricted_host() -> SessionBridgeHost {
		let mut registry = Registry::new();
		for name in ["read", "edit", "write", "bash"] {
			registry
				.register(StreamingProbe::new(name, false), Presentation::Slot, test_claims())
				.expect("register nested probe");
		}
		let host = SessionBridgeHost::new();
		host
			.bind_registry(Arc::new(registry))
			.expect("bind registry");
		host
			.bind_approval_overrides(BTreeMap::from([
				(sf!("bash"), ApprovalPolicy::Deny),
				(sf!("read"), ApprovalPolicy::Prompt),
			]))
			.expect("bind approval overrides");
		host
	}

	fn plan_restrictions() -> ToolRestrictions {
		let names = |names: &[&'static str]| {
			names
				.iter()
				.copied()
				.map(Str::new_static)
				.collect::<Arc<[Str]>>()
		};
		let mut restrictions = ToolRestrictions::default()
			.with_allowlist(names(&["read", "write", "bash"]), Some(sf!("plan")))
			.with_plan_file(sf!("local://PLAN.md"));
		restrictions.set_available(names(&["read", "write", "bash"]));
		restrictions
	}

	/// A parent with one pool, `p`, whose hooks refuse, rewrite or outlive a
	/// call.
	struct JudgingParent {
		asked: Mutex<Vec<(Str, Value)>>,
		judge: Box<
			dyn Fn(ToolIdentity, Value) -> Result<(ToolIdentity, Value), BridgeHostError>
				+ Send
				+ Sync,
		>,
	}

	#[async_trait]
	impl ParentSessionHost for JudgingParent {
		fn eval_session_config(&self) -> Result<EvalSessionConfig, BridgeHostError> {
			Ok(EvalSessionConfig {
				cwd:              PathBuf::from("/runtime"),
				local_roots_json: None,
			})
		}

		fn workpool_available(&self) -> bool {
			true
		}

		fn workpool_terms(&self, name: &str) -> Option<WorkpoolTerms> {
			(name == "p")
				.then(|| WorkpoolTerms { agent: sf!("scout"), context: Some(sf!("shared")) })
		}

		async fn authorize_call(
			&self,
			identity: ToolIdentity,
			args: Value,
			rules: &omp_contract::eval_bridge::NestedRules<'_>,
		) -> Result<(ToolIdentity, Value), BridgeHostError> {
			rules.check(identity.name.as_str(), &args)?;
			self
				.asked
				.lock()
				.push((identity.name.clone(), args.clone()));
			(self.judge)(identity, args)
		}

		async fn completion(
			&self,
			_args: Value,
			_progress: &dyn BridgeProgressSink,
		) -> Result<Value, BridgeHostError> {
			Ok(json!("completed"))
		}

		async fn agent(
			&self,
			_args: Value,
			_progress: &dyn BridgeProgressSink,
		) -> Result<Value, BridgeHostError> {
			Ok(json!("started"))
		}

		async fn workpool(
			&self,
			_args: Value,
			_progress: &dyn BridgeProgressSink,
		) -> Result<Value, BridgeHostError> {
			Ok(json!("started"))
		}

		async fn concurrency(&self, _args: Value) -> Result<Value, BridgeHostError> {
			Ok(json!(1))
		}

		async fn budget(&self, _args: Value) -> Result<Value, BridgeHostError> {
			Ok(json!(1))
		}
	}

	fn refusing(identity: &ToolIdentity) -> BridgeHostError {
		BridgeHostError::HookRefused { tool: identity.name.clone(), reason: sf!("no") }
	}

	#[tokio::test]
	async fn a_session_judges_every_nested_call_and_every_agent_a_cell_starts() {
		let host = restricted_host();
		let parent = Arc::new(JudgingParent {
			asked: Mutex::new(Vec::new()),
			judge: Box::new(|identity, _| Err(refusing(&identity))),
		});
		let _binding = host
			.bind_sdk_parent(sf!("owner"), parent.clone())
			.expect("bind parent");
		let session = Bytes::from_static(b"cell-session");
		host
			.freeze_runtime("owner", &session)
			.expect("freeze runtime");
		let call =
			|name, args| host.call_for("owner", &session, name, args, None, &NoopBridgeProgress);
		for (name, args) in [
			("read", json!({"path": "a", "i": "py prelude"})),
			(AGENT, json!({"prompt": "go"})),
			(WORKPOOL, json!({"op": "create", "agent": "scout", "name": "p"})),
			(WORKPOOL, json!({"op": "push", "name": "p", "items": ["one", "two"]})),
			// The scheduler trims these, so this is a push too.
			(WORKPOOL, json!({"op": " push", "name": " p", "items": ["one"]})),
		] {
			let error = call(name, args).await.expect_err(name);
			assert!(matches!(error, BridgeHostError::HookRefused { .. }), "{name}: {error}");
		}
		assert!(matches!(call("bash", json!({})).await, Err(BridgeHostError::ApprovalDenied { .. })));
		call(WORKPOOL, json!({"op": "status"}))
			.await
			.expect("starts no agent");
		call(COMPLETION, json!({})).await.expect("is no tool call");
		assert_eq!(*parent.asked.lock(), vec![
			(sf!("read"), json!({"path": "a"})),
			(sf!("task"), json!({"context": "", "tasks": [{"task": "go"}]})),
			(
				sf!("task"),
				json!({"context": "", "tasks": [{"task": "", "agent": "scout", "name": "p"}]})
			),
			(
				sf!("task"),
				json!({"context": "shared", "tasks": [
					{"task": "one", "agent": "scout", "name": "p"},
					{"task": "two", "agent": "scout", "name": "p"},
				]})
			),
			(
				sf!("task"),
				json!({"context": "shared", "tasks": [{"task": "one", "agent": "scout", "name": "p"}]})
			),
		]);
	}

	/// `agent()` and `workpool()` start agents as `task` does, so what refuses
	/// `task` refuses them, before any hook is asked.
	#[tokio::test]
	async fn agents_a_cell_starts_obey_the_rules_for_the_task_tool() {
		let roster = plan_restrictions();
		for (denied, restrictions) in [(true, None), (false, Some(&roster))] {
			let host = SessionBridgeHost::new();
			if denied {
				host
					.bind_approval_overrides(BTreeMap::from([(sf!("task"), ApprovalPolicy::Deny)]))
					.expect("bind approval overrides");
			}
			let parent = Arc::new(JudgingParent {
				asked: Mutex::new(Vec::new()),
				judge: Box::new(|identity, args| Ok((identity, args))),
			});
			let _binding = host
				.bind_sdk_parent(sf!("owner"), parent.clone())
				.expect("bind parent");
			let session = Bytes::from_static(b"cell-session");
			host
				.freeze_runtime("owner", &session)
				.expect("freeze runtime");
			let call = |name, args| {
				host.call_for("owner", &session, name, args, restrictions, &NoopBridgeProgress)
			};
			for (name, args) in [
				(AGENT, json!({"prompt": "go"})),
				(WORKPOOL, json!({"op": "create"})),
				(WORKPOOL, json!({"op": "push", "name": "p", "items": ["go"]})),
			] {
				let refused = call(name, args).await.expect_err(name);
				assert_eq!(
					(
						matches!(refused, BridgeHostError::ApprovalDenied { .. }),
						matches!(refused, BridgeHostError::RosterRestricted(_)),
					),
					(denied, !denied),
					"{name}: {refused}"
				);
			}
			call(WORKPOOL, json!({"op": "status"}))
				.await
				.expect("starts no agent");
			assert!(parent.asked.lock().is_empty(), "a hook was asked about a refused call");
		}
	}

	/// No live session, no answer: the call is refused, before and after its
	/// hooks ran.
	#[tokio::test]
	async fn a_nested_call_without_its_session_is_refused() {
		let host = Arc::new(restricted_host());
		let binding = Arc::new(Mutex::new(None::<ParentBindingLease>));
		let ends = Arc::clone(&binding);
		let parent = Arc::new(JudgingParent {
			asked: Mutex::new(Vec::new()),
			judge: Box::new(move |identity, args| {
				drop(ends.lock().take());
				Ok((identity, args))
			}),
		});
		*binding.lock() = Some(
			host
				.bind_sdk_parent(sf!("owner"), parent)
				.expect("bind parent"),
		);
		let session = Bytes::from_static(b"cell-session");
		host
			.freeze_runtime("owner", &session)
			.expect("freeze runtime");
		for when in ["while its hooks run", "before the call"] {
			let refused = host
				.call_for("owner", &session, "read", json!({"path": "a"}), None, &NoopBridgeProgress)
				.await
				.expect_err(when);
			assert!(refused.to_string().contains("revoked"), "{when}: {refused}");
		}
		host.release_runtime("owner", &session);
		let refused = host
			.call_for("owner", &session, "read", json!({"path": "a"}), None, &NoopBridgeProgress)
			.await
			.expect_err("after the session released the cell");
		assert!(refused.to_string().contains("revoked"), "{refused}");
	}

	/// Naming the claimant does not get a call past the rules for its tool.
	#[tokio::test]
	async fn a_nested_call_to_a_named_claimant_obeys_the_explicit_deny() {
		let session = Bytes::from_static(b"cell-session");
		let error = restricted_host()
			.call_for("bare-owner", &session, "bash@omp/core", json!({}), None, &NoopBridgeProgress)
			.await
			.expect_err("the deny covers every claimant");
		assert!(matches!(&error, BridgeHostError::ApprovalDenied { tool } if tool == "bash"));
	}

	/// Counts its calls, so that a test sees which claimant of a name ran.
	struct ClaimedProbe {
		probe: StreamingProbe,
		ran:   Arc<AtomicUsize>,
	}

	impl Tool for ClaimedProbe {
		type Fault = Value;
		type Params = Value;
		type Payload = Value;
		type Update = ProbeUpdate;

		fn spec(&self) -> &ToolSpec {
			self.probe.spec()
		}

		fn call<'c>(
			&'c self,
			params: IncomingParams<'c>,
		) -> impl Stream<Item = Ev<Self::Update, Self::Payload, Self::Fault>> + Send + 'c {
			self.ran.fetch_add(1, Ordering::Relaxed);
			self.probe.call(params)
		}

		fn prompt(&self, view: Result<&Value, &Value>, caps: &PromptCaps) -> Vec<Part> {
			self.probe.prompt(view, caps)
		}
	}

	/// The hooks judge one claimant of a name, and that one runs, whichever
	/// claimant wins the name: when the cell asks for it, and when a hook
	/// selects it.
	#[tokio::test]
	async fn a_nested_call_runs_the_claimant_that_its_hooks_judged() {
		for (asked, hook_selects_core, expected) in [
			("bash@core", false, (1, 0)),
			("bash", true, (1, 0)),
			("bash", false, (0, 1)),
			("bash@omp/override", false, (0, 1)),
		] {
			let core = Arc::new(AtomicUsize::new(0));
			let winner = Arc::new(AtomicUsize::new(0));
			let mut registry = Registry::new();
			for (n, claimant, precedence, ran) in [
				(1, "core", Precedence::DEFAULT, &core),
				(2, "omp/override", Precedence::ENHANCEMENT, &winner),
			] {
				let mut probe = StreamingProbe::new("bash", false);
				probe.spec.rev.n = n;
				registry
					.register(ClaimedProbe { probe, ran: Arc::clone(ran) }, Presentation::Slot, Claims {
						precedence,
						claimant: sf!(claimant),
						replaces: None,
					})
					.expect("register claimant");
			}
			let host = SessionBridgeHost::new();
			host
				.bind_registry(Arc::new(registry))
				.expect("bind registry");
			let parent = Arc::new(JudgingParent {
				asked: Mutex::new(Vec::new()),
				judge: Box::new(move |mut identity, args| {
					if hook_selects_core {
						identity.rev.n = 1;
					}
					Ok((identity, args))
				}),
			});
			let _binding = host
				.bind_sdk_parent(sf!("owner"), parent)
				.expect("bind parent");
			let session = Bytes::from_static(b"cell-session");
			host
				.freeze_runtime("owner", &session)
				.expect("freeze runtime");
			host
				.call_for("owner", &session, asked, json!({}), None, &NoopBridgeProgress)
				.await
				.expect(asked);
			assert_eq!(
				(core.load(Ordering::Relaxed), winner.load(Ordering::Relaxed)),
				expected,
				"calls of (core, override) for `{asked}`, hook selects core: {hook_selects_core}"
			);
		}
	}

	/// A guard that reads the arguments of the `task` tool judges the agents
	/// that a cell starts too.
	#[tokio::test]
	async fn hooks_see_an_agent_of_a_cell_as_a_batch_of_the_task_tool() {
		let host = restricted_host();
		let parent = Arc::new(JudgingParent {
			asked: Mutex::new(Vec::new()),
			judge: Box::new(|identity, args| Ok((identity, args))),
		});
		let _binding = host
			.bind_sdk_parent(sf!("owner"), parent.clone())
			.expect("bind parent");
		let session = Bytes::from_static(b"cell-session");
		host
			.freeze_runtime("owner", &session)
			.expect("freeze runtime");
		let args = json!({"prompt": "go", "agent": "scout", "isolated": true});
		host
			.call_for("owner", &session, AGENT, args, None, &NoopBridgeProgress)
			.await
			.expect("the agent starts");
		assert_eq!(*parent.asked.lock(), vec![(
			sf!("task"),
			json!({"context": "", "tasks": [{"task": "go", "agent": "scout", "isolated": true}]})
		)]);
	}

	#[tokio::test]
	async fn nested_calls_obey_explicit_deny_without_prompting() {
		let host = restricted_host();
		let session = Bytes::from_static(b"cell-session");
		let error = host
			.call_for(
				"bare-owner",
				&session,
				"bash",
				json!({"command": "ls"}),
				None,
				&NoopBridgeProgress,
			)
			.await
			.expect_err("explicit deny refuses the nested call");
		assert!(matches!(&error, BridgeHostError::ApprovalDenied { tool } if tool == "bash"));
		assert_eq!(
			error.to_string(),
			"tool `bash` is denied by approval policy (tools.approval.bash); no action was taken"
		);
		assert_eq!(
			host
				.call_for(
					"bare-owner",
					&session,
					"read",
					json!({"path": "a"}),
					None,
					&NoopBridgeProgress
				)
				.await
				.expect("a prompt policy never prompts a nested call"),
			json!({"result": "done", "diags": [{
				"severity": "info",
				"kind": "pagination",
				"text": "more results",
				"continuation": "skip=2",
				"omitted": {"count": 3, "unit": "items"},
			}]}),
		);
	}

	#[tokio::test]
	async fn nested_calls_obey_the_invocation_roster_and_plan_file_scope() {
		let host = restricted_host();
		let restrictions = plan_restrictions();
		let session = Bytes::from_static(b"cell-session");
		let call = |name: &'static str, args: Value| {
			host.call_for("bare-owner", &session, name, args, Some(&restrictions), &NoopBridgeProgress)
		};
		let error = call("edit", json!({"path": "src/lib.rs", "input": "x"}))
			.await
			.expect_err("edit is outside the plan roster");
		assert!(
			matches!(&error, BridgeHostError::RosterRestricted(denial) if denial.tool() == "edit")
		);
		assert_eq!(
			error.to_string(),
			"nested tool call refused: `edit` is not available while plan mode is active. No action \
			 was taken. Available now: read, write, bash."
		);
		for path in ["src/main.rs", "local://x/../../PLAN.md", "/tmp/PLAN.md", "local://../PLAN.md"] {
			let error = call("write", json!({"path": path, "content": "x"}))
				.await
				.expect_err(path);
			assert_eq!(
				error.to_string(),
				"nested tool call refused: `write` is limited to the plan file local://PLAN.md while \
				 plan mode is active; no action was taken.",
			);
		}
		call("write", json!({"path": "local://PLAN.md", "content": "plan"}))
			.await
			.expect("the plan file stays writable");
		call("read", json!({"path": "a"}))
			.await
			.expect("allowed tools are unaffected");
		let error = call("bash", json!({"command": "ls"}))
			.await
			.expect_err("explicit deny wins over an allowing roster");
		assert!(matches!(error, BridgeHostError::ApprovalDenied { .. }));
	}

	#[tokio::test]
	async fn parent_bound_cells_apply_the_roster_to_registry_tools_only() {
		let host = restricted_host();
		let parent =
			Arc::new(RecordingParent { calls: AtomicUsize::new(0), releases: AtomicUsize::new(0) });
		let _binding = host
			.bind_sdk_parent(sf!("owner"), parent.clone())
			.expect("bind parent");
		let session = Bytes::from_static(b"bound-session");
		host
			.freeze_runtime("owner", &session)
			.expect("freeze runtime");
		let restrictions = plan_restrictions();
		let error = host
			.call_for("owner", &session, "edit", json!({}), Some(&restrictions), &NoopBridgeProgress)
			.await
			.expect_err("roster applies through the parent route");
		assert!(matches!(error, BridgeHostError::RosterRestricted(_)));
		host
			.call_for("owner", &session, BUDGET, json!({}), Some(&restrictions), &NoopBridgeProgress)
			.await
			.expect("privileged parent helpers are not roster tool names");
		assert_eq!(parent.calls.load(Ordering::Relaxed), 1);
	}

	fn device_claims() -> Claims {
		Claims { precedence: Precedence::DEFAULT, claimant: sf!("omp/test"), replaces: None }
	}

	/// A probe declared list-only: catalogs list it, and Eval refuses to call
	/// it.
	struct ListOnlyProbe(StreamingProbe);

	impl Tool for ListOnlyProbe {
		type Fault = Value;
		type Params = Value;
		type Payload = Value;
		type Update = ProbeUpdate;

		const LIST_ONLY: bool = true;

		fn spec(&self) -> &ToolSpec {
			self.0.spec()
		}

		fn call<'c>(
			&'c self,
			params: IncomingParams<'c>,
		) -> impl Stream<Item = Ev<Self::Update, Self::Payload, Self::Fault>> + Send + 'c {
			self.0.call(params)
		}

		fn prompt(
			&self,
			view: Result<&Value, &Value>,
			caps: &omp_tool::PromptCaps,
		) -> Vec<omp_tool::Part> {
			self.0.prompt(view, caps)
		}
	}

	#[tokio::test]
	async fn eval_bridge_refuses_list_only_device_invocation_but_keeps_roster_tools() {
		let mut registry = Registry::new();
		registry
			.register(
				ListOnlyProbe(StreamingProbe::new("device_probe", false)),
				omp_tool::Presentation::Device,
				device_claims(),
			)
			.expect("register list-only device probe");
		registry
			.register(
				StreamingProbe::new("update_probe", false),
				omp_tool::Presentation::Slot,
				test_claims(),
			)
			.expect("register roster probe");
		let host = RegistryBridgeHost::new(Arc::new(registry));

		let error = host
			.call("device_probe", json!({"i":"py prelude"}), &NoopBridgeProgress)
			.await
			.expect_err("list-only device invocation from Eval unexpectedly succeeded");
		assert!(
			error.to_string().contains("list-only from Eval"),
			"unexpected device refusal: {error}"
		);

		assert_eq!(
			host
				.call("update_probe", json!({"i":"py prelude"}), &NoopBridgeProgress)
				.await
				.expect("roster probe call")["result"],
			json!("done")
		);
	}

	async fn dyn_request(host: &SessionBridgeHost, args: Value) -> Result<Value, BridgeHostError> {
		host
			.call_for(
				"owner",
				&Bytes::from_static(b"dyn-session"),
				DYN,
				args,
				None,
				&NoopBridgeProgress,
			)
			.await
	}

	fn dyn_session_host() -> SessionBridgeHost {
		let mut registry = Registry::new();
		registry
			.register(
				ListOnlyProbe(StreamingProbe::new("device_probe", false)),
				omp_tool::Presentation::Device,
				device_claims(),
			)
			.expect("register list-only device probe");
		registry
			.register(
				StreamingProbe::new("worker_probe", false),
				omp_tool::Presentation::Device,
				device_claims(),
			)
			.expect("register callable device probe");
		let host = SessionBridgeHost::new();
		host
			.bind_registry(Arc::new(registry))
			.expect("bind registry");
		host
	}

	#[tokio::test]
	async fn dyn_lists_searches_and_helps_including_list_only_devices() {
		let host = dyn_session_host();
		let listed = dyn_request(&host, json!({"op":"list"}))
			.await
			.expect("list devices");
		let devices = listed["devices"].as_array().expect("device list");
		let entry = |name: &str| {
			devices
				.iter()
				.find(|device| device["name"] == name)
				.unwrap_or_else(|| panic!("missing device {name}: {listed}"))
				.clone()
		};
		assert_eq!(entry("device_probe")["list_only"], json!(true));
		assert_eq!(entry("worker_probe")["list_only"], json!(false));

		let searched = dyn_request(&host, json!({"op":"search","query":"DEVICE_PROBE"}))
			.await
			.expect("search devices");
		let names = searched["devices"]
			.as_array()
			.expect("search results")
			.iter()
			.map(|device| device["name"].as_str().expect("device name").to_owned())
			.collect::<Vec<_>>();
		assert_eq!(names, ["device_probe"]);

		let help = dyn_request(&host, json!({"op":"help","name":"device_probe"}))
			.await
			.expect("help for a list-only device");
		assert_eq!(help["name"], json!("device_probe"));
		assert_eq!(help["list_only"], json!(true));
		assert!(help["schema"].is_object(), "help must carry the device schema: {help}");

		let missing = dyn_request(&host, json!({"op":"help","name":"absent"}))
			.await
			.expect_err("unknown device help");
		assert!(missing.to_string().contains("Unknown device"), "unexpected help error: {missing}");
	}

	#[tokio::test]
	async fn dyn_exposes_no_call_operation_and_list_only_devices_stay_uncallable() {
		let host = dyn_session_host();
		let attempt = dyn_request(&host, json!({"op":"call","name":"device_probe","args":{}}))
			.await
			.expect_err("dyn must not expose a call operation");
		assert!(attempt.to_string().contains("unknown variant"), "unexpected dyn refusal: {attempt}");

		let invoked = host
			.call_for(
				"owner",
				&Bytes::from_static(b"dyn-session"),
				"device_probe",
				json!({"i":"py prelude"}),
				None,
				&NoopBridgeProgress,
			)
			.await
			.expect_err("list-only device must not run from Eval");
		assert!(
			invoked.to_string().contains("list-only from Eval"),
			"unexpected device refusal: {invoked}"
		);
	}

	#[test]
	fn dyn_is_advertised_only_with_a_bound_registry() {
		let host = SessionBridgeHost::new();
		assert!(host.capabilities().is_err(), "an unbound registry must not advertise dyn");
		host
			.bind_registry(Arc::new(Registry::new()))
			.expect("bind registry");
		let names = host.capabilities().expect("capabilities").allowed_names();
		assert!(names.iter().any(|name| name.as_str() == DYN), "dyn missing from {names:?}");
		assert!(BridgeCapabilities::from_allowed_names(names).allows(DYN));
	}

	/// Eval's `dyn` reads the registry the composition mounts the config device
	/// into (`tools/registry.rs` binds that same registry), so the session gate
	/// that decides the mount also decides what `dyn.list()` shows: a gated-out
	/// `config` device is not listed, a mounted one is listed and described,
	/// and Eval cannot invoke it either way.
	#[tokio::test]
	async fn dyn_lists_the_config_device_only_where_the_session_gate_mounts_it() {
		use omp_proto::env::v1::SessionDeviceGate;
		let gate = |config_device_enabled, recursion_depth| SessionDeviceGate {
			config_device_enabled,
			recursion_depth,
			props: Default::default(),
		};
		let cases = [
			(Some(gate(true, 0)), true),
			(Some(gate(false, 0)), false),
			(Some(gate(true, 1)), false),
			(None, false),
		];
		for (session_gate, expect_listed) in cases {
			let mut registry = Registry::new();
			crate::tools::config_mount::mount_config_device(
				&mut registry,
				Some(&Arc::new(omp_con::Ctx::new())),
				true,
				session_gate.as_ref(),
			)
			.expect("mount the config device under the session gate");
			let host = SessionBridgeHost::new();
			host
				.bind_registry(Arc::new(registry))
				.expect("bind registry");
			let listed = dyn_request(&host, json!({"op":"list"}))
				.await
				.expect("dyn list");
			let entry = listed["devices"]
				.as_array()
				.expect("device list")
				.iter()
				.find(|device| device["name"] == "config");
			assert_eq!(entry.is_some(), expect_listed, "gate {session_gate:?}: {listed}");
			if let Some(entry) = entry {
				assert_eq!(entry["list_only"], json!(true));
				let refused = host
					.call_for(
						"owner",
						&Bytes::from_static(b"dyn-session"),
						"config",
						json!({}),
						None,
						&NoopBridgeProgress,
					)
					.await
					.expect_err("Eval must not invoke the config device");
				assert!(
					refused.to_string().contains("list-only from Eval"),
					"unexpected refusal: {refused}"
				);
			}
		}
	}
	#[tokio::test]
	async fn eval_bridge_refuses_the_config_device() {
		let mut registry = Registry::new();
		registry
			.register(
				omp_tools::config_device::tool(Arc::new(omp_con::Ctx::new()), |text: &str| {
					text.to_owned()
				}),
				omp_tool::Presentation::Device,
				Claims {
					precedence: Precedence::ENHANCEMENT,
					claimant:   sf!("omp/core"),
					replaces:   None,
				},
			)
			.expect("register the config device");
		let host = RegistryBridgeHost::new(Arc::new(registry));

		let error = host
			.call("config", json!({"i":"py prelude"}), &NoopBridgeProgress)
			.await
			.expect_err("config device invocation from Eval unexpectedly succeeded");
		assert!(
			error.to_string().contains("list-only from Eval"),
			"unexpected device refusal: {error}"
		);
	}

	#[tokio::test]
	async fn eval_bridge_still_invokes_a_device_that_is_not_list_only() {
		let mut registry = Registry::new();
		registry
			.register(
				StreamingProbe::new("worker_probe", false),
				omp_tool::Presentation::Device,
				device_claims(),
			)
			.expect("register worker device probe");
		let host = RegistryBridgeHost::new(Arc::new(registry));

		assert_eq!(
			host
				.call("worker_probe", json!({"i":"py prelude"}), &NoopBridgeProgress)
				.await
				.expect("worker device call")["result"],
			json!("done")
		);
	}

	#[test]
	fn eval_capabilities_hide_only_list_only_entries() {
		let mut registry = Registry::new();
		registry
			.register(
				ListOnlyProbe(StreamingProbe::new("device_probe", false)),
				omp_tool::Presentation::Device,
				device_claims(),
			)
			.expect("register list-only device probe");
		registry
			.register(
				StreamingProbe::new("worker_probe", false),
				omp_tool::Presentation::Device,
				device_claims(),
			)
			.expect("register worker device probe");
		registry
			.register(
				StreamingProbe::new("update_probe", false),
				omp_tool::Presentation::Slot,
				test_claims(),
			)
			.expect("register roster probe");
		let host = SessionBridgeHost::new();
		host
			.bind_registry(Arc::new(registry))
			.expect("bind registry");
		let capabilities = host.capabilities().expect("bound capabilities");
		assert!(capabilities.allows("update_probe"));
		assert!(capabilities.allows("worker_probe"));
		assert!(!capabilities.allows("device_probe"));
	}

	#[tokio::test]
	async fn registry_bridge_surfaces_invalid_update_serialization_as_a_host_fault() {
		let mut registry = Registry::new();
		registry
			.register(
				StreamingProbe::new("invalid_update_probe", true),
				Presentation::Slot,
				test_claims(),
			)
			.expect("register invalid update probe");
		let host = RegistryBridgeHost::new(Arc::new(registry));
		let error = host
			.call("invalid_update_probe", json!({}), &NoopBridgeProgress)
			.await
			.expect_err("invalid update serialization unexpectedly succeeded");
		assert_eq!(error.to_string(), "tool value serialization failed: invalid probe update");
	}
}
