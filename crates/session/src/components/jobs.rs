use omp_core::Str;
use omp_dom::{Dom, Handle, KnownTag, NodeSpec, Op, PropId, PropKey, Tag, Txn, Value};
use omp_exec::ReattachHandle;
use omp_journal::{Entry, EntryId, Kind, data::ToolResult, kind};
use strum::{EnumString, IntoStaticStr};

use crate::{Component, Draft};

#[derive(Clone, Copy, Debug, EnumString)]
#[strum(serialize_all = "lowercase")]
enum ComponentJobKind {
	Tool,
	Subagent,
	Process,
	Execution,
}

#[derive(Clone, Copy, Debug, EnumString)]
#[strum(serialize_all = "lowercase")]
enum DetachedJobKind {
	Shell,
	Task,
	Eval,
}

#[derive(Clone, Copy, Debug, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
enum DeliveryJobType {
	Bash,
	Task,
	Eval,
	Tool,
	Execution,
}

impl From<ComponentJobKind> for DeliveryJobType {
	fn from(kind: ComponentJobKind) -> Self {
		match kind {
			ComponentJobKind::Tool => Self::Tool,
			ComponentJobKind::Subagent => Self::Task,
			ComponentJobKind::Process => Self::Bash,
			ComponentJobKind::Execution => Self::Execution,
		}
	}
}

impl From<DetachedJobKind> for DeliveryJobType {
	fn from(kind: DetachedJobKind) -> Self {
		match kind {
			DetachedJobKind::Shell => Self::Bash,
			DetachedJobKind::Task => Self::Task,
			DetachedJobKind::Eval => Self::Eval,
		}
	}
}

/// Custom properties used by execution jobs.
/// Lifecycle state property for an execution job.
pub const EXECUTION_STATE: &str = "execution_state";
/// Backend identity property for an execution job.
pub const EXECUTION_BACKEND: &str = "backend";
/// Reattach handle schema property for an execution job.
pub const EXECUTION_SCHEMA: &str = "reattach_schema";
/// Serialized reattach handle property for an execution job.
pub const EXECUTION_HANDLE: &str = "reattach_handle";
/// Submission-started marker property for an execution job.
pub const EXECUTION_SUBMISSION_STARTED: &str = "submission_started";
/// Serialized request identity property for an execution job.
pub const EXECUTION_REQUEST: &str = "request";
/// Requested output mode property for an execution job.
pub const EXECUTION_OUTPUT_MODE: &str = "output_mode";
/// Non-secret destination identity property for an execution job.
pub const EXECUTION_DESTINATION: &str = "destination";
/// Deadline timestamp property for an execution job.
pub const EXECUTION_DEADLINE: &str = "deadline";
/// Approval ticket property for an execution job.
pub const EXECUTION_APPROVAL: &str = "approval";
/// Bounded serialized result property for an execution job.
pub const EXECUTION_RESULT: &str = "execution_result";
/// Typed failure class property for an execution job.
pub const EXECUTION_FAILURE: &str = "execution_failure";
/// Serialized recovery key property for an execution job, journaled on the
/// requested node before the submission marker. Distinct from
/// [`EXECUTION_HANDLE`]: a key is never an accepted handle.
pub const EXECUTION_RECOVERY_KEY: &str = "recovery_key";
/// Completion estimate (0 to 100) the probe wrote on a running subagent job
/// (ADR 0056 P3).
pub const ESTIMATE_PCT: &str = "estimate_pct";
/// What the child is doing now, from its completion estimate.
pub const ESTIMATE_STAGE: &str = "estimate_stage";
/// What to watch for, from its completion estimate.
pub const ESTIMATE_WATCH: &str = "estimate_watch";

/// Builds a status update for one DOM job handle.

