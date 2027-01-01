#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
	borrow::Cow,
	collections::VecDeque,
	ffi::{OsStr, OsString},
	fs,
	future::{self, Future},
	io,
	io::Write,
	iter,
	path::{Path, PathBuf},
	pin::Pin,
	sync::Arc,
	thread,
	time::Duration,
};

use itertools::Itertools;
use tokio_util::sync::CancellationToken;

use crate::{
	ShellFd, SourceInfo,
	arithmetic::{self, ExpandAndEvaluate},
	background::{self, JobPlace},
	commands::{self, CommandArg},
	env::{EnvironmentLookup, EnvironmentScope, ScopeGuard, valid_variable_name},
	error, expansion, extendedtests, extensions, ioutils, jobs, keywords, openfiles,
	openfiles::{OpenFile, OpenFileEntry, OpenFiles},
	parser::ast::{self, CommandPrefixOrSuffixItem},
	processes::CancelGrace,
	results::{ExecutionExitCode, ExecutionResult, ExecutionSpawnResult, ExecutionWaitResult},
	shell::Shell,
	sys, timing,
	traps::TrapSignal,
	variables::{ArrayLiteral, ShellValue, ShellValueLiteral, ShellValueUnsetType, ShellVariable},
};

/// Encapsulates the context of execution in a command pipeline.
struct PipelineExecutionContext<'a, SE: extensions::ShellExtensions> {
	/// The shell in which the command should be executed.
	shell:            commands::ShellForCommand<'a, SE>,
	/// Process group ID for spawned processes.
	process_group_id: Option<i32>,
	/// Whether this command is part of a multi-command pipeline.
	in_pipeline:      bool,
}

/// Information about an expanded external command launch.
pub struct ExternalCommandInfo<'a> {
	/// Shell command name before path resolution.
	pub command_name:    &'a str,
	/// Resolved executable path used for the process launch.
	pub executable_path: &'a str,
	/// Expanded process arguments, excluding `argv[0]`.
	pub args:            Vec<&'a str>,
}

/// Marker strings written around a launched command's output.
#[derive(Clone)]
pub struct ExternalCommandOutputMarkers {
	/// Marker written immediately before the process is spawned.
	pub start_marker:      String,
	/// Prefix for the completion marker; the numeric exit code is inserted
	/// between this prefix and [`Self::end_marker_suffix`].
	pub end_marker_prefix: String,
	/// Suffix for the completion marker.
	pub end_marker_suffix: String,
}

/// Optional hook used by embedders that need to identify output boundaries
/// for individual external command launches.
pub trait ExternalCommandOutputMarker: Send + Sync {
	/// Returns markers for this external command, or `None` to leave its
	/// output unmarked.
	fn markers_for_external_command(
		&self,
		info: ExternalCommandInfo<'_>,
	) -> Option<ExternalCommandOutputMarkers>;
}

/// Optional hook invoked after each external command is spawned.
///
/// It reports the OS identity of the child so embedders can scope
/// process-tree teardown (cancellation cleanup) to exactly the processes a
/// given run launched, rather than diffing the whole host process tree. That
/// cannot distinguish children of concurrent runs sharing one host process.
///
/// It is not called for reparented launches (`detach_reparent`): those
/// deliberately escape the shell's descendant tree (e.g. `nohup cmd &`) and
/// must survive teardown, so they are intentionally left unowned.
pub trait SpawnObserver: Send + Sync {
	/// Reports a freshly spawned external child. `pgid` is the child's process
	/// group id when known (always its own pid under `NewProcessGroup`).
	fn on_spawn(&self, pid: i32, pgid: Option<i32>);

	/// How long a cancelled run leaves its children to a host that ends them
	/// itself. Asked once the run is cancelled, so a host sets it before it
	/// cancels. The shell kills what is left after that.
	///
	/// Zero, the default, kills at once. It is also the right answer as long as
	/// the host has not cancelled the run: a builtin such as `timeout` cancels
	/// its command in the same way, and nobody else signals those children.
	fn cancel_grace(&self) -> Duration {
		Duration::ZERO
	}
}

/// File-operation admission consulted by in-process shell filesystem access.
///
/// Implementations receive the complete requested operation so protected
/// executions can open files atomically after authorizing their path.
pub trait PathPolicy: Send + Sync {
	/// Checks whether `path` (absolute) may be read or traversed.
	fn check_read(&self, path: &Path) -> Result<(), PathDenied>;

	/// Checks whether `path` (absolute) may be mutated or removed.
	fn check_write(&self, path: &Path) -> Result<(), PathDenied>;

	/// Checks whether the entry `path` (absolute) names, and not what a link
	/// there leads to, may get another name: be renamed, moved by copying, or
	/// linked.
	///
	/// A rule names a path, so an entry under another name would be out of it. A
	/// policy that denies more than writes overrides this to refuse an entry
	/// that is denied, or is a directory above one.
	fn check_move(&self, path: &Path) -> Result<(), PathDenied> {
		self.check_write(path)
	}

	/// Checks whether the entry `path` (absolute) names may be removed. A link
	/// there is judged by where it stands, and not by where it leads, because
	/// removing it changes nothing there.
	fn check_remove(&self, path: &Path) -> Result<(), PathDenied> {
		self.check_write(path)
	}

	/// Whether `path` (absolute) may be mutated, asked to choose how a file is
	/// handed to a command and not because the script tried to write it. A
	/// policy that records what [`PathPolicy::check_write`] refuses overrides
	/// this to answer without a record.
	fn admits_write(&self, path: &Path) -> bool {
		self.check_write(path).is_ok()
	}

	/// Opens `path` for the requested operation after atomically authorizing it.
	///
	/// A refusal is [`OpenError::Denied`]; an admitted open the filesystem
	/// fails (a missing file, a directory, `EACCES`) is [`OpenError::Io`], so
	/// callers report it as the ordinary failure it is, not as a sandbox
	/// denial.
	fn open(&self, path: &Path, request: OpenRequest) -> Result<fs::File, OpenError>;

	/// Does the same for a named pipe, but never waits for its other end. The
	/// file gets `O_NONBLOCK`, and an open for writing while nobody reads is an
	/// [`OpenError::Io`] with `ENXIO`. A policy that does not override this
	/// blocks the thread until the other end is there.
	fn open_without_waiting(
		&self,
		path: &Path,
		request: OpenRequest,
	) -> Result<fs::File, OpenError> {
		self.open(path, request)
	}
}

/// Failure of one [`PathPolicy::open`].
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
	/// The policy refused the access.
	#[error(transparent)]
	Denied(#[from] PathDenied),
	/// The policy admitted the access and the filesystem open failed.
	#[error(transparent)]
	Io(#[from] io::Error),
}

impl From<OpenError> for io::Error {
	/// A denial becomes a [`io::ErrorKind::PermissionDenied`] error carrying the
	/// typed [`PathDenied`], which the shell recovers by downcasting; a
	/// filesystem failure passes through unchanged.
	fn from(error: OpenError) -> Self {
		match error {
			OpenError::Denied(denied) => Self::new(io::ErrorKind::PermissionDenied, denied),
			OpenError::Io(error) => error,
		}
	}
}

/// Complete authority request for one atomic shell file open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpenRequest {
	/// Access operation requested by the shell.
	pub access:      PathAccess,
	/// POSIX creation bits for a newly created file.
	pub create_mode: u32,
}

/// Explicit access requested for a shell-managed file open.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::Display)]
#[strum(serialize_all = "kebab-case")]
pub enum PathAccess {
	/// Read an existing file.
	Read,
	/// Create a new file, failing when it already exists.
	CreateNew,
	/// Create or truncate a file for writing.
	Truncate,
	/// Create or append to a file.
	Append,
	/// Create or open a file for read/write access.
	ReadWrite,
	/// Create or open a file for writing without truncating it.
	Write,
}

/// Typed sandbox denial naming the refused filesystem path.
#[derive(Clone, Debug, thiserror::Error)]
#[error("sandbox denied {access} to {path}")]
pub struct PathDenied {
	/// Absolute path whose access was refused.
	pub path:   PathBuf,
	/// Access operation refused by the policy.
	pub access: PathAccess,
}

impl PathDenied {
	/// The denial `error` carries when a policy, rather than the filesystem,
	/// refused an open (see [`OpenError`]).
	pub(crate) fn from_open(error: &io::Error) -> Option<Self> {
		error.get_ref()?.downcast_ref::<Self>().cloned()
	}
}

/// Rewrites external-command launches with a sandbox prefix and environment
/// filter.
pub trait SpawnWrapper: Send + Sync {
	/// Launcher program and prefix arguments to prepend before the resolved
	/// program, if any. Asked for once per launch, right before it: a wrapper
	/// may bring its policy up to date here.
	fn launcher(&self) -> Option<(&OsStr, &[OsString])>;

	/// Whether launches get a [`SpawnWrapper::launcher`]. Meant to cost nothing,
	/// unlike asking for the launcher itself.
	fn confines(&self) -> bool {
		self.launcher().is_some()
	}

	/// Returns whether an exported environment variable may reach external
	/// children.
	fn env_allowed(&self, key: &str) -> bool;
	/// Applies this wrapper's complete environment policy to a child
	/// environment.
	///
	/// Implementations with explicit overrides should filter and update `env` in
	/// place. The default preserves the legacy include/deny behavior expressed
	/// by [`SpawnWrapper::env_allowed`].
	fn resolve_env(&self, env: &mut Vec<(OsString, OsString)>) {
		env.retain(|(key, _)| key.to_str().is_some_and(|key| self.env_allowed(key)));
	}

	/// Observes one external program the shell composes through this wrapper,
	/// once per launch and before it starts: `args` are its arguments after
	/// expansion, without the program itself, and `program` resolves the
	/// absolute file the launch starts, a name with a path separator made
	/// absolute against the shell's working directory and a bare name
	/// (`exec curl`) as found on the shell's `PATH`, or `None` when no `PATH`
	/// directory holds it. Resolving costs a join or a `PATH` search, so the
	/// shell does it at most once per launch, for the installed
	/// [`PathPolicy`]'s read check or else when the wrapper calls `program`,
	/// and a wrapper should call it only for a launch it may record. A program
	/// that policy refuses to read is never observed: the launch ends in a path
	/// denial first. Nothing has checked that a path-qualified program exists
	/// or can run, and a launcher only fails to start it after its own spawn
	/// has succeeded. A wrapper can record what it launches, such as a network
	/// address handed to a program its sandbox cuts off. The default ignores
	/// both.
	fn observe_launch<'p>(
		&self,
		_program: &dyn Fn() -> Option<Cow<'p, Path>>,
		_args: &mut dyn Iterator<Item = &OsStr>,
	) {
	}
}
/// Scopes process-directed authority (signals, observation, and process
/// metadata) for one execution.
pub trait ProcessScope: Send + Sync {
	/// Returns whether this execution may deliver signals to `pid`.
	fn may_signal(&self, pid: i32) -> bool;

	/// Returns whether `pid` may appear in listings or have its process metadata
	/// read.
	fn may_observe(&self, pid: i32) -> bool;
}

/// Parameters for execution.
#[derive(Clone, Default)]
pub struct ExecutionParameters {
	/// The open files tracked by the current context.
	open_files:               OpenFiles,
	/// The terminals among the standard streams the caller set. Redirections do
	/// not change this: they act on `open_files`.
	#[cfg(unix)]
	run_terminals:            crate::sys::commands::RunTerminals,
	/// Policy for how to manage spawned external processes.
	pub process_group_policy: ProcessGroupPolicy,
	/// Whether external commands spawned in this context should reparent out of
	/// the shell's descendant tree (double-fork on Unix) so they survive the
	/// host's descendant-walk teardown. Set for the operand of a transparent
	/// background wrapper such as `nohup cmd &`.
	pub detach_reparent:      bool,
	/// Optional cancellation token shared with callers.
	cancel_token:             Option<CancellationToken>,
	/// What the host has to end the children of a run that it cancels.
	cancel_grace:             CancelGrace,
	/// Optional command-output marker hook.
	command_output_marker:    Option<Arc<dyn ExternalCommandOutputMarker>>,
	/// Whether command-output marking was disabled by shell syntax that can
	/// consume or redirect command output.
	command_output_disabled:  bool,
	/// Whether `errexit` (exit on error) behavior should be
	/// suppressed in this execution context. Defaults to `false`.
	pub suppress_errexit:     bool,
	/// Optional hook reporting spawned external children for scoped teardown.
	spawn_observer:           Option<Arc<dyn SpawnObserver>>,
	/// Optional file-operation admission policy for in-process shell filesystem
	/// access.
	path_policy:              Option<Arc<dyn PathPolicy>>,
	/// Optional launcher and environment policy for external commands.
	spawn_wrapper:            Option<Arc<dyn SpawnWrapper>>,
	/// Optional process-directed authority for this execution.
	process_scope:            Option<Arc<dyn ProcessScope>>,
	/// Whether builtins must preserve the embedding process's image and global
	/// state.
	protect_host_process:     bool,
	/// Fires when a redirection begins to wait for the other end of a named
	/// pipe, for whoever has something else to do meanwhile.
	pipe_wait_begun:          Option<CancellationToken>,
	/// Whether the redirections are those of an `exec` that keeps them.
	kept_by_exec:             bool,
}

impl ExecutionParameters {
	/// Assigns a cancellation token for this execution.
	pub fn set_cancel_token(&mut self, token: CancellationToken) {
		self.cancel_token = Some(token);
		self.cancel_grace = CancelGrace::new(self.spawn_observer.clone());
	}

	/// Gives this execution a cancellation token of its own, which also fires
	/// with the one it had. They share the grace of the run.
	pub(crate) fn split_cancel_token(&mut self) -> CancellationToken {
		let token = self
			.cancel_token
			.as_ref()
			.map_or_else(CancellationToken::new, CancellationToken::child_token);
		self.cancel_token = Some(token.clone());
		token
	}

	pub(crate) const fn pipe_wait_begun(&self) -> Option<&CancellationToken> {
		self.pipe_wait_begun.as_ref()
	}

