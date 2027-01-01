//! Local `omp-exec` backend through envd's process authority.

use std::{
	future::Future,
	path::{Component, Path, PathBuf},
	sync::Arc,
	time::Duration,
};

use omp_adw::{PhaseName, Posture, Requirement};
use omp_core::{Str, encoding::hex};
use omp_exec::{
	BackendCapabilities, BackendId, CacheSupport, CancelOutcome, CancelSupport, Enforcer, ExecError,
	ExecEvent, ExecHost, ExecRun, ExecutionBackend, ExecutionError, ExecutionEvent, ExecutionId,
	ExecutionRequest, ExecutionResult, ExecutionRun, HostConfinement, MissingCapability, Outcome,
	OutputFrame, OutputSpec, REFUSAL_PROP, REPORTED_REFUSAL_PROP, ReattachHandle, Refusal,
	Rejection, ResumeSupport, Stream, Timing, TransferCounts, Unplaceable,
};
use omp_proto::{
	env::v1::{
		EnvironmentDelta, ExecOutcome, ExecRequest, OpenSessionRequest, OutputRequest, Script,
	},
	inference::v1::value::Kind,
};
use thiserror::Error;
use url::Url;

/// Configuration for one local backend.
#[derive(Clone)]
pub struct Config<H> {
	/// Operator-visible backend identity.
	pub id:       BackendId,
	/// Root used to resolve request-relative working directories.
	pub root:     PathBuf,
	/// Environment process authority.
	pub host:     H,
	/// Platform offered by the host.
	pub platform: omp_exec::Platform,
	/// Posture enforced by the host.
	pub enforced: Posture,
}

/// Local backend backed by an environment [`ExecHost`].
#[derive(Clone)]
pub struct LocalBackend<H: ExecHost> {
	config:       Arc<Config<H>>,
	capabilities: BackendCapabilities,
}

impl<H: ExecHost> LocalBackend<H> {
	/// Creates a local backend from an already-composed environment host.
	#[must_use]
	pub fn new(config: Config<H>) -> Self {
		let capabilities = BackendCapabilities {
			platforms:      Arc::new([config.platform]),
			needs:          omp_exec::NeedSet::new(),
			max_timeout:    None,
			action_cache:   CacheSupport::None,
			cancel:         CancelSupport::Confirmed,
			resume:         ResumeSupport::Unsupported,
			max_blob_bytes: None,
			warm_caches:    true,
			enforced:       config.enforced,
		};
		Self { config: Arc::new(config), capabilities }
	}

	/// Refuses a request whose requirement this host does not meet.
	///
	/// The write and network scope come from the host that runs the command. The
	/// configured posture only says what the settings ask for, and a host that
	/// never received them confines nothing.
	fn admit(&self, request: &ExecutionRequest) -> Result<(), ExecutionError> {
		if request.requirement == Requirement::default() {
			return Ok(());
		}
		let HostConfinement { write, network } = self.config.host.confinement();
		let posture = Posture { write, network, ..self.config.enforced };
		request
			.requirement
			.check(PhaseName::from_ref(request.id.as_str()), &posture)
			.map_err(|error| ExecutionError::Unplaceable {
				need: Unplaceable::NoBackend { rejections: Arc::new([Rejection::Posture { error }]) },
			})
	}
}

impl<H: ExecHost> ExecutionBackend for LocalBackend<H> {
	type Run = LocalRun<H>;

	fn id(&self) -> &BackendId<str> {
		&self.config.id
	}

	fn capabilities(&self) -> &BackendCapabilities {
		&self.capabilities
	}