/// Durable fields used to insert one member of the shared job primitive.
#[derive(Clone, Debug)]
pub struct JobSpec {
	/// Stable job identity.
	pub id:      Str,
	/// `tool`, `subagent`, or `process`.
	pub kind:    Str,
	/// Runtime owner identity.
	pub owner:   Str,
	/// Start timestamp represented by the caller.
	pub started: Str,
	/// Agent class for a subagent job.
	pub agent:   Option<Str>,
	/// Encoded factory lease. Set only when this insert is a subagent placement.
	pub lease:   Option<Str>,
}
/// Builds the journalled patch that inserts a job under `<meta><jobs>`.
///
/// Subagents use the semantic `<subagent>` tag; every other kind uses `<job>`.
/// The returned transaction must be committed through
/// [`crate::Session::patch`].
pub fn insert(dom: &Dom, cause: EntryId, spec: JobSpec) -> Option<Txn> {
	let jobs = jobs_handle(dom)?;
	let kind = spec
		.kind
		.parse::<ComponentJobKind>()
		.unwrap_or(ComponentJobKind::Tool);
	let tag = match kind {
		ComponentJobKind::Subagent => KnownTag::Subagent,
		ComponentJobKind::Tool | ComponentJobKind::Process | ComponentJobKind::Execution => {
			KnownTag::Job
		},
	};
	let job_type = DeliveryJobType::from(kind);
	let job_type: &'static str = job_type.into();
	let mut node = NodeSpec::new(tag)
		.with_prop(PropId::Id, Value::Str(spec.id.clone()))
		.with_prop(PropId::Kind, Value::Str(spec.kind))
		.with_prop(PropId::Status, Value::Str(Str::new_static("running")))
		.with_prop(PropKey::Custom(Str::new_static("owner")), Value::Str(spec.owner))
		.with_prop(PropKey::Custom(Str::new_static("started")), Value::Str(spec.started))
		.with_prop(PropId::Name, Value::Str(Str::new_static(job_type)))
		.with_prop(PropId::Label, Value::Str(spec.id));
	if let Some(agent) = spec.agent {
		node = node.with_prop(PropKey::Custom(Str::new_static("agent")), Value::Str(agent));
	}
	if let Some(lease) = spec.lease {
		node = node.with_prop(PropKey::Custom(Str::new_static("factory_lease")), Value::Str(lease));
	}
	Some(Txn {
		cause,
		label: Some(Str::new_static("jobs.insert")),
		ops: vec![Op::Ins { parent: jobs, after: dom.children(jobs).last().copied(), node }],
	})
}

/// Durable identity and output contract for one execution job.
#[derive(Clone, Debug)]
pub struct ExecutionSpec {
	/// Stable execution identity.
	pub id:           Str,
	/// Runtime owner identity.
	pub owner:        Str,
	/// Start timestamp represented by the caller.
	pub started:      Str,
	/// Backend identity selected by placement.
	pub backend:      Str,
	/// Serialized request identity.
	pub request:      Str,
	/// The serialized [`omp_exec::OutputSpec`] the request asked for.
	pub output_mode:  Str,
	/// Non-secret destination identity the approval covered.
	pub destination:  Str,
	/// Deadline timestamp represented by the caller.
	pub deadline:     Str,
	/// Approval ticket that authorized the request.
	pub approval:     Str,
	/// Serialized [`omp_exec::RecoveryKey`], when the backend issued one.
	pub recovery_key: Option<Str>,
}

/// Builds the journalled insertion for one execution job.
pub fn insert_execution(dom: &Dom, cause: EntryId, spec: ExecutionSpec) -> Option<Txn> {
	let jobs = jobs_handle(dom)?;
	let node = NodeSpec::new(KnownTag::Job)
		.with_prop(PropId::Id, Value::Str(spec.id.clone()))
		.with_prop(PropId::Kind, Value::Str(Str::new_static("execution")))
		.with_prop(PropId::Status, Value::Str(Str::new_static("running")))
		.with_prop(PropKey::Custom(Str::new_static("owner")), Value::Str(spec.owner))
		.with_prop(PropKey::Custom(Str::new_static("started")), Value::Str(spec.started))
		.with_prop(
			PropKey::Custom(Str::new_static(EXECUTION_STATE)),
			Value::Str(Str::new_static("requested")),
		)
		.with_prop(PropKey::Custom(Str::new_static(EXECUTION_BACKEND)), Value::Str(spec.backend))
		.with_prop(PropKey::Custom(Str::new_static(EXECUTION_REQUEST)), Value::Str(spec.request))
		.with_prop(
			PropKey::Custom(Str::new_static(EXECUTION_OUTPUT_MODE)),
			Value::Str(spec.output_mode),
		)
		.with_prop(
			PropKey::Custom(Str::new_static(EXECUTION_DESTINATION)),
			Value::Str(spec.destination),
		)
		.with_prop(PropKey::Custom(Str::new_static(EXECUTION_DEADLINE)), Value::Str(spec.deadline))
		.with_prop(PropKey::Custom(Str::new_static(EXECUTION_APPROVAL)), Value::Str(spec.approval))
		.with_prop(PropId::Name, Value::Str(Str::new_static("execution")))
		.with_prop(PropId::Label, Value::Str(spec.id));
	let node = match spec.recovery_key {
		Some(key) => {
			node.with_prop(PropKey::Custom(Str::new_static(EXECUTION_RECOVERY_KEY)), Value::Str(key))
		},
		None => node,
	};
	Some(Txn {
		cause,
		label: Some(Str::new_static("jobs.insert")),
		ops: vec![Op::Ins { parent: jobs, after: dom.children(jobs).last().copied(), node }],
	})
}