	pub(crate) const fn cancel_grace(&self) -> &CancelGrace {
		&self.cancel_grace
	}

	/// Returns the cancellation token, if present.
	pub fn cancel_token(&self) -> Option<CancellationToken> {
		self.cancel_token.clone()
	}

	/// Returns true when cancellation has been requested.
	pub fn is_cancelled(&self) -> bool {
		self
			.cancel_token
			.as_ref()
			.is_some_and(CancellationToken::is_cancelled)
	}

	/// Assigns an external-command output marker hook for this execution.
	pub fn set_command_output_marker(&mut self, marker: Arc<dyn ExternalCommandOutputMarker>) {
		self.command_output_marker = Some(marker);
		self.command_output_disabled = false;
	}

	/// Disables external-command output marking for this execution branch.
	pub const fn disable_command_output_marking(&mut self) {
		self.command_output_disabled = true;
	}

	/// Returns the active output marker hook, if marking is still safe.
	pub fn command_output_marker(&self) -> Option<&Arc<dyn ExternalCommandOutputMarker>> {
		if self.command_output_disabled {
			return None;
		}
		self.command_output_marker.as_ref()
	}

	/// Assigns a spawn-observer hook for this execution.
	pub fn set_spawn_observer(&mut self, observer: Arc<dyn SpawnObserver>) {
		self.cancel_grace = CancelGrace::new(Some(observer.clone()));
		self.spawn_observer = Some(observer);
	}

	/// Returns the active spawn-observer hook, if any.
	pub fn spawn_observer(&self) -> Option<&Arc<dyn SpawnObserver>> {
		self.spawn_observer.as_ref()
	}

	/// Assigns a file-operation policy for this execution.
	pub fn set_path_policy(&mut self, policy: Arc<dyn PathPolicy>) {
		self.path_policy = Some(policy);
	}

	/// Returns the active file-operation policy, if any.
	pub fn path_policy(&self) -> Option<&Arc<dyn PathPolicy>> {
		self.path_policy.as_ref()
	}

	/// Assigns an external-command spawn wrapper for this execution.
	pub fn set_spawn_wrapper(&mut self, wrapper: Arc<dyn SpawnWrapper>) {
		self.spawn_wrapper = Some(wrapper);
	}

	/// Returns the active external-command spawn wrapper, if any.
	pub fn spawn_wrapper(&self) -> Option<&Arc<dyn SpawnWrapper>> {
		self.spawn_wrapper.as_ref()
	}

	/// Assigns process-directed authority for this execution.
	pub fn set_process_scope(&mut self, scope: Arc<dyn ProcessScope>) {
		self.process_scope = Some(scope);
	}

	/// Returns the active process-directed authority, if any.
	pub fn process_scope(&self) -> Option<&Arc<dyn ProcessScope>> {
		self.process_scope.as_ref()
	}

	/// Sets whether builtins must preserve the embedding process's image and
	/// global state.
	pub const fn set_protect_host_process(&mut self, protect: bool) {
		self.protect_host_process = protect;
	}

	/// Returns whether builtins must preserve the embedding process's image and
	/// global state.
	pub const fn protect_host_process(&self) -> bool {
		self.protect_host_process
	}

	/// Returns the standard input file; usable with `write!` et al.
	///
	/// # Arguments
	///
	/// * `shell` - The shell context.
	pub fn stdin(&self, shell: &Shell<impl extensions::ShellExtensions>) -> impl io::Read + 'static {
		self.try_stdin(shell).unwrap_or_else(|| {
			ioutils::FailingReaderWriter::new("standard input not available").into()
		})
	}

	/// Tries to retrieve the standard input file. Returns `None` if not set.
	///
	/// # Arguments
	///
	/// * `shell` - The shell context.
	pub fn try_stdin(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<OpenFile> {
		self.try_fd(shell, OpenFiles::STDIN_FD)
	}

	/// Returns the standard output file; usable with `write!` et al. In the
	/// event that no such file is available, returns a valid implementation of
	/// `std::io::Write` that fails all I/O requests.
	///
	///
	/// # Arguments
	///
	/// * `shell` - The shell context.
	pub fn stdout(
		&self,
		shell: &Shell<impl extensions::ShellExtensions>,
	) -> impl io::Write + 'static {
		self.try_stdout(shell).unwrap_or_else(|| {
			ioutils::FailingReaderWriter::new("standard output not available").into()
		})
	}

	/// Tries to retrieve the standard output file. Returns `None` if not set.
	///
	/// # Arguments
	///
	/// * `shell` - The shell context.
	pub fn try_stdout(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<OpenFile> {
		self.try_fd(shell, OpenFiles::STDOUT_FD)
	}

	/// Returns the standard error file; usable with `write!` et al. In the event
	/// that no such file is available, returns a valid implementation of
	/// `std::io::Write` that fails all I/O requests.
	///
	/// # Arguments
	///
	/// * `shell` - The shell context.
	pub fn stderr(
		&self,
		shell: &Shell<impl extensions::ShellExtensions>,
	) -> impl io::Write + 'static {
		self.try_stderr(shell).unwrap_or_else(|| {
			ioutils::FailingReaderWriter::new("standard error not available").into()
		})
	}

	/// Tries to retrieve the standard error file. Returns `None` if not set.
	///
	/// # Arguments
	///
	/// * `shell` - The shell context.
	pub fn try_stderr(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<OpenFile> {
		self.try_fd(shell, OpenFiles::STDERR_FD)
	}

	/// Returns the file descriptor with the given number. Returns `None`
	/// if the file descriptor is not open.
	///
	/// # Arguments
	///
	/// * `shell` - The shell context.
	/// * `fd` - The file descriptor number to retrieve.
	pub fn try_fd(
		&self,
		shell: &Shell<impl extensions::ShellExtensions>,
		fd: ShellFd,
	) -> Option<OpenFile> {
		match self.open_files.fd_entry(fd) {
			OpenFileEntry::Open(f) => Some(f.clone()),
			OpenFileEntry::NotPresent => None,
			OpenFileEntry::NotSpecified => {
				// We didn't have this fd specified one way or the other; we fallback
				// to what's represented in the shell's open files.
				shell.persistent_open_files().try_fd(fd).cloned()
			},
		}
	}

	/// Sets the given file descriptor to the provided open file.
	///
	/// This is for the caller that starts a run. A terminal set here as a
	/// standard stream is the run's own, which a sandboxed command may get; see
	/// [`Self::stream_devices`].
	///
	/// # Arguments
	///
	/// * `fd` - The file descriptor number to set.
	/// * `file` - The open file to set.
	pub fn set_fd(&mut self, fd: ShellFd, file: OpenFile) {
		#[cfg(unix)]
		self.run_terminals.record(fd, &file);
		self.open_files.set_fd(fd, file);
	}

	/// The character devices a sandboxed command of this run may get as standard
	/// input, output or error: the harmless ones and the run's own terminals.
	/// For a stream the caller did not set, that is this process's own.
	#[cfg(unix)]
	pub fn stream_devices(&self) -> crate::sys::commands::AdmittedDevices {
		crate::sys::commands::AdmittedDevices::for_streams(&self.run_terminals)
	}

	/// The open files these parameters set themselves, without the shell's.
	#[cfg(unix)]
	pub(crate) const fn own_open_files(&self) -> &OpenFiles {
		&self.open_files
	}

	/// Iterates over all open file descriptors in this context.
	///
	/// # Arguments
	///
	/// * `shell` - The shell context.
	pub fn iter_fds(
		&self,
		shell: &Shell<impl extensions::ShellExtensions>,
	) -> impl DoubleEndedIterator<Item = (ShellFd, OpenFile)>
	+ ExactSizeIterator
	+ Clone
	+ iter::FusedIterator {
		let our_fds = self.open_files.iter_fds();
		let shell_fds = shell
			.persistent_open_files()
			.iter_fds()
			.filter(|(fd, _)| !self.open_files.contains_fd(*fd));

		#[allow(
			clippy::needless_collect,
			reason = "the returned iterator must own merged descriptor data"
		)]
		let all_fds: Vec<_> = our_fds
			.chain(shell_fds)
			.map(|(fd, file)| (fd, file.clone()))
			.collect();

		all_fds.into_iter()
	}
}

fn ensure_not_cancelled(params: &ExecutionParameters) -> Result<(), error::Error> {
	if params.is_cancelled() {
		return Err(error::ErrorKind::Interrupted.into());
	}
	Ok(())
}

#[derive(Clone, Debug, Default)]
/// Policy for how to manage spawned external processes.
pub enum ProcessGroupPolicy {
	/// Place the process in a new process group.
	#[default]
	NewProcessGroup,
	/// Place the process in the same process group as its parent.
	SameProcessGroup,
}

pub trait Execute {
	fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> impl Future<Output = Result<ExecutionResult, error::Error>> + Send;
}

trait ExecuteInPipeline<SE: extensions::ShellExtensions> {
	fn execute_in_pipeline(
		&self,
		context: PipelineExecutionContext<'_, SE>,
		params: ExecutionParameters,
	) -> impl Future<Output = Result<ExecutionSpawnResult, error::Error>> + Send;
}

impl Execute for ast::Program {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		ensure_not_cancelled(params)?;
		let mut result = ExecutionResult::success();

		for command in &self.complete_commands {
			ensure_not_cancelled(params)?;
			// Execute the command and handle any errors without immediately propagating
			// them. This allows interactive shells to continue executing subsequent
			// commands even after errors.
			match command.execute(shell, params).await {
				Ok(exec_result) => result = exec_result,
				Err(err) => {
					// Cancellation is control flow; the caller decides whether to report it.
					if !matches!(err.kind(), error::ErrorKind::Interrupted) {
						tracing::warn!("shell command execution failed");
						let _ = shell.display_error(&mut params.stderr(shell), &err);
					}
					result = err.into_result(shell);
				},
			}

			// Update status
			shell.set_last_exit_status(result.exit_code.into());

			// Check if we should stop executing subsequent commands
			if !result.is_normal_flow() {
				break;
			}
		}

		Ok(result)
	}
}

impl Execute for ast::CompoundList {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		execute_compound_list(self, shell, params).await
	}
}

/// Executes a compound list behind one dyn-erased allocation.
///
/// Every recursive AST construct (function bodies, subshells, `if`/`while`
/// bodies, case items) funnels back through [`ast::CompoundList`], so fully
/// unboxed [`Execute`] futures would form an opaque-type cycle. The concrete
/// boxed signature cuts that cycle at its single chokepoint; the allocation
/// is once per compound list, dominated by the commands it runs.
fn execute_compound_list<'a, SE: extensions::ShellExtensions>(
	list: &'a ast::CompoundList,
	shell: &'a mut Shell<SE>,
	params: &'a ExecutionParameters,
) -> Pin<Box<dyn Future<Output = Result<ExecutionResult, error::Error>> + Send + 'a>> {
	Box::pin(async move {
		ensure_not_cancelled(params)?;
		let mut result = ExecutionResult::success();

		for ast::CompoundListItem(ao_list, sep) in &list.0 {
			ensure_not_cancelled(params)?;
			let run_async = matches!(sep, ast::SeparatorOperator::Async);

			if run_async {
				let job = spawn_async_ao_list_as_job(ao_list, shell, params).await?;
				let job_formatted = job.to_pid_style_string();

				if shell.options().interactive && !shell.is_subshell() {
					writeln!(params.stderr(shell), "{job_formatted}")?;
				}

				result = ExecutionResult::success();
			} else {
				result = ao_list.execute(shell, params).await?;

				// Update status
				shell.set_last_exit_status(result.exit_code.into());
			}

			if !result.is_normal_flow() {
				break;
			}
		}

		Ok(result)
	})
}

async fn spawn_async_ao_list_as_job<'a, SE: extensions::ShellExtensions>(
	ao_list: &ast::AndOrList,
	shell: &'a mut Shell<SE>,
	params: &ExecutionParameters,
) -> Result<&'a jobs::Job, error::Error> {
	let mut async_params = params.clone();
	async_params.disable_command_output_marking();

	// Redirect stdin to null, per spec.
	if let Ok(null) = openfiles::null() {
		async_params.set_fd(OpenFiles::STDIN_FD, null);
	}

	let direct_pipeline =
		background_process_pipeline_for_async_job(ao_list, shell, &async_params).await?;
	let job = if let Some((pipeline, detach_reparent)) = direct_pipeline {
		// A transparent background wrapper (e.g. `nohup cmd &`) was unwrapped to its
		// operand. Reparent that operand out of the shell's descendant tree so it
		// survives the host's descendant-walk teardown — the persistence agents
		// reach for `nohup` expecting.
		async_params.detach_reparent = detach_reparent;
		match try_spawn_pipeline_as_job(&pipeline, ao_list.to_string(), shell, &async_params).await? {
			Some(job) => job,
			None => spawn_async_ao_list_in_task(ao_list, shell, &async_params),
		}
	} else {
		spawn_async_ao_list_in_task(ao_list, shell, &async_params)
	};

	Ok(shell.jobs_mut().add_as_current(job))
}

enum BackgroundProcessPipeline {
	Direct,
	Wrapper(ast::Pipeline),
	Internal,
}

async fn background_process_pipeline_for_async_job<SE: extensions::ShellExtensions>(
	ao_list: &ast::AndOrList,
	shell: &mut Shell<SE>,
	params: &ExecutionParameters,
) -> Result<Option<(ast::Pipeline, bool)>, error::Error> {
	if !ao_list.additional.is_empty() {
		return Ok(None);
	}

	let mut pipeline = ao_list.first.clone();
	let mut detach_reparent = false;
	for _ in 0..8 {
		match classify_background_process_pipeline(&pipeline, shell, params).await? {
			BackgroundProcessPipeline::Direct => return Ok(Some((pipeline, detach_reparent))),
			BackgroundProcessPipeline::Wrapper(unwrapped) => {
				// Unwrapping a transparent background wrapper (`nohup`) means the
				// operand should reparent away from the shell when finally spawned.
				detach_reparent = true;
				pipeline = unwrapped;
			},
			BackgroundProcessPipeline::Internal => return Ok(None),
		}
	}

	Ok(None)
}