	fn start(
		&self,
		request: ExecutionRequest,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_ {
		async move {
			if let Some(refusal) = self.config.host.command_refusal() {
				return Err(ExecutionError::Refused { refusal });
			}
			self.admit(&request)?;
			let cwd = resolve_cwd(&self.config.root, request.cwd.as_str()).map_err(config_error)?;
			let cwd_uri = Url::from_directory_path(&cwd)
				.map_err(|()| config_error(LocalError::InvalidCwd { cwd: request.cwd.clone() }))?
				.to_string();
			let mut environment = EnvironmentDelta::default();
			for entry in request.env.iter() {
				environment
					.set
					.insert(entry.name.to_string(), entry.value.to_string());
			}
			let opened = self
				.config
				.host
				.open_session(OpenSessionRequest {
					cwd_uri,
					env_delta: Some(environment),
					..OpenSessionRequest::default()
				})
				.await
				.map_err(infrastructure)?;
			let output_request = match &request.outputs {
				OutputSpec::Metadata => OutputRequest::Bounded,
				OutputSpec::Logs | OutputSpec::Artifacts { .. } | OutputSpec::All => {
					OutputRequest::Complete
				},
			};
			let script = quote_argv(&request.argv).map_err(config_error)?;
			let (_, run) = self
				.config
				.host
				.exec(
					ExecRequest {
						session: opened.session.clone(),
						source: Some(Script { text: script, ..Script::default() }),
						output_request: output_request as i32,
						..ExecRequest::default()
					},
					Some(request.timeout),
				)
				.await
				.map_err(infrastructure)?;
			Ok(LocalRun {
				host: self.config.host.clone(),
				session: opened.session,
				run,
				backend: self.config.id.clone(),
				id: request.id,
				operation: None,
				state: RunState::Queued,
				settled: None,
				timeout: request.timeout,
			})
		}
	}

	fn reattach(
		&self,
		handle: ReattachHandle,
		_context: omp_exec::ReattachContext,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_ {
		async move {
			let _ = handle;
			Err(config_error(LocalError::ReattachUnsupported))
		}
	}
}

/// Local run state mapped from environment-host events.
pub struct LocalRun<H: ExecHost> {
	host:      H,
	session:   bytes::Bytes,
	run:       H::Run,
	backend:   BackendId,
	id:        ExecutionId,
	operation: Option<Str>,
	state:     RunState,
	timeout:   Duration,
	/// The final event, held back while a last note goes out.
	settled:   Option<ExecutionEvent>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunState {
	Queued,
	WaitingStart,
	WaitingEvents,
	Settled,
}

impl<H: ExecHost> ExecutionRun for LocalRun<H> {
	fn next_event(&mut self) -> impl Future<Output = Option<ExecutionEvent>> + Send + '_ {
		async move {
			match self.state {
				RunState::Queued => {
					self.state = RunState::WaitingStart;
					return Some(ExecutionEvent::Queued);
				},
				RunState::Settled => return self.settled.take(),
				RunState::WaitingStart | RunState::WaitingEvents => {},
			}
			match self.run.next_event().await? {
				ExecEvent::Started { exec_id } => {
					let operation = Str::from(hex::encode(&exec_id).into_string());
					self.operation = Some(operation.clone());
					self.state = RunState::WaitingEvents;
					Some(ExecutionEvent::Accepted {
						handle: ReattachHandle::new(self.backend.clone(), operation, self.id.clone()),
					})
				},
				ExecEvent::Output(frame) => Some(ExecutionEvent::Output(OutputFrame {
					stream: match omp_proto::env::v1::OutputChannel::try_from(frame.channel)
						.unwrap_or(omp_proto::env::v1::OutputChannel::Unspecified)
					{
						omp_proto::env::v1::OutputChannel::Stdout
						| omp_proto::env::v1::OutputChannel::Pty => Stream::Stdout,
						omp_proto::env::v1::OutputChannel::Stderr => Stream::Stderr,
						omp_proto::env::v1::OutputChannel::Unspecified => Stream::Stdout,
					},
					bytes:  omp_core::CowBytes::from(frame.data.to_vec()),
				})),
				ExecEvent::Exit(exit) => {
					self.state = RunState::Settled;
					let status = exit.status.unwrap_or_default();
					let notes = failure_notes(&status);
					let settled = settle(&self.backend, &self.id, self.timeout, status);
					let Some(bytes) = notes else {
						return Some(settled);
					};
					self.settled = Some(settled);
					Some(ExecutionEvent::Output(OutputFrame { stream: Stream::Stderr, bytes }))
				},
			}
		}
	}

	fn cancel(&self) -> impl Future<Output = CancelOutcome> + Send + '_ {
		async move {
			self.run.cancel();
			CancelOutcome::Requested
		}
	}

	fn detach(self) -> ReattachHandle {
		ReattachHandle::new(
			self.backend.clone(),
			self.operation.clone().unwrap_or_default(),
			self.id.clone(),
		)
	}
}

impl<H: ExecHost> Drop for LocalRun<H> {
	fn drop(&mut self) {
		let _ = self.host.close_session(&self.session);
	}
}

fn settle(
	backend: &BackendId<str>,
	id: &ExecutionId,
	timeout: Duration,
	status: omp_proto::env::v1::ExecStatusMsg,
) -> ExecutionEvent {
	let outcome = ExecOutcome::try_from(status.outcome).unwrap_or(ExecOutcome::Unspecified);
	let exited = |code| ExecutionResult {
		id:             id.clone(),
		backend:        backend.to_owned(),
		outcome:        Outcome::Exited { code },
		logs:           None,
		artifacts:      Arc::from([]),
		output_digests: std::collections::BTreeMap::new(),
		timing:         Timing::default(),
		transfer:       TransferCounts::default(),
		cache_hit:      false,
		fallback:       None,
	};
	let event = match outcome {
		ExecOutcome::Exited => Ok(ExecutionResult {
			id:             id.clone(),
			backend:        backend.to_owned(),
			outcome:        Outcome::Exited { code: status.exit_code.unwrap_or(1) },
			logs:           None,
			artifacts:      Arc::from([]),
			output_digests: std::collections::BTreeMap::new(),
			timing:         Timing {
				total: status.wall_clock_ms.min(u64::from(u32::MAX)) as u32,
				..Timing::default()
			},
			transfer:       TransferCounts::default(),
			cache_hit:      false,
			fallback:       None,
		}),
		ExecOutcome::Failed => status.exit_code.map_or_else(
			|| Err(ExecutionError::Infrastructure { source: Arc::new(LocalError::Failed) }),
			|code| Ok(exited(code)),
		),
		ExecOutcome::Timeout => Err(ExecutionError::TimedOut { limit: timeout }),
		ExecOutcome::Cancelled => {
			Err(ExecutionError::Cancelled { remote: omp_exec::RemoteCancel::Confirmed })
		},
		// Only a record of the enforcer is a refusal. A denial that rests on the
		// program's own output is that program's ordinary failure.
		ExecOutcome::Denied => match (refusal(&status), status.exit_code) {
			(None, Some(code)) => Ok(exited(code)),
			(recorded, _) => Err(ExecutionError::Refused {
				refusal: recorded.unwrap_or(Refusal {
					missing:     MissingCapability::Unidentified,
					enforced_by: Enforcer::Sandbox,
				}),
			}),
		},
		ExecOutcome::Unspecified => {
			Err(ExecutionError::Infrastructure { source: Arc::new(LocalError::Failed) })
		},
	};
	ExecutionEvent::Settled(event)
}

/// How the note begins that names what a program said it was refused.
const REPORTED: &str = "sandbox: the program reported that it was refused `";

/// The path in that note, when `output` has one. The program chose it and can
/// print such a line itself, so it is a hint for a reader and nothing else.
#[must_use]
pub fn reported_refusal(output: &[u8]) -> Option<&str> {
	let output = std::str::from_utf8(output).ok()?;
	let (_, path) = output.rsplit_once(REPORTED)?;
	Some(path.split_once('`')?.0)
}

/// What the environment said about a command that failed, one note a line.
fn failure_notes(
	status: &omp_proto::env::v1::ExecStatusMsg,
) -> Option<omp_core::CowBytes<'static>> {
	let reported = text_prop(status, REPORTED_REFUSAL_PROP);
	if status.outcome == ExecOutcome::Exited as i32
		|| (status.diags.is_empty() && reported.is_none())
	{
		return None;
	}
	let mut notes = String::new();
	if let Some(reported) = reported {
		notes.push('\n');
		notes.push_str(REPORTED);
		notes.push_str(reported);
		notes.push_str(
			"`; the sandbox recorded nothing, so this can be wrong. If it is right, another attempt \
			 or a change to the project does not help: the same write is refused again",
		);
	}
	for diag in &status.diags {
		notes.push('\n');
		notes.push_str(&diag.text);
	}
	notes.push('\n');
	Some(omp_core::CowBytes::from(notes.into_bytes()))
}