/// Builds the journaled marker that `start` is about to be called.
///
/// Commit it before the backend call. A restart that finds the marker and no
/// stored handle cannot rule out that the backend accepted the work, so it must
/// never start the request again.
#[must_use]
pub fn mark_execution_submitting(cause: EntryId, handle: Handle) -> Txn {
	Txn {
		cause,
		label: Some(Str::new_static("jobs.submitting")),
		ops: vec![Op::Set {
			h:     handle,
			prop:  PropKey::Custom(Str::new_static(EXECUTION_SUBMISSION_STARTED)),
			value: Value::Bool(true),
		}],
	}
}

/// Builds the properties that record an accepted backend handle on an execution
/// job.
///
/// This is the only writer of the handle properties. The stored value is the
/// serialized [`ReattachHandle`], so restart reconciliation decodes exactly the
/// identity the backend returned.
pub fn execution_handle_ops(
	handle: Handle,
	accepted: &ReattachHandle,
) -> Result<[Op; 3], serde_json::Error> {
	let schema: &'static str = accepted.schema.into();
	let serialized = serde_json::to_string(accepted)?;
	Ok([
		Op::Set {
			h:     handle,
			prop:  PropKey::Custom(Str::new_static(EXECUTION_SCHEMA)),
			value: Value::Str(Str::new_static(schema)),
		},
		Op::Set {
			h:     handle,
			prop:  PropKey::Custom(Str::new_static(EXECUTION_BACKEND)),
			value: Value::Str(Str::new(&accepted.backend)),
		},
		Op::Set {
			h:     handle,
			prop:  PropKey::Custom(Str::new_static(EXECUTION_HANDLE)),
			value: Value::Str(Str::new(serialized)),
		},
	])
}

/// Builds a status update for one DOM job handle.

#[must_use]
pub fn set_status(cause: EntryId, handle: Handle, status: impl Into<Str>) -> Txn {
	Txn {
		cause,
		label: Some(Str::new_static("jobs.status")),
		ops: vec![Op::Set {
			h:     handle,
			prop:  PropId::Status.into(),
			value: Value::Str(status.into()),
		}],
	}
}

/// One completion estimate as the hub reads it off a job node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JobEstimate {
	/// Estimated completion, 0 to 100.
	pub pct:   u8,
	/// What the child is doing now.
	pub stage: Str,
	/// What to watch for; possibly empty.
	pub watch: Str,
}

/// Builds the update that records a completion estimate on one job node
/// (ADR 0056 P3). The estimate is data the parent journals; it never reaches
/// the child's own journal.
#[must_use]
pub fn set_estimate(
	cause: EntryId,
	handle: Handle,
	pct: u8,
	stage: impl Into<Str>,
	watch: impl Into<Str>,
) -> Txn {
	Txn {
		cause,
		label: Some(Str::new_static("jobs.estimate")),
		ops: vec![
			Op::Set {
				h:     handle,
				prop:  PropKey::Custom(Str::new_static(ESTIMATE_PCT)),
				value: Value::Int(i64::from(pct)),
			},
			Op::Set {
				h:     handle,
				prop:  PropKey::Custom(Str::new_static(ESTIMATE_STAGE)),
				value: Value::Str(stage.into()),
			},
			Op::Set {
				h:     handle,
				prop:  PropKey::Custom(Str::new_static(ESTIMATE_WATCH)),
				value: Value::Str(watch.into()),
			},
		],
	}
}

/// Reads the completion estimate recorded on a job node, if any. A percent
/// outside 0 to 100 reads as no estimate.
#[must_use]
pub fn estimate(node: &omp_dom::Node) -> Option<JobEstimate> {
	let text = |name: &'static str| {
		node
			.prop(&PropKey::Custom(Str::new_static(name)))
			.and_then(Value::as_str)
			.map(Str::new)
	};
	let Some(Value::Int(pct)) = node.prop(&PropKey::Custom(Str::new_static(ESTIMATE_PCT))) else {
		return None;
	};
	let pct = u8::try_from(*pct).ok().filter(|pct| *pct <= 100)?;
	Some(JobEstimate {
		pct,
		stage: text(ESTIMATE_STAGE)?,
		watch: text(ESTIMATE_WATCH).unwrap_or_default(),
	})
}