async fn classify_background_process_pipeline<SE: extensions::ShellExtensions>(
	pipeline: &ast::Pipeline,
	shell: &mut Shell<SE>,
	params: &ExecutionParameters,
) -> Result<BackgroundProcessPipeline, error::Error> {
	if pipeline.bang {
		return Ok(BackgroundProcessPipeline::Internal);
	}

	let [ast::Command::Simple(simple_cmd)] = pipeline.seq.as_slice() else {
		return Ok(BackgroundProcessPipeline::Internal);
	};
	let Some(command_word) = simple_cmd.word_or_name.as_ref() else {
		return Ok(BackgroundProcessPipeline::Internal);
	};

	let expanded = expansion::full_expand_and_split_word(shell, params, command_word).await?;
	let [command_name] = expanded.as_slice() else {
		return Ok(BackgroundProcessPipeline::Internal);
	};

	if shell.aliases().contains_key(command_name) {
		return Ok(BackgroundProcessPipeline::Internal);
	}
	if let Some(registration) = shell.builtins().get(command_name.as_str())
		&& !registration.disabled
	{
		return if registration.transparent_background_wrapper {
			Ok(unwrap_transparent_background_wrapper(pipeline)
				.map_or(BackgroundProcessPipeline::Internal, BackgroundProcessPipeline::Wrapper))
		} else {
			Ok(BackgroundProcessPipeline::Internal)
		};
	}
	if shell.funcs().get(command_name.as_str()).is_some() {
		return Ok(BackgroundProcessPipeline::Internal);
	}

	Ok(BackgroundProcessPipeline::Direct)
}

fn unwrap_transparent_background_wrapper(pipeline: &ast::Pipeline) -> Option<ast::Pipeline> {
	let [ast::Command::Simple(simple_cmd)] = pipeline.seq.as_slice() else {
		return None;
	};
	let mut unwrapped = simple_cmd.clone();
	let suffix = unwrapped.suffix.as_mut()?;
	let operand_index = suffix
		.0
		.iter()
		.position(|item| matches!(item, CommandPrefixOrSuffixItem::Word(_)))?;
	let CommandPrefixOrSuffixItem::Word(operand_word) = suffix.0.remove(operand_index) else {
		return None;
	};

	unwrapped.word_or_name = Some(operand_word);
	if suffix.0.is_empty() {
		unwrapped.suffix = None;
	}

	Some(ast::Pipeline {
		timed: pipeline.timed.clone(),
		bang:  pipeline.bang,
		seq:   vec![ast::Command::Simple(unwrapped)],
	})
}

async fn try_spawn_pipeline_as_job<SE: extensions::ShellExtensions>(
	pipeline: &ast::Pipeline,
	command_line: String,
	shell: &Shell<SE>,
	params: &ExecutionParameters,
) -> Result<Option<jobs::Job>, error::Error> {
	let mut subshell = shell.clone();
	subshell.options_mut().interactive = false;

	let mut params = params.clone();
	let aborted = params.split_cancel_token();
	let waits = CancellationToken::new();
	params.pipe_wait_begun = Some(waits.clone());
	let cancel_token = params.cancel_token();
	let cancel_grace = params.cancel_grace.clone();
	let pipeline = pipeline.clone();
	let mut spawning =
		Box::pin(async move { spawn_pipeline_processes(&pipeline, &mut subshell, &params).await });
	let spawn_results = tokio::select! {
		biased;
		spawned = &mut spawning => spawned?,
		// The other end of a named pipe may be opened only by what the script does
		// next, so the script goes on, and the job starts its program later.
		() = waits.cancelled() => {
			let job = background::go_on_as_job(aborted, async move {
				let mut result = ExecutionResult::success();
				for spawned in spawning.await? {
					result = match spawned
						.wait_with_grace(cancel_token.clone(), &cancel_grace)
						.await?
					{
						ExecutionWaitResult::Completed(result) => result,
						ExecutionWaitResult::Stopped(_) => ExecutionResult::stopped(),
					};
				}
				Ok(result)
			});
			let task = jobs::JobTask::Internal(job);
			return Ok(Some(jobs::Job::new([task], command_line, jobs::JobState::Running)));
		},
	};
	let mut tasks = VecDeque::new();

	for spawn_result in spawn_results {
		if let ExecutionWaitResult::Stopped(child) = spawn_result.poll(cancel_token.clone()).await? {
			tasks.push_back(jobs::JobTask::External(child));
		}
	}

	if tasks.is_empty() {
		return Ok(None);
	}

	Ok(Some(jobs::Job::new(tasks, command_line, jobs::JobState::Running)))
}
/// Where a job that is not one external program runs. Only a call of a builtin
/// that never blocks can do without a thread. What else a command consists of
/// does not matter: expansions and substitutions have threads of their own, and
/// a redirection does not block (see [`open_redirection`]).
fn place_of_job<SE: extensions::ShellExtensions>(
	ao_list: &ast::AndOrList,
	shell: &Shell<SE>,
) -> JobPlace {
	if ao_list.additional.is_empty()
		&& let ast::Pipeline { timed: None, bang: false, seq } = &ao_list.first
		&& let [ast::Command::Simple(command)] = seq.as_slice()
		&& never_blocks(command, shell)
	{
		JobPlace::Runtime
	} else {
		JobPlace::Thread
	}
}

/// Whether `command` is known to be a builtin that never blocks, or one that
/// only waits for such a builtin or for a program. If in doubt, it is not.
fn never_blocks<SE: extensions::ShellExtensions>(
	command: &ast::SimpleCommand,
	shell: &Shell<SE>,
) -> bool {
	// A name that is one by itself, not the result of an expansion.
	let is_plain = |word: &str| {
		!word.is_empty()
			&& word
				.bytes()
				.all(|byte| byte.is_ascii_alphanumeric() || b"/._-+:,@%".contains(&byte))
			&& !keywords::KEYWORDS.contains(word)
	};
	let is_shadowed =
		|name: &str| shell.aliases().contains_key(name) || shell.funcs().get(name).is_some();
	let Some(name) = command.word_or_name.as_ref().map(|name| &*name.value) else {
		return false;
	};
	let Some(builtin) = shell.builtins().get(name) else {
		return false;
	};
	if builtin.disabled || is_shadowed(name) {
		return false;
	}
	if builtin.never_blocks {
		return true;
	}
	let Some(name_at) = builtin.wrapped_command else {
		return false;
	};
	let args: Vec<&str> = command
		.suffix
		.iter()
		.flat_map(|suffix| &suffix.0)
		.filter_map(|item| match item {
			CommandPrefixOrSuffixItem::Word(word)
			| CommandPrefixOrSuffixItem::AssignmentWord(_, word) => Some(&*word.value),
			CommandPrefixOrSuffixItem::ProcessSubstitution(..) => Some("<()"),
			CommandPrefixOrSuffixItem::IoRedirect(_) => None,
		})
		.collect();
	let Some(wrapped) = name_at(&args).and_then(|at| args.get(..=at)) else {
		return false;
	};
	// An expansion before the name could move it.
	wrapped.iter().all(|word| is_plain(word))
		&& wrapped.last().is_some_and(|name| {
			!is_shadowed(name)
				&& shell
					.builtins()
					.get(*name)
					.is_none_or(|builtin| builtin.disabled || builtin.never_blocks)
		})
}

fn spawn_async_ao_list_in_task<SE: extensions::ShellExtensions>(
	ao_list: &ast::AndOrList,
	shell: &Shell<SE>,
	params: &ExecutionParameters,
) -> jobs::Job {
	// Clone the inputs.
	let place = place_of_job(ao_list, shell);
	let mut cloned_shell = shell.clone();
	let cloned_ao_list = ao_list.clone();

	// Mark the child shell as not interactive; we don't want it messing with the
	// terminal too much.
	cloned_shell.options_mut().interactive = false;

	let join_handle =
		background::spawn_job(place, cloned_shell, params.clone(), async move |mut shell, params| {
			cloned_ao_list.execute(&mut shell, &params).await
		});

	jobs::Job::new(
		[jobs::JobTask::Internal(join_handle)],
		ao_list.to_string(),
		jobs::JobState::Running,
	)
}

impl Execute for ast::AndOrList {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		ensure_not_cancelled(params)?;
		let has_operators = !self.additional.is_empty();

		// For the first command, suppress errexit if there are more commands after it
		let mut first_params = params.clone();
		if has_operators {
			first_params.suppress_errexit = true;
		}

		let mut result = self.first.execute(shell, &first_params).await?;

		for (index, next_ao) in self.additional.iter().enumerate() {
			ensure_not_cancelled(params)?;
			// Check for non-normal control flow.
			if !result.is_normal_flow() {
				break;
			}

			let (is_and, pipeline) = match next_ao {
				ast::AndOr::And(p) => (true, p),
				ast::AndOr::Or(p) => (false, p),
			};

			// If we short-circuit, then we don't break out of the whole loop
			// but we skip evaluating the current pipeline. We'll then continue
			// on and possibly evaluate a subsequent one (depending on the
			// operator before it).
			if is_and {
				if !result.is_success() {
					continue;
				}
			} else if result.is_success() {
				continue;
			}

			// For the last command in the chain, use original params (errexit not
			// suppressed) For earlier commands, suppress errexit
			let mut params = params.clone();

			let is_last = index == self.additional.len() - 1;
			if !is_last {
				params.suppress_errexit = true;
			}

			result = pipeline.execute(shell, &params).await?;
		}

		Ok(result)
	}
}

impl Execute for ast::Pipeline {
	#[tracing::instrument(
		name = "shell_execute",
		level = "debug",
		skip_all,
		fields(command_count = self.seq.len())
	)]
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		ensure_not_cancelled(params)?;
		// Capture current timing if so requested.
		let stopwatch = self
			.timed
			.is_some()
			.then(timing::start_timing)
			.transpose()?;

		let mut params = params.clone();

		// If this pipeline is negated, suppress errexit for commands within it
		if self.bang {
			params.suppress_errexit = true;
		}

		// Spawn all the processes required for the pipeline, connecting outputs/inputs
		// with pipes as needed.
		let spawn_results = spawn_pipeline_processes(self, shell, &params).await?;

		// Wait for the processes. This also has a side effect of updating pipeline
		// status.
		let mut result =
			wait_for_pipeline_processes_and_update_status(self, spawn_results, shell, &params).await?;

		// Invert the exit code if requested.
		if self.bang {
			result.exit_code = ExecutionExitCode::from(if result.is_success() { 1 } else { 0 });
		}

		// Update exit status.
		shell.set_last_exit_status(result.exit_code.into());

		// Fire the ERR trap if the pipeline failed in a non-conditional context.
		// We reuse `suppress_errexit` here because bash suppresses the ERR trap in
		// exactly the same contexts it suppresses errexit (conditionals, `!`-prefixed
		// pipelines, etc.).
		if !result.is_success() && !params.suppress_errexit && !self.bang {
			if shell.traps().handles(TrapSignal::Err) {
				shell.invoke_trap_handler(TrapSignal::Err, &params).await?;
			}
		}

		// Apply errexit if not suppressed (and not negated)
		if !params.suppress_errexit && !self.bang {
			shell.apply_errexit_if_enabled(&mut result);
		}

		// If requested, report timing.
		if let (Some(timed), Some(stopwatch)) = (&self.timed, &stopwatch)
			&& let Some(mut stderr) = params.try_fd(shell, OpenFiles::STDERR_FD)
		{
			let timing = stopwatch.stop()?;
			if timed.is_posix_output() {
				std::write!(
					stderr,
					"real {}\nuser {}\nsys {}\n",
					timing::format_duration_posixly(&timing.wall),
					timing::format_duration_posixly(&timing.user),
					timing::format_duration_posixly(&timing.system),
				)?;
			} else {
				std::write!(
					stderr,
					"\nreal\t{}\nuser\t{}\nsys\t{}\n",
					timing::format_duration_non_posixly(&timing.wall),
					timing::format_duration_non_posixly(&timing.user),
					timing::format_duration_non_posixly(&timing.system),
				)?;
			}
		}

		Ok(result)
	}
}