/// The refusal that the enforcer of a denied run recorded.
fn refusal(status: &omp_proto::env::v1::ExecStatusMsg) -> Option<Refusal> {
	serde_json::from_str(text_prop(status, REFUSAL_PROP)?).ok()
}

/// One text property of a run's status.
fn text_prop<'a>(status: &'a omp_proto::env::v1::ExecStatusMsg, name: &str) -> Option<&'a str> {
	match status.props.as_ref()?.fields.get(name)?.kind.as_ref()? {
		Kind::String(text) => Some(text),
		_ => None,
	}
}

fn resolve_cwd(root: &Path, cwd: &str) -> Result<PathBuf, LocalError> {
	let relative = Path::new(cwd);
	if relative.is_absolute()
		|| relative
			.components()
			.any(|component| component == Component::ParentDir)
	{
		return Err(LocalError::InvalidCwd { cwd: Str::new(cwd) });
	}
	Ok(root.join(relative))
}

fn quote_argv(argv: &[Str]) -> Result<String, LocalError> {
	let Some(program) = argv.first() else {
		return Err(LocalError::EmptyArgv);
	};
	let mut command = String::new();
	for (index, arg) in argv.iter().enumerate() {
		if index != 0 {
			command.push(' ');
		}
		command.push('\'');
		for (part_index, part) in arg.split("'").enumerate() {
			if part_index != 0 {
				command.push_str("'\\''");
			}
			command.push_str(part.as_str());
		}
		command.push('\'');
	}
	if program.is_empty() {
		return Err(LocalError::EmptyArgv);
	}
	Ok(command)
}