/// Builds the clean running-state transition for an explicitly revived
/// subagent. Old terminal output remains in journal history, but not on the
/// live node, and delivery is re-armed for the next settlement.
#[must_use]
pub fn restart(cause: EntryId, handle: Handle, started: impl Into<Str>) -> Txn {
	Txn {
		cause,
		label: Some(Str::new_static("jobs.restart")),
		ops: vec![
			Op::Set {
				h:     handle,
				prop:  PropId::Status.into(),
				value: Value::Str(Str::new_static("running")),
			},
			Op::Set {
				h:     handle,
				prop:  PropKey::Custom(Str::new_static("started")),
				value: Value::Str(started.into()),
			},
			Op::Set { h: handle, prop: PropId::Data.into(), value: Value::Null },
			Op::Set { h: handle, prop: PropId::DurationMs.into(), value: Value::Null },
			Op::Set {
				h:     handle,
				prop:  PropKey::Custom(Str::new_static("error")),
				value: Value::Null,
			},
			Op::Set {
				h:     handle,
				prop:  PropKey::Custom(Str::new_static("delivered")),
				value: Value::Bool(false),
			},
		],
	}
}

/// Finds the authoritative jobs component root.
#[must_use]
pub fn jobs_handle(dom: &Dom) -> Option<Handle> {
	find_tag(dom, dom.meta(), KnownTag::Jobs)
}

/// Projects detached tool terminals into `<meta><jobs><job>` elements.
pub struct JobsComponent;

impl Component for JobsComponent {
	fn interested(&self, kind: &Kind) -> bool {
		kind.rev == 1 && kind.name.as_str() == kind::TOOL_RESULT
	}

	fn apply(&mut self, entry: &Entry, dom: &Dom, draft: &mut Draft) {
		let Ok(ToolResult::Outcome { outcome, .. }) = serde_json::from_str(entry.data.as_str())
		else {
			return;
		};
		let Ok(value) = serde_json::from_str::<serde_json::Value>(outcome.get()) else {
			return;
		};
		let detached = value
			.get("kind")
			.and_then(serde_json::Value::as_str)
			.is_some_and(|kind| kind == "detached")
			.then_some(&value)
			.or_else(|| value.get("detached"));
		let Some(detached) = detached else { return };
		let Some(jobs) = jobs_handle(dom) else {
			return;
		};
		let id = detached
			.get("id")
			.and_then(serde_json::Value::as_str)
			.map_or_else(|| Str::new(entry.id.to_string()), Str::new);
		let metadata = detached.get("job").and_then(|job| job.get("metadata"));
		let label = metadata
			.and_then(|metadata| metadata.get("label"))
			.and_then(serde_json::Value::as_str)
			.filter(|label| !label.is_empty())
			.map_or_else(|| id.clone(), Str::new);
		let job_type = metadata
			.and_then(|metadata| metadata.get("kind"))
			.and_then(serde_json::Value::as_str)
			.and_then(|kind| kind.parse::<DetachedJobKind>().ok())
			.map_or(DeliveryJobType::Tool, DeliveryJobType::from);
		let job_type: &'static str = job_type.into();
		let started = metadata
			.and_then(|metadata| metadata.get("started_at_ms"))
			.and_then(serde_json::Value::as_u64)
			.map(|started| Str::new(started.to_string()));
		let Ok(raw) = serde_json::value::to_raw_value(detached) else {
			return;
		};
		let mut node = NodeSpec::new(KnownTag::Job)
			.with_prop(PropId::Id, Value::Str(id))
			.with_prop(PropId::Kind, Value::Str(Str::new_static("tool")))
			.with_prop(PropId::Status, Value::Str(Str::new_static("running")))
			.with_prop(PropId::Cause, Value::Str(Str::new(entry.id.to_string())))
			.with_prop(
				PropKey::Custom(Str::new_static("call")),
				Value::Str(Str::new(
					entry
						.by
						.expect("journal enforces a cause for detached tool results")
						.to_string(),
				)),
			)
			.with_prop(PropId::Name, Value::Str(Str::new_static(job_type)))
			.with_prop(PropId::Label, Value::Str(label))
			.with_prop(PropId::Data, Value::Json(raw));
		if let Some(started) = started {
			node = node.with_prop(PropKey::Custom(Str::new_static("started")), Value::Str(started));
		}
		let after = dom.children(jobs).last().copied();
		draft.insert(jobs, after, node);
	}
}

fn find_tag(dom: &Dom, parent: Handle, tag: KnownTag) -> Option<Handle> {
	dom.children(parent).iter().copied().find(|handle| {
		dom.get(*handle)
			.is_some_and(|node| node.tag == Tag::Known(tag))
	})
}