async fn spawn_pipeline_processes(
	pipeline: &ast::Pipeline,
	shell: &mut Shell<impl extensions::ShellExtensions>,
	params: &ExecutionParameters,
) -> Result<VecDeque<ExecutionSpawnResult>, error::Error> {
	ensure_not_cancelled(params)?;
	let pipeline_len = pipeline.seq.len();
	let mut pipe_readers = vec![];
	let mut pipe_writers = vec![];
	let mut spawn_results = VecDeque::new();
	let mut process_group_id: Option<i32> = None;

	// Create pipes to use between commands, but only bother doing so if there's
	// more than one command.
	if pipeline_len > 1 {
		for _ in 0..(pipeline_len - 1) {
			let (reader, writer) = io::pipe()?;
			pipe_readers.push(Some(reader.into()));
			pipe_writers.push(Some(writer.into()));
		}
		// Push `None` to the readers; it will be popped off by the *first* command,
		// which will mean that command gets its stdin from the execution parameters'
		// current stdin.
		pipe_readers.push(None);
	}

	for (current_pipeline_index, command) in pipeline.seq.iter().enumerate() {
		if let Err(error) = ensure_not_cancelled(params) {
			leave_to_host(spawn_results, params).await;
			return Err(error);
		}
		//
		// We run a command directly in the current shell if either of the following is
		// true:
		//     * There's only one command in the pipeline.
		//     * This is the *last* command in the pipeline, the lastpipe option is
		//       enabled, and job monitoring is disabled.
		// Otherwise, we spawn a separate subshell for each command in the pipeline.
		//

		let run_in_current_shell = pipeline_len == 1
			|| (current_pipeline_index == pipeline_len - 1
				&& shell.options().run_last_pipeline_cmd_in_current_shell
				&& !shell.options().enable_job_control);

		// Set up parameters appropriate for this command.
		let mut cmd_params = params.clone();
		if pipeline_len > 1 {
			cmd_params.disable_command_output_marking();
		}

		// Install pipes.
		if let Some(Some(reader)) = pipe_readers.pop() {
			cmd_params.open_files.set_fd(OpenFiles::STDIN_FD, reader);
		}
		if let Some(Some(writer)) = pipe_writers.pop() {
			cmd_params.open_files.set_fd(OpenFiles::STDOUT_FD, writer);
		}

		let pipeline_context = if !run_in_current_shell {
			// Make sure that all commands in the pipeline are in the same process group.
			if current_pipeline_index > 0 {
				cmd_params.process_group_policy = ProcessGroupPolicy::SameProcessGroup;
			}

			PipelineExecutionContext {
				shell: commands::ShellForCommand::OwnedShell {
					target: Box::new(shell.clone()),
					parent: shell,
				},
				process_group_id,
				in_pipeline: pipeline_len > 1,
			}
		} else {
			PipelineExecutionContext {
				shell: commands::ShellForCommand::ParentShell(shell),
				process_group_id,
				in_pipeline: pipeline_len > 1,
			}
		};

		let spawned = command
			.execute_in_pipeline(pipeline_context, cmd_params)
			.await;
		let spawn_result = match spawned {
			Ok(ExecutionSpawnResult::Completed(result)) if !run_in_current_shell => {
				// What an error does to the control flow ends with the subshell.
				ExecutionResult::from(result.exit_code).into()
			},
			Err(error)
				if pipeline_len > 1 && !matches!(error.kind(), error::ErrorKind::Interrupted) =>
			{
				// The stage failed before it started, for example in an expansion. The
				// others still run, and are waited for, whatever becomes of the error.
				let result = if run_in_current_shell {
					Err(error)
				} else {
					commands::contain_stage_error(Err(error), shell, &mut params.stderr(shell))
				};
				ExecutionSpawnResult::StartedTask(tokio::spawn(future::ready(result)))
			},
			Err(error) => {
				leave_to_host(spawn_results, params).await;
				return Err(error);
			},
			Ok(spawned) => spawned,
		};

		// Update the process group ID if something was spawned.
		if let ExecutionSpawnResult::StartedProcess(child) = &spawn_result {
			if process_group_id.is_none() {
				process_group_id = child.pgid();
			}
		}

		spawn_results.push_back(spawn_result);
	}

	Ok(spawn_results)
}

/// Waits for the children of a cancelled pipeline until the host has ended them
/// or its grace is over. Without a grace they are dropped, which kills them.
async fn leave_to_host(
	children: impl IntoIterator<Item = ExecutionSpawnResult>,
	params: &ExecutionParameters,
) {
	if params.cancel_grace.deadline().is_some() {
		futures::future::join_all(
			children
				.into_iter()
				.map(|child| child.wait_with_grace(params.cancel_token(), &params.cancel_grace)),
		)
		.await;
	}
}

async fn wait_for_pipeline_processes_and_update_status(
	pipeline: &ast::Pipeline,
	mut process_spawn_results: VecDeque<ExecutionSpawnResult>,
	shell: &mut Shell<impl extensions::ShellExtensions>,
	params: &ExecutionParameters,
) -> Result<ExecutionResult, error::Error> {
	let mut result = ExecutionResult::success();
	let mut stopped_children = vec![];
	let mut last_failure_exit_code: Option<ExecutionExitCode> = None;
	let mut first_error = None;

	// Clear our the pipeline status so we can start filling it out.
	shell.last_pipeline_statuses_mut().clear();

	while let Some(child) = process_spawn_results.pop_front() {
		if let Err(error) = ensure_not_cancelled(params) {
			leave_to_host(iter::once(child).chain(process_spawn_results), params).await;
			return Err(error);
		}
		let waited = if !stopped_children.is_empty() {
			child.poll(params.cancel_token()).await
		} else {
			child
				.wait_with_grace(params.cancel_token(), &params.cancel_grace)
				.await
		};
		let wait_result = match waited {
			Ok(wait_result) => wait_result,
			Err(error) if matches!(error.kind(), error::ErrorKind::Interrupted) => {
				leave_to_host(process_spawn_results, params).await;
				return Err(error);
			},
			// An error that ends the command does so once every stage has ended.
			Err(error) => {
				let exit_code = ExecutionExitCode::from(&error);
				first_error.get_or_insert(error);
				ExecutionWaitResult::Completed(exit_code.into())
			},
		};

		match wait_result {
			ExecutionWaitResult::Completed(current_result) => {
				result = current_result;
				shell.set_last_exit_status(result.exit_code.into());
				shell
					.last_pipeline_statuses_mut()
					.push(result.exit_code.into());

				// Track the last failure for pipefail option
				if !result.is_success() {
					last_failure_exit_code = Some(result.exit_code);
				}
			},
			ExecutionWaitResult::Stopped(child) => {
				result = ExecutionResult::stopped();
				shell.set_last_exit_status(result.exit_code.into());
				shell
					.last_pipeline_statuses_mut()
					.push(result.exit_code.into());

				stopped_children.push(jobs::JobTask::External(child));
			},
		}
	}

	// Apply pipefail semantics if enabled
	if shell.options().return_last_failure_from_pipeline {
		if let Some(failure_exit_code) = last_failure_exit_code {
			result.exit_code = failure_exit_code;
		}
	}

	if shell.options().interactive {
		sys::terminal::move_self_to_foreground()?;
	}

	// If there were stopped jobs, then encapsulate the pipeline as a managed job
	// and hand it off to the job manager.
	if !stopped_children.is_empty() {
		let job = shell.jobs_mut().add_as_current(jobs::Job::new(
			stopped_children,
			pipeline.to_string(),
			jobs::JobState::Stopped,
		));

		let formatted = job.to_string();

		// N.B. We use the '\r' to overwrite any ^Z output.
		writeln!(params.stderr(shell), "\r{formatted}")?;
	}

	first_error.map_or(Ok(result), Err)
}

impl<SE: extensions::ShellExtensions> ExecuteInPipeline<SE> for ast::Command {
	async fn execute_in_pipeline(
		&self,
		mut pipeline_context: PipelineExecutionContext<'_, SE>,
		mut params: ExecutionParameters,
	) -> Result<ExecutionSpawnResult, error::Error> {
		ensure_not_cancelled(&params)?;
		if pipeline_context.shell.options().do_not_execute_commands {
			return Ok(ExecutionSpawnResult::Completed(ExecutionResult::success()));
		}

		// Updates the shell with information about the currently executing command.
		pipeline_context.shell.set_current_cmd(self);

		match self {
			Self::Simple(simple) => simple.execute_in_pipeline(pipeline_context, params).await,
			Self::Compound(compound, redirects) => {
				params.disable_command_output_marking();

				// Multi-stage pipelines run each stage in an owned subshell.
				// Spawn compound stages before moving on to downstream stages:
				// inline execution can fill the connecting pipe before its
				// reader exists and deadlock the pipeline.
				let in_pipeline = pipeline_context.in_pipeline;
				match pipeline_context.shell {
					commands::ShellForCommand::OwnedShell { target, .. } if in_pipeline => {
						let mut shell = *target;
						let compound = compound.clone();
						let redirects = redirects.clone();
						let mut params = params;
						let limits = shell.stage_limits.clone().until(params.cancel_token());
						Ok(commands::spawn_stage(limits, async move {
							let result = async {
								if let Some(redirects) = &redirects {
									for redirect in &redirects.0 {
										setup_redirect(&mut shell, &mut params, redirect).await?;
									}
								}
								compound.execute(&mut shell, &params).await
							}
							.await;
							commands::contain_stage_error(result, &shell, &mut params.stderr(&shell))
						}))
					},
					mut shell => {
						if let Some(redirects) = redirects {
							for redirect in &redirects.0 {
								if let Err(error) = setup_redirect(&mut shell, &mut params, redirect).await
								{
									return fail_redirected_command(&shell, &params, error);
								}
							}
						}

						Ok(compound.execute(&mut shell, &params).await?.into())
					},
				}
			},
			Self::Function(func) => {
				params.disable_command_output_marking();
				Ok(func
					.execute(&mut pipeline_context.shell, &params)
					.await?
					.into())
			},
			Self::ExtendedTest(e, redirects) => {
				// Set up any additional redirects.
				if let Some(redirects) = redirects {
					for redirect in &redirects.0 {
						if let Err(error) =
							setup_redirect(&mut pipeline_context.shell, &mut params, redirect).await
						{
							return fail_redirected_command(&pipeline_context.shell, &params, error);
						}
					}
				}

				// Evaluate the extended test expression. Bash reserves status 2 for an
				// invalid regular expression instead of treating it as a non-match.
				let result = match extendedtests::eval_extended_test_expr(
					&e.expr,
					&mut pipeline_context.shell,
					&params,
				)
				.await
				{
					Ok(true) => 0,
					Ok(false) => 1,
					Err(error) if matches!(error.kind(), error::ErrorKind::InvalidRegexError(..)) => 2,
					Err(error) => return Err(error),
				};
				Ok(ExecutionResult::new(result).into())
			},
		}
	}
}

/// Ends a command whose redirection failed, and that command only. The message
/// goes to the standard error that the redirections before the failed one left.
/// A sandbox denial and an interruption still end the script.
fn fail_redirected_command<SE: extensions::ShellExtensions>(
	shell: &Shell<SE>,
	params: &ExecutionParameters,
	error: error::Error,
) -> Result<ExecutionSpawnResult, error::Error> {
	commands::contain_stage_error(Err(error), shell, &mut params.stderr(shell)).map(Into::into)
}

enum WhileOrUntil {
	While,
	Until,
}

impl Execute for ast::CompoundCommand {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		ensure_not_cancelled(params)?;
		match self {
			Self::BraceGroup(ast::BraceGroupCommand { list, .. }) => list.execute(shell, params).await,
			Self::Subshell(ast::SubshellCommand { list, .. }) => {
				// Clone off a new subshell, and run the body of the subshell there.
				// TODO(source-info): Do we need to reset the line number?
				let mut subshell = shell.clone();

				// Handle errors within the subshell context to prevent fatal errors
				// from propagating to the parent shell.
				let subshell_result = match list.execute(&mut subshell, params).await {
					Ok(result) => result,
					Err(error) => {
						// Display the error to stderr, but prevent fatal error propagation
						let mut stderr = params.stderr(shell);
						let _ = shell.display_error(&mut stderr, &error);

						// Convert error to result in subshell context
						error.into_result(&subshell)
					},
				};

				// Preserve the subshell's exit code, but don't honor any of its requests to
				// exit the shell, break out of loops, etc.
				Ok(ExecutionResult::from(subshell_result.exit_code))
			},
			Self::ForClause(f) => f.execute(shell, params).await,
			Self::CaseClause(c) => c.execute(shell, params).await,
			Self::IfClause(i) => i.execute(shell, params).await,
			Self::WhileClause(w) => (WhileOrUntil::While, w).execute(shell, params).await,
			Self::UntilClause(u) => (WhileOrUntil::Until, u).execute(shell, params).await,
			Self::Arithmetic(a) => a.execute(shell, params).await,
			Self::ArithmeticForClause(a) => a.execute(shell, params).await,
			Self::Coprocess(c) => c.execute(shell, params).await,
		}
	}
}

impl Execute for ast::CoprocessCommand {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		execute_coprocess(self, shell, params).await
	}
}

/// Executes a coprocess behind one dyn-erased allocation.
///
/// The coprocess body re-enters command execution (`Command` →
/// `CompoundCommand` → coprocess), which would otherwise close an
/// opaque-type cycle among the unboxed [`Execute`] futures. The allocation
/// is once per `coproc` invocation — process and pipe setup dominate.
fn execute_coprocess<'a, SE: extensions::ShellExtensions>(
	coproc: &'a ast::CoprocessCommand,
	shell: &'a mut Shell<SE>,
	params: &'a ExecutionParameters,
) -> Pin<Box<dyn Future<Output = Result<ExecutionResult, error::Error>> + Send + 'a>> {
	Box::pin(async move {
		ensure_not_cancelled(params)?;
		if shell.options().do_not_execute_commands {
			return Ok(ExecutionResult::success());
		}

		// Resolve the name of the variable that will receive the coprocess's file
		// descriptors.
		let name = coproc
			.name
			.as_ref()
			.map_or_else(|| "COPROC".to_string(), |w| w.to_string());

		if !valid_variable_name(&name) {
			writeln!(params.stderr(shell), "coproc {name}: not a valid identifier")?;
			return Ok(ExecutionExitCode::GeneralError.into());
		}

		// Set up the pipes that we'll use to communicate with the coprocess.
		let (stdin_reader, stdin_writer) = io::pipe()?;
		let (stdout_reader, stdout_writer) = io::pipe()?;

		// Allocate new fds in the (parent) shell for the read end of the coprocess's
		// stdout and the write end of the coprocess's stdin.
		let stdout_fd = shell.open_files_mut().add(stdout_reader.into())?;
		let stdin_fd = shell.open_files_mut().add(stdin_writer.into())?;

		// Crete a subshell that the coprocess will own and run in.
		let mut child_shell = shell.clone();
		child_shell.options_mut().interactive = false;
		// The ends of the parent are closed in it. With its own copy of the writing
		// end of its input it would never see the end of that.
		child_shell.open_files_mut().remove_fd(stdout_fd);
		child_shell.open_files_mut().remove_fd(stdin_fd);

		// Setup redirection for the coprocess's shell's stdin/stdout.
		let mut child_params = params.clone();
		child_params
			.open_files
			.set_fd(OpenFiles::STDIN_FD, stdin_reader.into());
		child_params
			.open_files
			.set_fd(OpenFiles::STDOUT_FD, stdout_writer.into());

		let body = coproc.body.clone();
		let run = async move |mut child_shell: Shell<SE>, child_params: ExecutionParameters| {
			let cancel_token = child_params.cancel_token();
			let cancel_grace = child_params.cancel_grace.clone();
			let pipeline_context = PipelineExecutionContext {
				shell:            commands::ShellForCommand::ParentShell(&mut child_shell),
				process_group_id: None,
				in_pipeline:      false,
			};
			let spawn_result = body
				.execute_in_pipeline(pipeline_context, child_params)
				.await?;
			match spawn_result
				.wait_with_grace(cancel_token, &cancel_grace)
				.await?
			{
				ExecutionWaitResult::Completed(result) => Ok(result),
				ExecutionWaitResult::Stopped(_) => Ok(ExecutionResult::stopped()),
			}
		};
		let join_handle = background::spawn_job(JobPlace::Thread, child_shell, child_params, run);

		let job = shell.jobs_mut().add_as_current(jobs::Job::new(
			[jobs::JobTask::Internal(join_handle)],
			format!("coproc {name}"),
			jobs::JobState::Running,
		));
		let job_id = job.id;

		// Fill out the fd variable.
		let arr_value = ShellValue::from(vec![stdout_fd.to_string(), stdin_fd.to_string()]);
		shell
			.env_mut()
			.set_global(name.clone(), ShellVariable::new(arr_value))?;

		// Set the job ID for the coprocess in a separate variable with the _PID suffix.
		let pid_name = format!("{name}_PID");
		shell
			.env_mut()
			.set_global(pid_name, ShellVariable::new(job_id.to_string()))?;

		Ok(ExecutionResult::success())
	})
}