fn config_error(error: LocalError) -> ExecutionError {
	ExecutionError::Config { source: Arc::new(error) }
}

fn infrastructure(error: ExecError) -> ExecutionError {
	ExecutionError::Infrastructure { source: Arc::new(error) }
}

#[derive(Debug, Error)]
enum LocalError {
	#[error("local execution argv is empty")]
	EmptyArgv,
	#[error("local execution working directory is invalid: {cwd}")]
	InvalidCwd { cwd: Str },
	#[error("local execution reattach is unsupported")]
	ReattachUnsupported,
	#[error("local execution failed")]
	Failed,
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn argv_quoting_preserves_single_quotes() {
		let argv = [Str::new_static("printf"), Str::new_static("a'b")];
		assert_eq!(quote_argv(&argv).expect("quote"), "'printf' 'a'\\''b'");
	}

	/// What a denied run settles as and what is said about it.
	fn denied(props: &[(&str, &str)]) -> (Result<Outcome, Option<Refusal>>, Option<String>) {
		use omp_proto::inference::v1::{Value, ValueMap};

		let status = omp_proto::env::v1::ExecStatusMsg {
			outcome: ExecOutcome::Denied as i32,
			exit_code: Some(7),
			props: Some(ValueMap {
				fields: props
					.iter()
					.map(|(name, text)| {
						let kind = Some(Kind::String((*text).to_owned()));
						((*name).to_owned(), Value { kind })
					})
					.collect(),
			}),
			..Default::default()
		};
		let notes = failure_notes(&status).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
		let event = settle(
			BackendId::from_ref("local"),
			&ExecutionId::new_static("run"),
			Duration::from_secs(1),
			status,
		);
		let settled = match event {
			ExecutionEvent::Settled(Ok(result)) => Ok(result.outcome),
			ExecutionEvent::Settled(Err(ExecutionError::Refused { refusal })) => Err(Some(refusal)),
			_ => Err(None),
		};
		(settled, notes)
	}

	#[test]
	fn only_a_record_of_the_enforcer_makes_a_denied_run_a_refusal() {
		let recorded = Refusal {
			missing:     MissingCapability::Unidentified,
			enforced_by: Enforcer::EgressBroker,
		};
		let json = serde_json::to_string(&recorded).expect("json");
		assert_eq!(denied(&[(REFUSAL_PROP, &json)]).0, Err(Some(recorded)));

		// The program's words alone: its own exit status, and at most a hint.
		assert_eq!(denied(&[]), (Ok(Outcome::Exited { code: 7 }), None));
		let (settled, notes) = denied(&[(REPORTED_REFUSAL_PROP, "/h/x")]);
		assert_eq!(settled, Ok(Outcome::Exited { code: 7 }));
		assert!(
			notes
				.is_some_and(|notes| notes.contains("the program reported") && notes.contains("/h/x"))
		);
	}

	#[test]
	fn cwd_rejects_escape() {
		assert!(matches!(
			resolve_cwd(Path::new("/tmp/root"), "../escape"),
			Err(LocalError::InvalidCwd { .. })
		));
	}
}