impl Execute for ast::ForClauseCommand {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		ensure_not_cancelled(params)?;
		let mut result = ExecutionResult::success();

		// If we were given explicit words to iterate over, then expand them all, with
		// splitting enabled.
		let mut expanded_values = vec![];
		if let Some(unexpanded_values) = &self.values {
			for value in unexpanded_values {
				let mut expanded = expansion::full_expand_and_split_word(shell, params, value).await?;
				expanded_values.append(&mut expanded);
			}
		} else {
			// Otherwise, we use the current positional parameters.
			expanded_values.extend_from_slice(shell.current_shell_args());
		}

		for value in expanded_values {
			ensure_not_cancelled(params)?;
			if shell.options().print_commands_and_arguments {
				if let Some(unexpanded_values) = &self.values {
					shell
						.trace_command(
							params,
							std::format!(
								"for {} in {}",
								self.variable_name,
								unexpanded_values.iter().join(" ")
							),
						)
						.await;
				} else {
					shell
						.trace_command(params, std::format!("for {}", self.variable_name))
						.await;
				}
			}

			// Update the variable.
			shell.env_mut().update_or_add(
				&self.variable_name,
				ShellValueLiteral::Scalar(value),
				|_| Ok(()),
				EnvironmentLookup::Anywhere,
				EnvironmentScope::Global,
			)?;

			result = self.body.list.execute(shell, params).await?;
			if result.is_return_or_exit() {
				break;
			}

			let is_break = result.is_break();

			result.next_control_flow = result.next_control_flow.try_decrement_loop_levels();

			if is_break || result.is_continue() {
				break;
			}
		}

		shell.set_last_exit_status(result.exit_code.into());
		Ok(result)
	}
}

impl Execute for ast::CaseClauseCommand {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		ensure_not_cancelled(params)?;
		// N.B. One would think it makes sense to trace the expanded value being
		// switched on, but that's not it.
		if shell.options().print_commands_and_arguments {
			shell
				.trace_command(params, std::format!("case {} in", self.value))
				.await;
		}

		let expanded_value = expansion::basic_expand_word(shell, params, &self.value).await?;
		let mut result: ExecutionResult = ExecutionResult::success();
		let mut force_execute_next_case = false;

		for case in &self.cases {
			ensure_not_cancelled(params)?;
			if force_execute_next_case {
				force_execute_next_case = false;
			} else {
				let mut matches = false;
				for pattern in &case.patterns {
					let expanded_pattern = expansion::basic_expand_pattern(shell, params, pattern)
						.await?
						.set_extended_globbing(shell.options().extended_globbing)
						.set_case_insensitive(shell.options().case_insensitive_conditionals);

					if expanded_pattern.exactly_matches(expanded_value.as_str())? {
						matches = true;
						break;
					}
				}

				if !matches {
					continue;
				}
			}

			result = if let Some(case_cmd) = &case.cmd {
				case_cmd.execute(shell, params).await?
			} else {
				ExecutionResult::success()
			};

			// Check for early return (return/exit) or loop control flow (break/continue)
			if !result.is_normal_flow() {
				break;
			}

			match case.post_action {
				ast::CaseItemPostAction::ExitCase => break,
				ast::CaseItemPostAction::UnconditionallyExecuteNextCaseItem => {
					force_execute_next_case = true;
				},
				ast::CaseItemPostAction::ContinueEvaluatingCases => (),
			}
		}

		shell.set_last_exit_status(result.exit_code.into());

		Ok(result)
	}
}

impl Execute for ast::IfClauseCommand {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		ensure_not_cancelled(params)?;
		// Execute condition with errexit suppressed
		let mut condition_params = params.clone();
		condition_params.suppress_errexit = true;
		let condition = self.condition.execute(shell, &condition_params).await?;

		// Check if the condition itself resulted in non-normal control flow.
		if !condition.is_normal_flow() {
			return Ok(condition);
		}

		if condition.is_success() {
			return self.then.execute(shell, params).await;
		}

		if let Some(elses) = &self.elses {
			for else_clause in elses {
				ensure_not_cancelled(params)?;
				match &else_clause.condition {
					Some(else_condition) => {
						let else_condition_result =
							else_condition.execute(shell, &condition_params).await?;

						// Check if the elif condition caused non-normal control flow.
						if !else_condition_result.is_normal_flow() {
							return Ok(else_condition_result);
						}

						if else_condition_result.is_success() {
							return else_clause.body.execute(shell, params).await;
						}
					},
					None => {
						return else_clause.body.execute(shell, params).await;
					},
				}
			}
		}

		// If we got down here, then no branch was taken; we make sure to
		// reset the last exit status to success and then return success.
		let result = ExecutionResult::success();
		shell.set_last_exit_status(result.exit_code.into());

		Ok(result)
	}
}

impl Execute for (WhileOrUntil, &ast::WhileOrUntilClauseCommand) {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		ensure_not_cancelled(params)?;
		let is_while = match self.0 {
			WhileOrUntil::While => true,
			WhileOrUntil::Until => false,
		};
		let test_condition = &self.1.0;
		let body = &self.1.1;

		let mut result = ExecutionResult::success();

		// Execute loop condition with errexit suppressed
		let mut condition_params = params.clone();
		condition_params.suppress_errexit = true;

		loop {
			ensure_not_cancelled(params)?;
			let condition_result = test_condition.execute(shell, &condition_params).await?;

			// Update status for condition
			shell.set_last_exit_status(condition_result.exit_code.into());

			if !condition_result.is_normal_flow() {
				result = condition_result;

				// If the condition has break/continue, the while/until loop itself
				// consumes one level. We need to decrement the level before returning.
				result.next_control_flow = result.next_control_flow.try_decrement_loop_levels();
				break;
			}

			if condition_result.is_success() != is_while {
				break;
			}

			result = body.list.execute(shell, params).await?;
			if result.is_return_or_exit() {
				break;
			}

			let is_break = result.is_break();

			result.next_control_flow = result.next_control_flow.try_decrement_loop_levels();

			if is_break || result.is_continue() {
				break;
			}
		}

		shell.set_last_exit_status(result.exit_code.into());
		Ok(result)
	}
}

impl Execute for ast::ArithmeticCommand {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		ensure_not_cancelled(params)?;
		let value = self.expr.eval(shell, params, true).await?;
		let result = if value != 0 {
			ExecutionResult::success()
		} else {
			ExecutionResult::general_error()
		};

		shell.set_last_exit_status(result.exit_code.into());

		Ok(result)
	}
}

impl Execute for ast::ArithmeticForClauseCommand {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		ensure_not_cancelled(params)?;
		let mut result = ExecutionResult::success();
		if let Some(initializer) = &self.initializer {
			initializer.eval(shell, params, true).await?;
		}

		loop {
			ensure_not_cancelled(params)?;
			if let Some(condition) = &self.condition {
				// An empty condition (e.g., `for (( ; ; ))`) means "always true".
				if !condition.value.is_empty() && condition.eval(shell, params, true).await? == 0 {
					break;
				}
			}

			result = self.body.list.execute(shell, params).await?;
			if result.is_return_or_exit() {
				break;
			}

			let is_break = result.is_break();

			result.next_control_flow = result.next_control_flow.try_decrement_loop_levels();

			if is_break || result.is_continue() {
				break;
			}

			if let Some(updater) = &self.updater {
				updater.eval(shell, params, true).await?;
			}
		}

		shell.set_last_exit_status(result.exit_code.into());
		Ok(result)
	}
}

impl Execute for ast::FunctionDefinition {
	async fn execute<SE: extensions::ShellExtensions>(
		&self,
		shell: &mut Shell<SE>,
		_params: &ExecutionParameters,
	) -> Result<ExecutionResult, error::Error> {
		let func_name = self.fname.value.to_string();

		// In POSIX mode, function names can't shadow special builtins.
		if shell.options().posix_mode
			&& shell
				.builtins()
				.get(&func_name)
				.is_some_and(|r| r.special_builtin)
		{
			return Err(
				error::Error::from(error::ErrorKind::FunctionNameShadowsSpecialBuiltin {
					name: func_name,
				})
				.into_fatal(),
			);
		}

		// The function definition's source context should be the same as the current
		// frame so we directly pass that through.
		let source_info = shell
			.call_stack()
			.current_frame()
			.map_or_else(SourceInfo::default, |frame| frame.adjusted_source_info());
		shell.define_func(func_name, self.clone(), &source_info);

		let result = ExecutionResult::success();
		shell.set_last_exit_status(result.exit_code.into());

		Ok(result)
	}
}

#[allow(
	clippy::too_many_lines,
	reason = "command execution keeps shell semantics in one control-flow path"
)]
impl<SE: extensions::ShellExtensions> ExecuteInPipeline<SE> for ast::SimpleCommand {
	async fn execute_in_pipeline(
		&self,
		mut context: PipelineExecutionContext<'_, SE>,
		mut params: ExecutionParameters,
	) -> Result<ExecutionSpawnResult, error::Error> {
		ensure_not_cancelled(&params)?;
		let prefix_iter = self.prefix.as_ref().map(|s| s.0.iter()).unwrap_or_default();
		let suffix_iter = self.suffix.as_ref().map(|s| s.0.iter()).unwrap_or_default();
		let cmd_name_items = self
			.word_or_name
			.as_ref()
			.map(|won| CommandPrefixOrSuffixItem::Word(won.clone()));

		params.kept_by_exec = is_exec_of_redirections(self);
		let mut assignments = vec![];
		let mut args: Vec<CommandArg> = vec![];
		let mut command_takes_assignments = false;

		// Capture the status change count before expansion, so we can detect
		// if expansion (e.g., command substitution) set an exit status.
		let status_change_count_before_expansion = context.shell.last_exit_status_change_count();

		for item in prefix_iter.chain(cmd_name_items.iter()).chain(suffix_iter) {
			ensure_not_cancelled(&params)?;
			match item {
				CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
					if let Err(e) = setup_redirect(&mut context.shell, &mut params, redirect).await {
						if matches!(e.kind(), error::ErrorKind::Interrupted) {
							return Err(e);
						}
						writeln!(params.stderr(&context.shell), "error: {e}")?;
						return Ok(ExecutionResult::general_error().into());
					}
				},
				CommandPrefixOrSuffixItem::ProcessSubstitution(kind, subshell_command) => {
					params.disable_command_output_marking();
					let (installed_fd_num, substitution_file) =
						setup_process_substitution(&context.shell, &params, kind, subshell_command)?;

					params
						.open_files
						.set_fd(installed_fd_num, substitution_file);

					args.push(CommandArg::String(std::format!("/dev/fd/{installed_fd_num}")));
				},
				CommandPrefixOrSuffixItem::AssignmentWord(assignment, word) => {
					if args.is_empty() {
						// If we haven't yet seen any arguments, then this must be a proper
						// scoped assignment. Add it to the list we're accumulating.
						assignments.push(assignment);
					} else {
						if command_takes_assignments {
							// This looks like an assignment, and the command being invoked is a
							// well-known builtin that takes arguments that need to function like
							// assignments (but which are processed by the builtin).
							let expanded =
								expand_assignment(&mut context.shell, &params, assignment).await?;
							args.push(CommandArg::Assignment(expanded));
						} else {
							// This *looks* like an assignment, but it's really a string we should
							// fully treat as a regular looking
							// argument.
							let mut next_args =
								expansion::full_expand_and_split_word(&mut context.shell, &params, word)
									.await?
									.into_iter()
									.map(CommandArg::String)
									.collect();
							args.append(&mut next_args);
						}
					}
				},
				CommandPrefixOrSuffixItem::Word(arg) => {
					let mut next_args =
						expansion::full_expand_and_split_word(&mut context.shell, &params, arg).await?;

					if args.is_empty() {
						if let Some(cmd_name) = next_args.first() {
							if let Some(alias_value) = context.shell.aliases().get(cmd_name.as_str()) {
								//
								// TODO(#57): This is a total hack; aliases are supposed to be
								// handled much earlier in the process.
								//
								let mut alias_pieces: Vec<_> = alias_value
									.split_ascii_whitespace()
									.map(|i| i.to_owned())
									.collect();

								next_args.remove(0);
								alias_pieces.append(&mut next_args);

								next_args = alias_pieces;
							}

							let first_arg = next_args[0].as_str();

							// Check if we're going to be invoking a special declaration builtin.
							// That will change how we parse and process args.
							if context
								.shell
								.builtins()
								.get(first_arg)
								.is_some_and(|r| !r.disabled && r.declaration_builtin)
							{
								command_takes_assignments = true;
							}
						}
					}

					let mut next_args = next_args.into_iter().map(CommandArg::String).collect();
					args.append(&mut next_args);
				},
			}
		}

		// If we have a command, then execute it.
		if let Some(CommandArg::String(cmd_name)) = args.first().cloned() {
			let mut stderr = params.stderr(&context.shell);

			let (owned_shell, parent_shell) = match context.shell {
				commands::ShellForCommand::ParentShell(shell) => (None, shell),
				commands::ShellForCommand::OwnedShell { target, parent } => (Some(target), parent),
			};

			let shell = if let Some(owned_shell) = owned_shell {
				commands::ShellForCommand::OwnedShell { target: owned_shell, parent: parent_shell }
			} else {
				commands::ShellForCommand::ParentShell(parent_shell)
			};

			let context = PipelineExecutionContext {
				shell,
				process_group_id: context.process_group_id,
				in_pipeline: context.in_pipeline,
			};

			match execute_command(context, params, cmd_name, assignments, args).await {
				Ok(result) => Ok(result),
				Err(err) => {
					let _ = parent_shell.display_error(&mut stderr, &err);

					let result = err.into_result(parent_shell);
					Ok(result.into())
				},
			}
		} else {
			// No command to run; assignments must be applied to this shell.
			for assignment in assignments {
				// Apply the assignment. Don't mark as fatal - let errors be handled
				// at the program level so multiple complete_commands can execute independently.
				apply_assignment(
					assignment,
					&mut context.shell,
					&params,
					false,
					None,
					EnvironmentScope::Global,
				)
				.await?;
			}

			// Assignment-only statements clear $_ (set to empty string).
			// This matches bash behavior where assignments don't have a "last
			// argument".
			context.shell.update_last_arg_variable(None);

			// We need to set the last exit status to indicate assignment success,
			// but only if there was no status set during expansion. We use the
			// status count captured before expansion to detect if command
			// substitution (or other expansion) set an exit status.
			if status_change_count_before_expansion == context.shell.last_exit_status_change_count() {
				context.shell.set_last_exit_status(0);
			}

			// Return the last exit status we have; in some cases, an expansion
			// might result in a non-zero exit status stored in the shell.
			Ok(ExecutionResult::new(context.shell.last_exit_status()).into())
		}
	}
}

async fn execute_command(
	mut context: PipelineExecutionContext<'_, impl extensions::ShellExtensions>,
	params: ExecutionParameters,
	cmd_name: String,
	assignments: Vec<&ast::Assignment>,
	args: Vec<CommandArg>,
) -> Result<ExecutionSpawnResult, error::Error> {
	// Push a new ephemeral environment scope for the duration of the command. We'll
	// set command-scoped variable assignments after doing so, and revert them
	// before returning.
	let mut guard = ScopeGuard::new(&mut context.shell, EnvironmentScope::Command);

	for assignment in &assignments {
		// Ensure it's tagged as exported and created in the command scope.
		apply_assignment(
			assignment,
			guard.shell(),
			&params,
			true,
			Some(EnvironmentScope::Command),
			EnvironmentScope::Command,
		)
		.await?;
	}

	if guard.shell().options().print_commands_and_arguments {
		guard
			.shell()
			.trace_command(&params, args.iter().map(|arg| arg.quote_for_tracing()).join(" "))
			.await;
	}

	guard.detach();
	drop(guard);

	// Construct the command struct.
	let mut cmd = commands::SimpleCommand::new(context.shell, params, cmd_name, args);
	cmd.process_group_id = context.process_group_id;
	cmd.in_pipeline = context.in_pipeline;

	// Arrange to pop off that ephemeral environment scope.
	cmd.post_execute = Some(|shell| shell.env_mut().pop_scope(EnvironmentScope::Command));

	// Run through any pre-execution hooks as best effort.
	let _ = commands::on_preexecute(&mut cmd).await;

	// Execute
	// TODO(jobs): do we need to move self back to foreground on error here?
	cmd.execute().await
}

async fn expand_assignment(
	shell: &mut Shell<impl extensions::ShellExtensions>,
	params: &ExecutionParameters,
	assignment: &ast::Assignment,
) -> Result<ast::Assignment, error::Error> {
	let value = expand_assignment_value(shell, params, &assignment.value).await?;
	Ok(ast::Assignment {
		name: basic_expand_assignment_name(shell, params, &assignment.name).await?,
		value,
		append: assignment.append,
		loc: assignment.loc.clone(),
	})
}

async fn basic_expand_assignment_name(
	shell: &mut Shell<impl extensions::ShellExtensions>,
	params: &ExecutionParameters,
	name: &ast::AssignmentName,
) -> Result<ast::AssignmentName, error::Error> {
	match name {
		ast::AssignmentName::VariableName(name) => {
			let expanded = expansion::basic_expand_word(shell, params, name).await?;
			Ok(ast::AssignmentName::VariableName(expanded))
		},
		ast::AssignmentName::ArrayElementName(name, index) => {
			let expanded_name = expansion::basic_expand_word(shell, params, name).await?;
			let expanded_index = expansion::basic_expand_word(shell, params, index).await?;
			Ok(ast::AssignmentName::ArrayElementName(expanded_name, expanded_index))
		},
	}
}

async fn expand_assignment_value(
	shell: &mut Shell<impl extensions::ShellExtensions>,
	params: &ExecutionParameters,
	value: &ast::AssignmentValue,
) -> Result<ast::AssignmentValue, error::Error> {
	let expanded = match value {
		ast::AssignmentValue::Scalar(s) => {
			let expanded_word = expansion::basic_expand_assignment_word(shell, params, s).await?;
			ast::AssignmentValue::Scalar(ast::Word::from(expanded_word))
		},
		ast::AssignmentValue::Array(arr) => {
			let mut expanded_values = vec![];
			for (key, value) in arr {
				if let Some(k) = key {
					let expanded_key = expansion::basic_expand_assignment_word(shell, params, k)
						.await?
						.into();
					let expanded_value = expansion::basic_expand_assignment_word(shell, params, value)
						.await?
						.into();
					expanded_values.push((Some(expanded_key), expanded_value));
				} else {
					// Array elements are treated as regular words, not assignments
					let split_expanded_value =
						expansion::full_expand_and_split_word(shell, params, value).await?;
					for expanded_value in split_expanded_value {
						expanded_values.push((None, expanded_value.into()));
					}
				}
			}

			ast::AssignmentValue::Array(expanded_values)
		},
	};

	Ok(expanded)
}

#[expect(
	clippy::too_many_lines,
	reason = "assignment semantics require all variable forms together"
)]
async fn apply_assignment(
	assignment: &ast::Assignment,
	shell: &mut Shell<impl extensions::ShellExtensions>,
	params: &ExecutionParameters,
	mut export: bool,
	required_scope: Option<EnvironmentScope>,
	creation_scope: EnvironmentScope,
) -> Result<(), error::Error> {
	// Figure out if we are trying to assign to a variable or assign to an element
	// of an existing array.
	let mut array_index;
	let variable_name = match &assignment.name {
		ast::AssignmentName::VariableName(name) => {
			array_index = None;
			name
		},
		ast::AssignmentName::ArrayElementName(name, index) => {
			let expanded = expansion::basic_expand_word(shell, params, index).await?;
			array_index = Some(expanded);
			name
		},
	};

	// Expand the values.
	let new_value = match &assignment.value {
		ast::AssignmentValue::Scalar(unexpanded_value) => {
			let value =
				expansion::basic_expand_assignment_word(shell, params, unexpanded_value).await?;
			ShellValueLiteral::Scalar(value)
		},
		ast::AssignmentValue::Array(unexpanded_values) => {
			let mut elements = vec![];
			for (unexpanded_key, unexpanded_value) in unexpanded_values {
				let key = match unexpanded_key {
					Some(unexpanded_key) => Some(
						expansion::basic_expand_assignment_word(shell, params, unexpanded_key).await?,
					),
					None => None,
				};

				if key.is_some() {
					let value =
						expansion::basic_expand_assignment_word(shell, params, unexpanded_value).await?;
					elements.push((key, value));
				} else {
					// Array elements are treated as regular words, not assignments
					let values =
						expansion::full_expand_and_split_word(shell, params, unexpanded_value).await?;
					for value in values {
						elements.push((None, value));
					}
				}
			}
			ShellValueLiteral::Array(ArrayLiteral(elements))
		},
	};

	if shell.options().print_commands_and_arguments {
		let op = if assignment.append { "+=" } else { "=" };
		shell
			.trace_command(params, std::format!("{}{op}{new_value}", assignment.name))
			.await;
	}

	// See if we need to eval an array index.
	if let Some(idx) = &array_index {
		let will_be_indexed_array = if let Some((_, existing_value)) = shell.env().get(variable_name)
		{
			matches!(
				existing_value.value(),
				ShellValue::IndexedArray(_) | ShellValue::Unset(ShellValueUnsetType::IndexedArray)
			)
		} else {
			true
		};

		if will_be_indexed_array {
			array_index = Some(
				arithmetic::expand_and_eval(shell, params, idx.as_str(), false)
					.await?
					.to_string(),
			);
		}
	}

	// Read option before taking mutable borrow on env.
	let export_variables_on_modification = shell.options().export_variables_on_modification;

	// See if we can find an existing value associated with the variable.
	if let Some((existing_value_scope, existing_value)) =
		shell.env_mut().get_mut(variable_name.as_str())
	{
		if required_scope.is_none() || Some(existing_value_scope) == required_scope {
			if let Some(array_index) = array_index {
				match new_value {
					ShellValueLiteral::Scalar(s) => {
						existing_value.assign_at_index(array_index, s, assignment.append)?;
					},
					ShellValueLiteral::Array(_) => {
						return Err(error::ErrorKind::AssigningListToArrayMember.into());
					},
				}
			} else {
				if !export
					&& export_variables_on_modification
					&& !matches!(new_value, ShellValueLiteral::Array(_))
				{
					export = true;
				}

				existing_value.assign(new_value, assignment.append)?;
			}

			if export {
				existing_value.export();
			}

			// That's it!
			return Ok(());
		}
	}

	// If we fell down here, then we need to add it.
	let new_value = if let Some(array_index) = array_index {
		match new_value {
			ShellValueLiteral::Scalar(s) => {
				ShellValue::indexed_array_from_literals(ArrayLiteral(vec![(Some(array_index), s)]))
			},
			ShellValueLiteral::Array(_) => {
				return Err(error::ErrorKind::AssigningListToArrayMember.into());
			},
		}
	} else {
		match new_value {
			ShellValueLiteral::Scalar(s) => {
				export = export || shell.options().export_variables_on_modification;
				ShellValue::String(s)
			},
			ShellValueLiteral::Array(values) => ShellValue::indexed_array_from_literals(values),
		}
	};

	let mut new_var = ShellVariable::new(new_value);

	if export {
		new_var.export();
	}

	shell.env_mut().add(variable_name, new_var, creation_scope)
}

#[expect(
	clippy::too_many_lines,
	reason = "redirect semantics require every redirection form together"
)]
pub(crate) async fn setup_redirect(
	shell: &mut Shell<impl extensions::ShellExtensions>,
	params: &'_ mut ExecutionParameters,
	redirect: &ast::IoRedirect,
) -> Result<(), error::Error> {
	params.disable_command_output_marking();
	match redirect {
		ast::IoRedirect::OutputAndError(f, append) => {
			let mut expanded_fields = expansion::full_expand_and_split_word(shell, params, f).await?;
			if expanded_fields.len() != 1 {
				return Err(error::ErrorKind::InvalidRedirection.into());
			}

			let expanded_file_path = expanded_fields.remove(0);
			setup_redirect_output_and_error_to(shell, params, &expanded_file_path, *append).await?;
		},

		ast::IoRedirect::File(specified_fd_num, kind, target) => {
			match target {
				ast::IoFileRedirectTarget::Filename(f) => {
					let mut options = fs::File::options();

					let mut expanded_fields =
						expansion::full_expand_and_split_word(shell, params, f).await?;

					if expanded_fields.len() != 1 {
						return Err(error::ErrorKind::InvalidRedirection.into());
					}

					let expanded_file_path: PathBuf =
						shell.absolute_path(Path::new(expanded_fields.remove(0).as_str()));

					let default_fd_if_unspecified = get_default_fd_for_redirect_kind(kind);
					let access = match kind {
						ast::IoFileRedirectKind::Read => {
							options.read(true);
							PathAccess::Read
						},
						ast::IoFileRedirectKind::Write => {
							if shell
								.options()
								.disallow_overwriting_regular_files_via_output_redirection
							{
								// A protected execution cannot inspect before opening: use an
								// atomic create-new admission instead. Unprotected shells retain
								// the historical regular-file-only noclobber behavior.
								if params.path_policy().is_some() || expanded_file_path.is_file() {
									options.create_new(true);
									options.write(true);
									PathAccess::CreateNew
								} else {
									options.create(true);
									options.write(true);
									PathAccess::Write
								}
							} else {
								options.create(true);
								options.write(true);
								options.truncate(true);
								PathAccess::Truncate
							}
						},
						ast::IoFileRedirectKind::Append => {
							options.create(true);
							options.append(true);
							PathAccess::Append
						},
						ast::IoFileRedirectKind::ReadAndWrite => {
							options.create(true);
							options.read(true);
							options.write(true);
							PathAccess::ReadWrite
						},
						ast::IoFileRedirectKind::Clobber => {
							options.create(true);
							options.write(true);
							options.truncate(true);
							PathAccess::Truncate
						},
						ast::IoFileRedirectKind::DuplicateInput => {
							options.read(true);
							PathAccess::Read
						},
						ast::IoFileRedirectKind::DuplicateOutput => {
							options.create(true);
							options.write(true);
							PathAccess::Write
						},
					};

					let fd_num = specified_fd_num.unwrap_or(default_fd_if_unspecified);
					let opened_file =
						open_redirection(shell, &options, &expanded_file_path, params, access).await?;
					#[cfg(target_os = "linux")]
					let opened_file = if access == PathAccess::Read {
						confine_opened_file(params, opened_file)
							.await
							.map_err(|error| redirection_error(&expanded_file_path, &error))?
					} else {
						opened_file
					};

					params.open_files.set_fd(fd_num, opened_file);
				},

				ast::IoFileRedirectTarget::Fd(fd) => {
					let default_fd_if_unspecified = match kind {
						ast::IoFileRedirectKind::DuplicateInput => 0,
						ast::IoFileRedirectKind::DuplicateOutput => 1,
						_ => {
							return Err(
								error::ErrorKind::InternalError(format!(
									"unexpected redirect kind for file descriptor target: {kind:?}"
								))
								.into(),
							);
						},
					};

					let fd_num = specified_fd_num.unwrap_or(default_fd_if_unspecified);

					if let Some(f) = params.try_fd(shell, *fd) {
						let target_file = f.try_clone()?;

						params.open_files.set_fd(fd_num, target_file);
					} else {
						return Err(error::ErrorKind::BadFileDescriptor(*fd).into());
					}
				},

				ast::IoFileRedirectTarget::Duplicate(word) => {
					let default_fd_if_unspecified = match kind {
						ast::IoFileRedirectKind::DuplicateInput => 0,
						ast::IoFileRedirectKind::DuplicateOutput => 1,
						_ => {
							return Err(
								error::ErrorKind::InternalError(format!(
									"unexpected redirect kind for duplicate target: {kind:?}"
								))
								.into(),
							);
						},
					};

					let fd_num = specified_fd_num.unwrap_or(default_fd_if_unspecified);

					let mut expanded_fields =
						expansion::full_expand_and_split_word(shell, params, word).await?;

					if expanded_fields.len() != 1 {
						return Err(error::ErrorKind::InvalidRedirection.into());
					}

					let mut expanded = expanded_fields.remove(0);

					let dash = if expanded.ends_with('-') {
						expanded.pop();
						true
					} else {
						false
					};

					if expanded.is_empty() {
						// Nothing to do
					} else if expanded.chars().all(|c: char| c.is_ascii_digit()) {
						let source_fd_num = expanded
							.parse::<ShellFd>()
							.map_err(|_| error::ErrorKind::InvalidRedirection)?;

						// Duplicate the fd.
						let target_file = if let Some(f) = params.try_fd(shell, source_fd_num) {
							f.try_clone()?
						} else {
							return Err(error::ErrorKind::BadFileDescriptor(source_fd_num).into());
						};

						params.open_files.set_fd(fd_num, target_file);
					} else if fd_num == 1 && !dash {
						// Special case for compatibility: redirect stdout and stderr to the file
						// given by `expanded`.
						setup_redirect_output_and_error_to(
							shell, params, &expanded, false, /* append? */
						)
						.await?;
					} else {
						return Err(error::ErrorKind::InvalidRedirection.into());
					}

					if dash {
						// Close the specified fd. Ignore it if it's not valid.
						params.open_files.remove_fd(fd_num);
					}
				},

				ast::IoFileRedirectTarget::ProcessSubstitution(substitution_kind, subshell_cmd) => {
					match kind {
						ast::IoFileRedirectKind::Read
						| ast::IoFileRedirectKind::Write
						| ast::IoFileRedirectKind::Append
						| ast::IoFileRedirectKind::ReadAndWrite
						| ast::IoFileRedirectKind::Clobber => {
							// Nothing names the descriptor that an argument would get. After an
							// `exec` it would stay open unseen, and a `>( )` never see the end of
							// its input.
							let (_, target_file) =
								setup_process_substitution(shell, params, substitution_kind, subshell_cmd)?;

							let fd_num =
								specified_fd_num.unwrap_or_else(|| get_default_fd_for_redirect_kind(kind));

							params.open_files.set_fd(fd_num, target_file);
						},
						_ => {
							return Err(
								error::ErrorKind::InternalError(format!(
									"process substitution used with invalid redirect kind: {kind:?}"
								))
								.into(),
							);
						},
					}
				},
			}
		},

		ast::IoRedirect::HereDocument(fd_num, io_here) => {
			// If not specified, default to stdin (fd 0).
			let fd_num = fd_num.unwrap_or(0);

			// Expand if required.
			let io_here_doc = if io_here.requires_expansion {
				expansion::basic_expand_heredoc_word(shell, params, &io_here.doc).await?
			} else {
				io_here.doc.flatten()
			};

			let f = setup_open_file_with_contents(io_here_doc.as_str())?;

			params.open_files.set_fd(fd_num, f);
		},

		ast::IoRedirect::HereString(fd_num, word) => {
			// If not specified, default to stdin (fd 0).
			let fd_num = fd_num.unwrap_or(0);

			let mut expanded_word = expansion::basic_expand_word(shell, params, word).await?;
			expanded_word.push('\n');

			let f = setup_open_file_with_contents(expanded_word.as_str())?;

			params.open_files.set_fd(fd_num, f);
		},
	}

	Ok(())
}
/// Puts what a sandboxed command may get in the place of a file that a
/// redirection just opened for reading (see
/// [`crate::sys::commands::confine_input`]). Done here, before the file has a
/// duplicate, every command and builtin that uses the descriptor reads on from
/// where the last one stopped, as with the file itself. Without a launcher the
/// file stays. A file too large to copy fails the redirection.
#[cfg(target_os = "linux")]
async fn confine_opened_file(params: &ExecutionParameters, file: OpenFile) -> io::Result<OpenFile> {
	if !params
		.spawn_wrapper()
		.is_some_and(|wrapper| wrapper.confines())
	{
		return Ok(file);
	}
	let file = match file {
		OpenFile::File(file) => file,
		other => return Ok(other),
	};
	let policy = params.path_policy().cloned();
	// A large file takes a while to copy.
	tokio::task::spawn_blocking(move || {
		crate::sys::commands::confine_input(file, |path| {
			policy.is_some_and(|policy| policy.admits_write(path))
		})
	})
	.await
	.map_err(io::Error::other)?
	.map(OpenFile::from)
}

/// Opens the file of a redirection. For a named pipe that waits until its other
/// end is open too, but blocks no thread.
async fn open_redirection(
	shell: &Shell<impl extensions::ShellExtensions>,
	options: &fs::OpenOptions,
	path: &Path,
	params: &ExecutionParameters,
	access: PathAccess,
) -> Result<OpenFile, error::Error> {
	let opened = shell.open_file_or_wait(options, path, params, access).await;
	opened.map_err(|error| {
		if error.kind() == io::ErrorKind::Interrupted {
			error::ErrorKind::Interrupted.into()
		} else {
			redirection_error(path, &error).into()
		}
	})
}

fn redirection_error(path: &Path, error: &io::Error) -> error::ErrorKind {
	PathDenied::from_open(error).map_or_else(
		|| {
			error::ErrorKind::RedirectionFailure(path.to_string_lossy().to_string(), error.to_string())
		},
		error::ErrorKind::PathDenied,
	)
}

/// Sets up redirection of both stdout and stderr to the same file, given by
/// `file_path`.
///
/// # Arguments
///
/// * `shell` - The shell instance.
/// * `params` - The execution parameters to modify.
/// * `file_path` - The path to the file to redirect output and error to.
/// * `append` - Whether to append. If `false`, the file will be truncated.
async fn setup_redirect_output_and_error_to(
	shell: &Shell<impl extensions::ShellExtensions>,
	params: &mut ExecutionParameters,
	file_path: &str,
	append: bool,
) -> Result<(), error::Error> {
	let abs_file_path: PathBuf = shell.absolute_path(Path::new(file_path));

	let mut file_options = fs::File::options();
	file_options
		.create(true)
		.write(true)
		.truncate(!append)
		.append(append);

	let access = if append {
		PathAccess::Append
	} else {
		PathAccess::Truncate
	};
	let stdout_file = open_redirection(shell, &file_options, &abs_file_path, params, access).await?;

	let stderr_file = stdout_file.try_clone()?;

	params.open_files.set_fd(OpenFiles::STDOUT_FD, stdout_file);
	params.open_files.set_fd(OpenFiles::STDERR_FD, stderr_file);

	Ok(())
}

const fn get_default_fd_for_redirect_kind(kind: &ast::IoFileRedirectKind) -> ShellFd {
	match kind {
		ast::IoFileRedirectKind::Read => 0,
		ast::IoFileRedirectKind::Write => 1,
		ast::IoFileRedirectKind::Append => 1,
		ast::IoFileRedirectKind::ReadAndWrite => 0,
		ast::IoFileRedirectKind::Clobber => 1,
		ast::IoFileRedirectKind::DuplicateInput => 0,
		ast::IoFileRedirectKind::DuplicateOutput => 1,
	}
}

/// Whether `command` is an `exec` that opens files for the shell itself.
fn is_exec_of_redirections(command: &ast::SimpleCommand) -> bool {
	command
		.word_or_name
		.as_ref()
		.is_some_and(|name| &*name.value == "exec")
		&& command.suffix.as_ref().is_some_and(|suffix| {
			suffix
				.0
				.iter()
				.all(|item| matches!(item, CommandPrefixOrSuffixItem::IoRedirect(_)))
		})
}

fn setup_process_substitution(
	shell: &Shell<impl extensions::ShellExtensions>,
	params: &ExecutionParameters,
	kind: &ast::ProcessSubstitutionKind,
	subshell_cmd: &ast::SubshellCommand,
) -> Result<(ShellFd, OpenFile), error::Error> {
	// Execute in a subshell.
	let subshell = shell.clone();

	// Set up execution parameters for the child execution.
	let mut child_params = params.clone();
	child_params.process_group_policy = ProcessGroupPolicy::SameProcessGroup;
	child_params.kept_by_exec = false;

	// Starting at 63 (a.k.a. 64-1)--and decrementing--look for an
	// available fd before starting the substitution command.
	let mut candidate_fd_num = 63;
	while params.open_files.contains_fd(candidate_fd_num) {
		candidate_fd_num -= 1;
		if candidate_fd_num == 0 {
			return Err(error::ErrorKind::TooManyOpenFiles.into());
		}
	}

	// Set up pipe so we can connect to the command.
	let (reader, writer) = io::pipe()?;
	let (reader, writer) = (reader.into(), writer.into());

	let target_file = match kind {
		ast::ProcessSubstitutionKind::Read => {
			child_params.open_files.set_fd(OpenFiles::STDOUT_FD, writer);
			reader
		},
		ast::ProcessSubstitutionKind::Write => {
			child_params.open_files.set_fd(OpenFiles::STDIN_FD, reader);
			writer
		},
	};

	// Asynchronously spawn off the subshell; we intentionally don't block on its
	// completion.
	let subshell_cmd = subshell_cmd.to_owned();
	background::spawn_substitution(
		params.kept_by_exec,
		subshell,
		child_params,
		async move |mut shell, params| subshell_cmd.list.execute(&mut shell, &params).await,
	);

	Ok((candidate_fd_num, target_file))
}

// LOCAL DIVERGENCE (vs upstream reubeno/brush@main):
// Upstream writes the entire heredoc/here-string body into the pipe
// synchronously on the calling thread. That deadlocks any time the body
// exceeds the OS pipe buffer because the reader is not handed to the
// downstream command (and therefore not drained) until after this
// function returns. Concrete buffer sizes:
//
//   * Linux:    64 KiB default, growable via `F_SETPIPE_SZ` up to
//     `/proc/sys/fs/pipe-max-size` (1 MiB default).
//   * macOS:    16-64 KiB, no `F_SETPIPE_SZ` equivalent.
//   * Windows:  ~4 KiB (`CreatePipe(nSize = 0)`), no portable knob to raise it.
//
// We keep the `F_SETPIPE_SZ` fast path for Linux (avoids a thread spawn
// for the common in-process case) but fall through to a detached writer
// thread on every other platform with OS threads, and on Linux when the
// kernel rejects the requested size (body > `pipe-max-size`). The thread
// owns the writer; it terminates naturally when the consumer drains the
// pipe or drops the reader (`BrokenPipe`), so no `JoinHandle` is retained.
// Targets without OS thread support keep upstream's synchronous write path
// so heredocs continue to work there instead of failing at thread spawn.
fn setup_open_file_with_contents(contents: &str) -> Result<OpenFile, error::Error> {
	let (reader, mut writer) = io::pipe()?;
	let bytes = contents.as_bytes();

	// Linux fast path: grow the pipe so the entire body fits inline.
	// Falls through to the generic writer when (a) `bytes.len()`
	// overflows `i32`, or (b) the kernel rejects the requested size
	// (body > /proc/sys/fs/pipe-max-size, default 1 MiB).
	#[cfg(any(target_os = "linux", target_os = "android"))]
	{
		use std::os::fd::AsFd as _;

		use nix::fcntl::{self, FcntlArg};

		if let Ok(len) = i32::try_from(bytes.len())
			&& fcntl::fcntl(reader.as_fd(), FcntlArg::F_SETPIPE_SZ(len)).is_ok()
		{
			writer.write_all(bytes)?;
			drop(writer);
			return Ok(reader.into());
		}
	}
	{
		// Generic path: detached writer thread. Writing inline deadlocks
		// once `bytes.len()` exceeds the OS pipe buffer (Windows ~4 KiB,
		// macOS 16-64 KiB), neither of which has a `F_SETPIPE_SZ`
		// equivalent.
		let payload = bytes.to_vec();
		thread::Builder::new()
			.name("brush-heredoc-writer".into())
			.spawn(move || {
				// `BrokenPipe` is expected when the consumer drops the
				// reader before the body is fully written; there is
				// nothing useful to do with that error here.
				let _ = writer.write_all(&payload);
			})?;
	}

	Ok(reader.into())
}
#[cfg(test)]
mod sandbox_tests {
	use super::*;

	struct RootPolicy(PathBuf);

	impl PathPolicy for RootPolicy {
		fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
			if path.starts_with(&self.0) {
				Ok(())
			} else {
				Err(PathDenied { path: path.to_path_buf(), access: PathAccess::Read })
			}
		}

		fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
			if path.starts_with(&self.0) {
				Ok(())
			} else {
				Err(PathDenied { path: path.to_path_buf(), access: PathAccess::Write })
			}
		}

		fn open(&self, path: &Path, request: OpenRequest) -> Result<fs::File, OpenError> {
			let access = request.access;
			if !path.starts_with(&self.0) {
				return Err(PathDenied { path: path.to_path_buf(), access }.into());
			}
			let mut options = fs::File::options();
			match access {
				PathAccess::Read => {
					options.read(true);
				},
				PathAccess::CreateNew => {
					options.write(true).create_new(true);
				},
				PathAccess::Truncate => {
					options.write(true).create(true).truncate(true);
				},
				PathAccess::Append => {
					options.append(true).create(true);
				},
				PathAccess::ReadWrite => {
					options.read(true).write(true).create(true);
				},
				PathAccess::Write => {
					options.write(true).create(true);
				},
			}
			Ok(options.open(path)?)
		}
	}

	/// Runs `script` under `policy` and returns whether it succeeded, with
	/// everything it wrote to its standard output and error.
	#[cfg(unix)]
	async fn run_captured(
		shell: &mut Shell,
		script: &str,
		policy: Option<Arc<dyn PathPolicy>>,
	) -> crate::TestResult<(bool, String)> {
		use std::io::{Read as _, Seek as _};

		let mut output = tempfile::tempfile()?;
		let mut params = shell.default_exec_params();
		if let Some(policy) = policy {
			params.set_path_policy(policy);
		}
		params.set_fd(OpenFiles::STDOUT_FD, output.try_clone()?.into());
		params.set_fd(OpenFiles::STDERR_FD, output.try_clone()?.into());
		let result = shell
			.run_string(script, &SourceInfo::from("(path policy test)"), &params)
			.await?;
		output.rewind()?;
		let mut text = String::new();
		output.read_to_string(&mut text)?;
		Ok((result.is_success(), text))
	}

	/// Accepts every binding and keeps none, so that `bind` runs.
	#[cfg(unix)]
	struct NoBindings;

	#[cfg(unix)]
	impl crate::interfaces::KeyBindings for NoBindings {
		fn select_keymap(&mut self, _keymap: crate::interfaces::KeyMap) -> Result<(), io::Error> {
			Ok(())
		}

		fn get_current(
			&self,
		) -> std::collections::HashMap<crate::interfaces::KeySequence, crate::interfaces::KeyAction>
		{
			std::collections::HashMap::new()
		}

		fn get_untranslated(&self, _bytes: &[u8]) -> Option<&crate::interfaces::KeyAction> {
			None
		}

		fn bind(
			&mut self,
			_seq: crate::interfaces::KeySequence,
			_action: crate::interfaces::KeyAction,
		) -> Result<(), io::Error> {
			Ok(())
		}

		fn try_unbind(&mut self, _seq: crate::interfaces::KeySequence) -> bool {
			false
		}

		fn define_macro(
			&mut self,
			_seq: crate::interfaces::KeySequence,
			_target: crate::interfaces::KeySequence,
		) -> Result<(), io::Error> {
			Ok(())
		}

		fn get_macros(
			&self,
		) -> std::collections::HashMap<crate::interfaces::KeySequence, crate::interfaces::KeySequence>
		{
			std::collections::HashMap::new()
		}
	}

	/// A shell in `dir` with history and key bindings, and no history file.
	#[cfg(unix)]
	async fn interactive_shell(dir: &Path) -> crate::TestResult<Shell> {
		let no_history = dir.join("no-history").to_string_lossy().into_owned();
		Ok(Shell::builder()
			.builtins(crate::builtins::default_builtins())
			.var("HISTFILE", ShellVariable::new(no_history))
			.interactive(true)
			.profile(crate::ProfileLoadBehavior::Skip)
			.rc(crate::RcLoadBehavior::Skip)
			.key_bindings(Arc::new(tokio::sync::Mutex::new(NoBindings)))
			.working_dir(dir.to_path_buf())
			.build()
			.await?)
	}

	/// What a script made persistent outlives the run it did so in, `/dev/null`
	/// and an earlier pipe included, although the run itself has streams of both
	/// kinds. The run's own pipe goes, under each number the script gave it.
	#[cfg(unix)]
	#[tokio::test]
	async fn release_run_files_keeps_what_the_script_opened() -> crate::TestResult<()> {
		let mut shell = Shell::builder()
			.builtins(crate::builtins::default_builtins())
			.build()
			.await?;
		let source = SourceInfo::from("(release test)");

		let (_kept_reader, kept) = io::pipe()?;
		let mut params = shell.default_exec_params();
		params.set_fd(6, kept.into());
		shell.run_string("exec 5>&6", &source, &params).await?;

		let (_run_reader, run) = io::pipe()?;
		let mut params = shell.default_exec_params();
		params.set_fd(OpenFiles::STDIN_FD, openfiles::null()?);
		params.set_fd(OpenFiles::STDOUT_FD, run.try_clone()?.into());
		params.set_fd(OpenFiles::STDERR_FD, run.into());
		shell
			.run_string("exec 3>/dev/null 4>&1", &source, &params)
			.await?;
		assert!(shell.persistent_open_files().try_fd(4).is_some(), "`exec` keeps the run's pipe");

		shell.release_run_files(&params);
		let kept = |fd| shell.persistent_open_files().try_fd(fd).is_some();
		assert!(kept(3), "the script's /dev/null");
		assert!(kept(5), "the pipe of an earlier run");
		for fd in [OpenFiles::STDOUT_FD, OpenFiles::STDERR_FD, 4] {
			assert!(!kept(fd), "the run's pipe as {fd}");
		}
		Ok(())
	}

	/// Every `history` option that opens a file asks the path policy, whether
	/// the script names the file or `HISTFILE` does.
	#[cfg(unix)]
	#[tokio::test]
	async fn history_files_consult_path_policy() -> crate::TestResult<()> {
		let allowed = tempfile::tempdir()?;
		let denied = tempfile::tempdir()?;
		let secret = denied.path().join("secret");
		std::fs::write(&secret, "hidden-content\n")?;
		std::fs::write(allowed.path().join("input"), "allowed-content\n")?;
		let policy: Arc<dyn PathPolicy> = Arc::new(RootPolicy(allowed.path().to_path_buf()));
		let secret = secret.display();

		for script in [
			std::format!("history -r {secret}"),
			std::format!("history -n {secret}"),
			std::format!("HISTFILE={secret}; history -r"),
		] {
			let mut shell = interactive_shell(allowed.path()).await?;
			let (success, output) = run_captured(&mut shell, &script, Some(policy.clone())).await?;
			assert!(!success, "{script}");
			assert!(output.contains("sandbox denied read"), "{script}: {output}");
			let (_, listed) = run_captured(&mut shell, "history", Some(policy.clone())).await?;
			for text in [output, listed] {
				assert!(!text.contains("hidden-content"), "{script}: {text}");
			}
		}

		let mut shell = interactive_shell(allowed.path()).await?;
		// A relative path names a file in the shell's working directory.
		let (success, output) =
			run_captured(&mut shell, "history -r input; history", Some(policy.clone())).await?;
		assert!(success, "{output}");
		assert!(output.contains("allowed-content"), "{output}");
		let (success, output) =
			run_captured(&mut shell, "history -w saved", Some(policy.clone())).await?;
		assert!(success, "{output}");
		assert_eq!(std::fs::read_to_string(allowed.path().join("saved"))?, "allowed-content\n");

		for option in ["-w", "-a"] {
			let script = std::format!("history {option} {secret}");
			let (success, _) = run_captured(&mut shell, &script, Some(policy.clone())).await?;
			assert!(!success, "{script}");
		}
		assert_eq!(std::fs::read_to_string(denied.path().join("secret"))?, "hidden-content\n");
		Ok(())
	}

	/// `bind -f` asks the path policy for the file it names and for each file
	/// that one includes.
	#[cfg(unix)]
	#[tokio::test]
	async fn bindings_files_consult_path_policy() -> crate::TestResult<()> {
		let allowed = tempfile::tempdir()?;
		let denied = tempfile::tempdir()?;
		let secret = denied.path().join("secret");
		std::fs::write(&secret, "set mark-directories off\n")?;
		std::fs::write(allowed.path().join("input"), "set mark-directories off\n")?;
		std::fs::write(
			allowed.path().join("includes"),
			std::format!("$include {}\n", secret.display()),
		)?;
		let policy: Arc<dyn PathPolicy> = Arc::new(RootPolicy(allowed.path().to_path_buf()));
		let mut shell = interactive_shell(allowed.path()).await?;

		for script in [std::format!("bind -f {}", secret.display()), "bind -f includes".into()] {
			let (success, output) = run_captured(&mut shell, &script, Some(policy.clone())).await?;
			assert!(!success, "{script}");
			assert!(output.contains("sandbox denied read"), "{script}: {output}");
			assert!(!output.contains("mark-directories"), "{script}: {output}");
			assert!(shell.completion_config().fallback_options.mark_directories, "{script}");
		}

		let (success, output) =
			run_captured(&mut shell, "bind -f input", Some(policy.clone())).await?;
		assert!(success, "{output}");
		assert!(!shell.completion_config().fallback_options.mark_directories);
		Ok(())
	}

	/// What `compgen` and the `PS4` trace prompt read or list on a script's
	/// behalf stays under the script's path policy. Without a policy each script
	/// shows the marker, so its absence is the policy's work.
	#[cfg(unix)]
	#[tokio::test]
	async fn completion_and_trace_prompt_consult_path_policy() -> crate::TestResult<()> {
		let allowed = tempfile::tempdir()?;
		let denied = tempfile::tempdir()?;
		let secret = denied.path().join("hidden-entry");
		std::fs::write(&secret, "hidden-content\n")?;
		let policy: Arc<dyn PathPolicy> = Arc::new(RootPolicy(allowed.path().to_path_buf()));
		let dir = denied.path().display();
		let secret = secret.display();

		for (script, marker) in [
			(std::format!("compgen -W '$(<{secret})'"), "hidden-content"),
			(std::format!("compgen -C 'echo \"$(<{secret})\"'"), "hidden-content"),
			(std::format!("f() {{ COMPREPLY=(\"$(<{secret})\"); }}; compgen -F f"), "hidden-content"),
			(std::format!("PS4='$(<{secret}) '; set -x; echo traced"), "hidden-content"),
			(std::format!("compgen -G '{dir}/*'"), "hidden-entry"),
			(std::format!("compgen -f {dir}/"), "hidden-entry"),
		] {
			for confined in [false, true] {
				let mut shell = Shell::builder()
					.builtins(crate::builtins::default_builtins())
					.working_dir(allowed.path().to_path_buf())
					.build()
					.await?;
				let policy = confined.then(|| policy.clone());
				let (_, output) = run_captured(&mut shell, &script, policy).await?;
				assert_eq!(
					output.contains(marker),
					!confined,
					"{script}, confined: {confined}: {output}"
				);
			}
		}
		Ok(())
	}

	#[tokio::test]
	async fn redirect_write_consults_path_policy() -> crate::TestResult<()> {
		let allowed = tempfile::tempdir()?;
		let denied = tempfile::tempdir()?;
		let mut shell = Shell::builder()
			.working_dir(allowed.path().to_path_buf())
			.build()
			.await?;
		let mut params = shell.default_exec_params();
		params.set_path_policy(Arc::new(RootPolicy(allowed.path().to_path_buf())));

		let allowed_program = shell.parse_string("> allowed.txt")?;
		let result = shell.run_program(allowed_program, &params).await?;
		assert!(result.is_success());
		assert!(allowed.path().join("allowed.txt").is_file());

		let denied_path = denied.path().join("denied.txt");
		let denied_program = shell.parse_string(format!("> {}", denied_path.display()))?;
		// A failed redirection fails the command and continues the program,
		// matching bash; the denial must leave no file behind.
		let result = shell.run_program(denied_program, &params).await?;
		assert!(!result.is_success());
		assert!(!denied_path.exists());

		Ok(())
	}
	#[tokio::test]
	async fn redirect_read_consults_path_policy_before_open() -> crate::TestResult<()> {
		let allowed = tempfile::tempdir()?;
		let denied = tempfile::tempdir()?;
		let denied_path = denied.path().join("secret");
		std::fs::write(&denied_path, "secret")?;
		let mut shell = Shell::builder()
			.working_dir(allowed.path().to_path_buf())
			.build()
			.await?;
		let mut params = shell.default_exec_params();
		params.set_path_policy(Arc::new(RootPolicy(allowed.path().to_path_buf())));

		let program = shell.parse_string(format!("< {}", denied_path.display()))?;
		let result = shell.run_program(program, &params).await?;
		assert!(!result.is_success());
		Ok(())
	}
	#[tokio::test]
	async fn dev_fd_uses_only_the_execution_descriptor_map() -> crate::TestResult<()> {
		use std::io::Read as _;

		let workspace = tempfile::tempdir()?;
		let source = workspace.path().join("mapped");
		std::fs::write(&source, "mapped descriptor")?;
		let shell = Shell::builder()
			.working_dir(workspace.path().to_path_buf())
			.build()
			.await?;
		let mut params = shell.default_exec_params();
		params.set_path_policy(Arc::new(RootPolicy(workspace.path().to_path_buf())));
		params.set_fd(9, std::fs::File::open(source)?.into());

		let mut options = std::fs::File::options();
		options.read(true);
		let mut mapped = shell.open_file(&options, "/dev/fd/9", &params, PathAccess::Read)?;
		let mut contents = String::new();
		mapped.read_to_string(&mut contents)?;
		assert_eq!(contents, "mapped descriptor");

		let denied = shell
			.open_file(&options, "/dev/fd/10", &params, PathAccess::Read)
			.err()
			.expect("unmapped descriptor must not open the host fd table");
		assert_eq!(denied.kind(), std::io::ErrorKind::PermissionDenied);
		Ok(())
	}

	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn read_policy_blocks_proc_self_environment() -> crate::TestResult<()> {
		let allowed = tempfile::tempdir()?;
		let mut shell = Shell::builder()
			.working_dir(allowed.path().to_path_buf())
			.build()
			.await?;
		let mut params = shell.default_exec_params();
		params.set_path_policy(Arc::new(RootPolicy(allowed.path().to_path_buf())));

		let program = shell.parse_string("< /proc/self/environ")?;
		let result = shell.run_program(program, &params).await?;
		assert!(!result.is_success());
		Ok(())
	}
}
