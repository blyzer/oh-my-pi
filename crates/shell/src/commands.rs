//! Command execution

use std::{
	borrow::Cow,
	ffi::{OsStr, OsString},
	fmt::{self, Display},
	io::{self, Write},
	iter, ops,
	path::{Path, PathBuf},
	pin::Pin,
	process, thread,
};

use futures::{FutureExt as _, future::Either};
use itertools::Itertools;
use sys::commands::{CommandExt, CommandFdInjectionExt, CommandFgControlExt, CommandSessionExt};
use tokio::{runtime, sync::oneshot, task};
use tokio_util::sync::CancellationToken;

use crate::{
	ErrorKind, ExecutionControlFlow, ExecutionExitCode, ExecutionParameters, ExecutionResult, Shell,
	ShellFd, SourceInfo, builtins, commands, env, error, escape,
	extensions::{self, ShellExtensions},
	functions,
	interp::{self, Execute, ExternalCommandInfo, ExternalCommandOutputMarkers, ProcessGroupPolicy},
	openfiles::{OpenFile, OpenFiles},
	parser::ast,
	pathsearch, processes,
	results::{ExecutionSpawnResult, ExecutionWaitResult},
	stages::{StageLimits, StageSlot},
	sys::{self, async_pipe::AsyncPipeReader},
	traps, variables,
};

/// Encapsulates the result of waiting for a command to complete.
pub enum CommandWaitResult {
	/// The command completed.
	CommandCompleted(ExecutionResult),
	/// The command was stopped before it completed.
	CommandStopped(ExecutionResult, processes::ChildProcess),
}

/// Represents the context for executing a command.
pub struct ExecutionContext<
	'a,
	SE: extensions::ShellExtensions = extensions::DefaultShellExtensions,
> {
	/// The shell in which the command is being executed.
	pub shell:        &'a mut Shell<SE>,
	/// The name of the command being executed.
	pub command_name: String,
	/// The parameters for the execution.
	pub params:       ExecutionParameters,
}

impl<SE: ShellExtensions> ExecutionContext<'_, SE> {
	/// Returns the standard input file; usable with `write!` et al.
	pub fn stdin(&self) -> impl io::Read + 'static {
		self.params.stdin(self.shell)
	}

	/// Returns the standard output file; usable with `write!` et al.
	pub fn stdout(&self) -> impl io::Write + 'static {
		self.params.stdout(self.shell)
	}

	/// Returns the standard error file; usable with `write!` et al.
	pub fn stderr(&self) -> impl io::Write + 'static {
		self.params.stderr(self.shell)
	}

	/// Returns the cancellation token, if one is configured.
	pub fn cancel_token(&self) -> Option<CancellationToken> {
		self.params.cancel_token()
	}

	/// Returns true when cancellation has been requested.
	pub fn is_cancelled(&self) -> bool {
		self.params.is_cancelled()
	}

	/// Returns the file descriptor with the given number. Returns `None`
	/// if the file descriptor is not open.
	///
	/// # Arguments
	///
	/// * `fd` - The file descriptor number to retrieve.
	pub fn try_fd(&self, fd: ShellFd) -> Option<OpenFile> {
		self.params.try_fd(self.shell, fd)
	}

	/// Iterates over all open file descriptors.
	pub fn iter_fds(
		&self,
	) -> impl DoubleEndedIterator<Item = (ShellFd, OpenFile)>
	+ ExactSizeIterator
	+ Clone
	+ iter::FusedIterator {
		self.params.iter_fds(self.shell)
	}
}

/// An argument to a command.
#[derive(Clone, Debug)]
pub enum CommandArg {
	/// A simple string argument.
	String(String),
	/// An assignment/declaration; typically treated as a string, but will
	/// be specially handled by a limited set of built-in commands.
	Assignment(ast::Assignment),
}

impl Display for CommandArg {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::String(s) => f.write_str(s),
			Self::Assignment(a) => write!(f, "{a}"),
		}
	}
}

impl From<String> for CommandArg {
	fn from(s: String) -> Self {
		Self::String(s)
	}
}

impl From<&String> for CommandArg {
	fn from(value: &String) -> Self {
		Self::String(value.clone())
	}
}

impl CommandArg {
	pub(crate) fn quote_for_tracing(&self) -> Cow<'_, str> {
		match self {
			Self::String(s) => escape::quote_if_needed(s, escape::QuoteMode::SingleQuote),
			Self::Assignment(a) => {
				let mut s = a.name.to_string();
				let op = if a.append { "+=" } else { "=" };
				s.push_str(op);
				s.push_str(&escape::quote_if_needed(
					a.value.to_string().as_str(),
					escape::QuoteMode::SingleQuote,
				));
				s.into()
			},
		}
	}
}

/// Encapsulates a possibly-owned reference to a `Shell` for command execution.
pub enum ShellForCommand<'a, SE: extensions::ShellExtensions> {
	/// The command is run in the same shell as its parent; the provided
	/// mutable reference allows modifying the parent shell.
	ParentShell(&'a mut Shell<SE>),
	/// The command is run in its own owned shell (which is also provided).
	OwnedShell {
		/// The owned shell.
		target: Box<Shell<SE>>,
		/// The parent shell.
		parent: &'a mut Shell<SE>,
	},
}

impl<SE: extensions::ShellExtensions> ops::Deref for ShellForCommand<'_, SE> {
	type Target = Shell<SE>;

	fn deref(&self) -> &Self::Target {
		match self {
			ShellForCommand::ParentShell(shell) => shell,
			ShellForCommand::OwnedShell { target, .. } => target,
		}
	}
}

impl<SE: extensions::ShellExtensions> ops::DerefMut for ShellForCommand<'_, SE> {
	fn deref_mut(&mut self) -> &mut Self::Target {
		match self {
			ShellForCommand::ParentShell(shell) => shell,
			ShellForCommand::OwnedShell { target, .. } => target,
		}
	}
}

/// Composes a `std::process::Command` to execute the given command.
/// Appropriately configures the command name and arguments, redirections,
/// injected file descriptors, environment variables, etc.
///
/// # Arguments
///
/// * `context` - The execution context in which the command is being composed.
/// * `command_name` - The name of the command to execute.
/// * `argv0` - The value to use for `argv[0]` (may be different from the
///   command).
/// * `args` - The arguments to pass to the command.
/// * `empty_env` - If true, the command will be executed with an empty
///   environment; if false, the command will inherit environment variables
///   marked as exported in the provided `Shell`.
///
/// # Errors
///
/// Fails with [`ErrorKind::PathDenied`] when the installed path policy
/// refuses to read the program, before any launch and before the spawn
/// wrapper observes it. Every launch composed here meets that check, whether
/// a simple command or `exec` names the program, so the shell itself never
/// launches a program the policy hides, whatever the sandbox backend would
/// let it exec. A program that a utility builtin (`xargs`) or another
/// program starts is outside this check.
///
/// Fails with [`ErrorKind::SandboxDescriptor`] when a command behind a
/// launcher would get a directory or another descriptor that gives access to
/// the host outside its sandbox.
///
/// # Descriptors
///
/// On Unix, a command behind a spawn wrapper's launcher is sealed: it inherits
/// only the descriptors of the shell's own table. A caller must not add a
/// `pre_exec` closure that creates or maps descriptors to the result.
pub fn compose_std_command<S: AsRef<OsStr>, SE: extensions::ShellExtensions>(
	context: &ExecutionContext<'_, SE>,
	command_name: &str,
	argv0: &str,
	args: &[S],
	empty_env: bool,
) -> Result<process::Command, error::Error> {
	#[allow(unused_mut, reason = "only mutated on unix platforms")]
	let mut cmd = compose_unsealed_command(context, command_name, argv0, args, empty_env)?;
	#[cfg(unix)]
	seal_wrapped_command(context, &mut cmd);
	Ok(cmd)
}

/// Keeps a command that starts behind a spawn wrapper's launcher from
/// inheriting any descriptor above 2 that the shell's own table does not pass,
/// such as one the host opened without close-on-exec. The table holds
/// redirections and process substitutions under their child numbers, as
/// `inject_fds` maps them.
///
/// Call this after every other `pre_exec` closure is installed: closures run
/// in the order they were added, and a descriptor created after the seal would
/// escape it. Without a launcher the command is not sandboxed, whether there is
/// no wrapper or one that only filters the environment, and is left as it is.
#[cfg(unix)]
fn seal_wrapped_command<SE: extensions::ShellExtensions>(
	context: &ExecutionContext<'_, SE>,
	cmd: &mut process::Command,
) {
	if context
		.params
		.spawn_wrapper()
		.is_some_and(|wrapper| wrapper.confines())
	{
		let declared = context.iter_fds().map(|(fd, _)| fd).collect();
		omp_core::fd_seal::seal_undeclared(cmd, declared);
	}
}

/// Refuses a launch behind a spawn wrapper's launcher when a descriptor the
/// command would get reaches past the sandbox (see
/// [`sys::commands::host_access_fault`]), as after `exec 3<.`. The seal passes
/// what the shell's table declares, so the table itself must be harmless. A
/// standard stream the table leaves out is inherited from this process and is
/// examined there. A terminal passes only as a standard stream, and only when
/// the run was given it: one that a script kept in the session with `exec`
/// stays out.
#[cfg(unix)]
fn refuse_host_access_descriptors<SE: extensions::ShellExtensions>(
	context: &ExecutionContext<'_, SE>,
) -> Result<(), error::Error> {
	use std::os::fd::AsRawFd as _;

	let streams = context.params.stream_devices();
	let others = sys::commands::AdmittedDevices::harmless();
	let check = |descriptor: ShellFd, source| {
		let devices = if descriptor <= OpenFiles::STDERR_FD {
			&streams
		} else {
			&others
		};
		match sys::commands::host_access_fault(source, devices)? {
			Some(kind) => Err(error::Error::from(ErrorKind::SandboxDescriptor { descriptor, kind })),
			None => Ok(()),
		}
	};
	let mut inherited = [true; 3];
	for (descriptor, file) in context.iter_fds() {
		if let Some(stream) = usize::try_from(descriptor)
			.ok()
			.and_then(|index| inherited.get_mut(index))
		{
			*stream = false;
		}
		check(descriptor, file.try_borrow_as_fd()?.as_raw_fd())?;
	}
	for (descriptor, inherited) in (OpenFiles::STDIN_FD..).zip(inherited) {
		if inherited {
			check(descriptor, descriptor)?;
		}
	}
	Ok(())
}

/// The file a command behind a launcher gets for `file` (see
/// [`sys::commands::confine_input`]). Without a path policy nothing says that
/// the command may write the file, so it is treated as protected.
///
/// A file that a redirection opened behind the launcher passes as it is: the
/// redirection already put the copy in its place. This check is for the rest,
/// such as a descriptor kept from a run without a launcher. Each launch copies
/// such a file anew from the shell's offset.
#[cfg(unix)]
fn confined_file<SE: extensions::ShellExtensions>(
	context: &ExecutionContext<'_, SE>,
	file: OpenFile,
) -> Result<OpenFile, error::Error> {
	let policy = context.params.path_policy();
	let file = sys::commands::confine_input(file.try_clone_to_owned()?.into(), |path| {
		policy.is_some_and(|policy| policy.admits_write(path))
	})?;
	Ok(file.into())
}

/// [`compose_std_command`] without the descriptor seal, for a caller that adds
/// further `pre_exec` closures and then seals the command itself.
#[allow(unused_variables, reason = "argv0 is only used on unix platforms")]
fn compose_unsealed_command<S: AsRef<OsStr>, SE: extensions::ShellExtensions>(
	context: &ExecutionContext<'_, SE>,
	command_name: &str,
	argv0: &str,
	args: &[S],
	empty_env: bool,
) -> Result<process::Command, error::Error> {
	// The program is resolved at most once, and only when the read check or the
	// wrapper asks for it. A simple command arrives already found on `PATH`, so
	// only a relative path (`./tool`) pays for a join, and only `exec` hands
	// over a bare name, which the launch finds on `PATH` as the shell would.
	let resolved = std::cell::OnceCell::new();
	let program = || {
		resolved
			.get_or_init(|| launch_program(context.shell, command_name))
			.as_deref()
	};
	if let Some(policy) = context.params.path_policy()
		&& let Some(program) = program()
	{
		policy.check_read(program)?;
	}
	let wrapper = context.params.spawn_wrapper();
	let sandboxed = wrapper.is_some_and(|wrapper| wrapper.confines());
	#[cfg(unix)]
	if sandboxed {
		refuse_host_access_descriptors(context)?;
	}
	if let Some(wrapper) = wrapper {
		wrapper.observe_launch(&|| program().map(Cow::Borrowed), &mut args.iter().map(AsRef::as_ref));
	}
	let mut cmd = if let Some((launcher, prefix_args)) = wrapper.and_then(|w| w.launcher()) {
		let mut cmd = process::Command::new(launcher);
		cmd.args(prefix_args);
		cmd.arg(command_name);
		cmd
	} else {
		let mut cmd = process::Command::new(command_name);

		// Override argv[0].
		// NOTE: Not supported on all platforms. A wrapper skips this override:
		// the launcher execs the target, and argv[0] rewriting is not portable
		// through that extra process boundary.
		cmd.arg0(argv0);
		cmd
	};

	// Pass through args.
	cmd.args(args);

	// Use the shell's current working dir.
	cmd.current_dir(context.shell.working_dir());

	// Start with a clear environment.
	cmd.env_clear();

	// Add exported variables and functions. A wrapper receives the complete
	// candidate environment once so explicit overrides are applied last.
	if !empty_env {
		if let Some(wrapper) = wrapper {
			let mut child_env = Vec::new();
			for (key, variable) in context.shell.env().iter_exported() {
				if variable.value().is_set() {
					child_env.push((
						OsString::from(key.as_str()),
						variable.value().to_cow_str(context.shell).as_ref().into(),
					));
				}
			}
			child_env.push((OsString::from("_"), OsString::from(command_name)));
			for (func_name, registration) in context.shell.funcs().iter() {
				if registration.is_exported() {
					child_env.push((
						OsString::from(std::format!("BASH_FUNC_{func_name}%%")),
						OsString::from(std::format!("() {}", registration.definition().body)),
					));
				}
			}
			wrapper.resolve_env(&mut child_env);
			cmd.envs(child_env);
		} else {
			for (key, variable) in context.shell.env().iter_exported() {
				if variable.value().is_set() {
					cmd.env(key.as_str(), variable.value().to_cow_str(context.shell).as_ref());
				}
			}
			cmd.env("_", command_name);
			for (func_name, registration) in context.shell.funcs().iter() {
				if registration.is_exported() {
					cmd.env(
						std::format!("BASH_FUNC_{func_name}%%"),
						std::format!("() {}", registration.definition().body),
					);
				}
			}
		}
	}

	let child_file = |file: OpenFile| -> Result<OpenFile, error::Error> {
		#[cfg(unix)]
		if sandboxed {
			return confined_file(context, file);
		}
		Ok(file)
	};
	// A stream the table leaves out is inherited from this process. A sandboxed
	// command gets that one on the same terms as the others.
	let child_stream = |fd: ShellFd, inherited: fn() -> OpenFile| {
		context
			.try_fd(fd)
			.or_else(|| sandboxed.then(inherited))
			.map(child_file)
			.transpose()
	};

	// Redirect the standard streams, if applicable.
	if let Some(stdin_file) = child_stream(OpenFiles::STDIN_FD, || io::stdin().into())? {
		cmd.stdin(stdin_file.into_stdio()?);
	}
	if let Some(stdout_file) = child_stream(OpenFiles::STDOUT_FD, || io::stdout().into())? {
		cmd.stdout(stdout_file.into_stdio()?);
	}
	if let Some(stderr_file) = child_stream(OpenFiles::STDERR_FD, || io::stderr().into())? {
		cmd.stderr(stderr_file.into_stdio()?);
	}

	// Inject any other fds.
	let other_files = context
		.iter_fds()
		.filter(|(fd, _)| {
			*fd != OpenFiles::STDIN_FD && *fd != OpenFiles::STDOUT_FD && *fd != OpenFiles::STDERR_FD
		})
		.map(|(fd, file)| Ok((fd, child_file(file)?)))
		.collect::<Result<Vec<_>, error::Error>>()?;
	cmd.inject_fds(other_files.into_iter())?;
	#[cfg(unix)]
	if context.params.protect_host_process() {
		builtins::ulimit::apply_virtual_limits(context.shell, &mut cmd);
	}
	#[cfg(unix)]
	{
		let mask = context.shell.virtual_umask();
		let mask = libc::mode_t::try_from(mask).expect("shell umask fits mode_t");
		// SAFETY: umask is async-signal-safe and runs in the child after fork.
		unsafe {
			cmd.pre_exec(move || {
				libc::umask(mask);
				Ok(())
			});
		}
	}

	Ok(cmd)
}

pub(crate) async fn on_preexecute(
	cmd: &mut commands::SimpleCommand<'_, impl extensions::ShellExtensions>,
) -> Result<(), error::Error> {
	// Set BASH_COMMAND before invoking the DEBUG trap (and generally before
	// executing commands).
	let full_cmd = cmd.args.iter().map(|arg| arg.to_string()).join(" ");
	cmd.shell.env_mut().update_or_add(
		"BASH_COMMAND",
		variables::ShellValueLiteral::Scalar(full_cmd),
		|_| Ok(()),
		env::EnvironmentLookup::Anywhere,
		env::EnvironmentScope::Global,
	)?;

	// Fire the DEBUG trap if one is registered.
	if cmd.shell.traps().handles(traps::TrapSignal::Debug) {
		let _ = cmd
			.shell
			.invoke_trap_handler(traps::TrapSignal::Debug, &cmd.params)
			.await?;
	}

	Ok(())
}

/// Represents a simple command to be executed.
pub struct SimpleCommand<'a, SE: extensions::ShellExtensions> {
	/// The shell to run the command in.
	shell: ShellForCommand<'a, SE>,

	/// The execution parameters for the command.
	pub params: ExecutionParameters,

	/// The name of the command to execute.
	pub command_name: String,

	/// The arguments to the command, including the command itself.
	pub args: Vec<CommandArg>,

	/// Whether to consider shell functions when looking up the command name.
	/// If true, shell functions will be checked; if false, they will be ignored.
	pub use_functions: bool,

	/// Optional list of directories to search for external commands. If left
	/// `None`, the default search logic will be used.
	pub path_dirs: Option<Vec<PathBuf>>,

	/// The process group ID to use for externally executed commands. This may be
	/// `None`, in which case the default behavior will be used.
	pub process_group_id: Option<i32>,
	/// Whether this command is part of a multi-command pipeline.
	pub in_pipeline:      bool,

	/// Optional override for the `argv[0]` value presented to an externally
	/// spawned process. When `None`, `command_name` is used.
	pub argv0: Option<String>,

	/// Optionally provides a function that can run after execution occurs. Note
	/// that it is *not* invoked if the shell is discarded during the execution
	/// process.
	#[allow(clippy::type_complexity, reason = "the callback signature is the public hook contract")]
	pub post_execute: Option<fn(&mut Shell<SE>) -> Result<(), error::Error>>,
}

impl<'a, SE: extensions::ShellExtensions> SimpleCommand<'a, SE> {
	/// Creates a new `SimpleCommand` instance.
	///
	/// # Arguments
	///
	/// * `shell` - The shell in which to execute the command.
	/// * `params` - The execution parameters for the command.
	/// * `command_name` - The name of the command to execute.
	/// * `args` - The arguments to the command, including the command itself.
	pub const fn new(
		shell: ShellForCommand<'a, SE>,
		params: ExecutionParameters,
		command_name: String,
		args: Vec<CommandArg>,
	) -> Self {
		Self {
			shell,
			params,
			command_name,
			args,
			use_functions: true,
			path_dirs: None,
			process_group_id: None,
			in_pipeline: false,
			argv0: None,
			post_execute: None,
		}
	}

	/// Executes the simple command.
	///
	/// The command may be a builtin, a shell function, or an externally
	/// executed command. This function's implementation is responsible for
	/// dispatching it appropriately according to the context provided.
	#[allow(clippy::missing_panics_doc, reason = "these unwrap calls should not panic")]
	pub async fn execute(mut self) -> Result<ExecutionSpawnResult, error::Error> {
		// First see if it's the name of a builtin.
		let builtin = self.shell.builtins().get(&self.command_name).cloned();

		// If we're in POSIX mode and found a special builtin (that's not disabled),
		// then invoke it without considering functions.
		if self.shell.options().posix_mode
			&& builtin
				.as_ref()
				.is_some_and(|r| !r.disabled && r.special_builtin)
		{
			#[allow(clippy::unwrap_used, reason = "we just checked that builtin is Some")]
			let builtin = builtin.unwrap();
			return self.execute_via_builtin(builtin).await;
		}

		// Assuming we weren't requested not to do so, check if it's the name of
		// a shell function.
		if self.use_functions {
			if let Some(func_registration) =
				self.shell.funcs().get(self.command_name.as_str()).cloned()
			{
				return self.execute_via_function(func_registration).await;
			}
		}

		// If we haven't yet resolved the command name and found a builtin that's not
		// disabled, then invoke it.
		if let Some(builtin) = builtin {
			if !builtin.disabled {
				return self.execute_via_builtin(builtin).await;
			}
		}

		// We still haven't found a command to invoke. We'll need to look for an
		// external command.
		if !sys::fs::contains_path_separator(&self.command_name) {
			// All else failed; if we were given path directories to search, try to look
			// through them for a matching executable. Otherwise, use our default search
			// logic.
			let path = if let Some(path_dirs) = &self.path_dirs {
				pathsearch::search_for_executable(path_dirs.iter(), self.command_name.as_str()).next()
			} else {
				self
					.shell
					.find_first_executable_in_path_using_cache(&self.command_name)
			};

			if let Some(path) = path {
				self.execute_via_external(&path)
			} else {
				// Bash updates $_ even when the command is not found, so mirror
				// that here before reporting the error.
				let last_arg = Self::take_last_arg(&self.args);
				self.shell.update_last_arg_variable(last_arg);

				if let Some(post_execute) = self.post_execute {
					let _ = post_execute(&mut self.shell);
				}

				Err(ErrorKind::CommandNotFound { name: self.command_name }.into())
			}
		} else {
			let command_name = PathBuf::from(self.command_name.clone());
			self.execute_via_external(command_name.as_path())
		}
	}

	/// Extracts the owned string representation of the last argument of a
	/// command, suitable for recording into `$_`.
	fn take_last_arg(args: &[CommandArg]) -> Option<String> {
		args.last().map(ToString::to_string)
	}

	async fn execute_via_builtin(
		self,
		builtin: builtins::Registration<SE>,
	) -> Result<ExecutionSpawnResult, error::Error> {
		match self.shell {
			ShellForCommand::OwnedShell { target, .. } => {
				Ok(Self::execute_via_builtin_in_owned_shell(
					*target,
					self.params,
					builtin,
					self.command_name,
					self.args,
				))
			},
			ShellForCommand::ParentShell(..) => {
				self.execute_via_builtin_in_parent_shell(builtin).await
			},
		}
	}

	fn execute_via_builtin_in_owned_shell(
		mut shell: Shell<SE>,
		params: ExecutionParameters,
		builtin: builtins::Registration<SE>,
		command_name: String,
		args: Vec<CommandArg>,
	) -> ExecutionSpawnResult {
		let last_arg = Self::take_last_arg(&args);
		let limits = shell.stage_limits.clone().until(params.cancel_token());
		spawn_stage(limits, async move {
			let mut stderr = params.stderr(&shell);
			let cmd_context = ExecutionContext { shell: &mut shell, command_name, params };
			let result = execute_builtin_command(&builtin, cmd_context, args).await;

			// Update $_ after command execution.
			shell.update_last_arg_variable(last_arg);

			contain_stage_error(result, &shell, &mut stderr)
		})
	}

	async fn execute_via_builtin_in_parent_shell(
		self,
		builtin: builtins::Registration<SE>,
	) -> Result<ExecutionSpawnResult, error::Error> {
		let mut shell = self.shell;
		let last_arg = Self::take_last_arg(&self.args);

		let cmd_context = ExecutionContext {
			shell:        &mut shell,
			command_name: self.command_name,
			params:       self.params,
		};

		let result = execute_builtin_command(&builtin, cmd_context, self.args).await;

		// Update $_ after command execution.
		shell.update_last_arg_variable(last_arg);

		if let Some(post_execute) = self.post_execute {
			let _ = post_execute(&mut shell);
		}

		let result = result?;

		Ok(result.into())
	}

	async fn execute_via_function(
		self,
		func_registration: functions::Registration,
	) -> Result<ExecutionSpawnResult, error::Error> {
		let mut params = self.params;
		params.disable_command_output_marking();

		let last_arg = Self::take_last_arg(&self.args);

		match self.shell {
			ShellForCommand::OwnedShell { target, .. } => {
				let mut shell = *target;
				let command_name = self.command_name;
				let args = self.args;
				let cancel_token = params.cancel_token();
				let cancel_grace = params.cancel_grace().clone();
				let limits = shell.stage_limits.clone().until(cancel_token.clone());
				Ok(spawn_stage(limits, async move {
					let mut stderr = params.stderr(&shell);
					let cmd_context = ExecutionContext { shell: &mut shell, command_name, params };
					let result = invoke_shell_function(func_registration, cmd_context, &args[1..]).await;

					// The invocation's last argument replaces any value set by
					// the function body, matching the parent-shell path.
					shell.update_last_arg_variable(last_arg);

					let result = match result {
						Ok(spawned) => spawned.wait_with_grace(cancel_token, &cancel_grace).await,
						Err(error) => Err(error),
					};
					let result = result.map(|waited| match waited {
						ExecutionWaitResult::Completed(result) => result,
						ExecutionWaitResult::Stopped(_) => ExecutionResult::stopped(),
					});
					contain_stage_error(result, &shell, &mut stderr)
				}))
			},
			mut shell => {
				let cmd_context =
					ExecutionContext { shell: &mut shell, command_name: self.command_name, params };

				// Strip the function name off args.
				let result =
					invoke_shell_function(func_registration, cmd_context, &self.args[1..]).await;

				// $_ is reset *after* the function body runs, to the last argument of
				// the invocation (or the function name itself if zero args). Any
				// mutations made inside the body are overwritten — this matches bash,
				// where the caller observes only the invocation's last argument.
				shell.update_last_arg_variable(last_arg);

				if let Some(post_execute) = self.post_execute {
					let _ = post_execute(&mut shell);
				}

				result
			},
		}
	}

	fn execute_via_external(self, path: &Path) -> Result<ExecutionSpawnResult, error::Error> {
		let mut shell = self.shell;
		let last_arg = Self::take_last_arg(&self.args);

		let cmd_context = ExecutionContext {
			shell:        &mut shell,
			command_name: self.command_name,
			params:       self.params,
		};

		let resolved_path = path.to_string_lossy();
		let result = execute_external_command(
			cmd_context,
			resolved_path.as_ref(),
			self.in_pipeline,
			self.process_group_id,
			self.argv0.as_deref(),
			&self.args[1..],
		);

		// Update $_ after command execution.
		shell.update_last_arg_variable(last_arg);

		if let Some(post_execute) = self.post_execute {
			let _ = post_execute(&mut shell);
		}

		result
	}
}

pub(crate) fn execute_external_command(
	context: ExecutionContext<'_, impl extensions::ShellExtensions>,
	executable_path: &str,
	in_pipeline: bool,
	process_group_id: Option<i32>,
	argv0_override: Option<&str>,
	args: &[CommandArg],
) -> Result<ExecutionSpawnResult, error::Error> {
	// Filter out the args; we only want strings.
	let cmd_args = args
		.iter()
		.filter_map(|e| {
			if let CommandArg::String(s) = e {
				Some(s)
			} else {
				None
			}
		})
		.collect::<Vec<_>>();

	// Before we lose ownership of the open files, figure out if stdin will be a
	// terminal.
	let child_stdin_is_terminal = context
		.try_fd(OpenFiles::STDIN_FD)
		.is_some_and(|f| f.is_terminal());

	// Figure out if we should be setting up a new process group.
	let new_pg = matches!(context.params.process_group_policy, ProcessGroupPolicy::NewProcessGroup);
	let session_action = child_session_action(new_pg, child_stdin_is_terminal, in_pipeline);

	// Compose the std::process::Command that encapsulates what we want to launch.
	// argv[0] defaults to context.command_name (the user-facing name of the
	// command) unless the caller specified an explicit override.
	let argv0 = argv0_override.unwrap_or(context.command_name.as_str());
	#[allow(unused_mut, reason = "only mutated on unix platforms")]
	let mut cmd = compose_unsealed_command(
		&context,
		executable_path,
		argv0,
		cmd_args.as_slice(),
		false, /* empty environment? */
	)?;
	let mut marker_output = prepare_output_markers(&context, executable_path, cmd_args.as_slice());

	// Set up process group/session state.
	//
	// A child we are about to `setsid()` (`DetachSession`) must NOT also be
	// handed a `process_group(...)`. For a would-be new-group leader it would
	// duplicate the group `setsid` already creates; for a pipeline stage joining
	// an established group it is a cross-session `setpgid` that fails with EPERM
	// now that the leader (and every prior stage) has moved into its own session.
	// In both cases `setsid` alone gives the child its own session and process
	// group. See `child_session_action` for the decision rationale.
	let command_leads_session = new_pg
		&& matches!(session_action, ChildSessionAction::TakeForeground)
		&& context.shell.options().external_cmd_leads_session;

	match session_action {
		ChildSessionAction::DetachSession => {
			// setsid() creates the fresh session + process group; no process_group().
			// A reparenting operand (`nohup cmd &`) additionally double-forks so it
			// leaves the host's descendant tree and survives the teardown walk.
			if context.params.detach_reparent {
				cmd.detach_session_reparent();
			} else {
				cmd.detach_session();
			}
		},
		ChildSessionAction::TakeForeground if command_leads_session => {
			// Don't set process_group(0) - setsid() in pre_exec will handle it.
			cmd.lead_session();
		},
		ChildSessionAction::TakeForeground => {
			// Foreground a child that is not leading its own session: create/join
			// the process group in the current session, then grab the terminal.
			if new_pg {
				cmd.process_group(0);
			} else if let Some(pgid) = process_group_id {
				cmd.process_group(pgid);
			}
			cmd.take_foreground();
		},
		ChildSessionAction::None => {
			// Normal case: create a new process group in the current session, or
			// join an established one (later pipeline stages).
			if new_pg {
				cmd.process_group(0);
			} else if let Some(pgid) = process_group_id {
				cmd.process_group(pgid);
			}
		},
	}

	// Last, after the session and terminal closures above. A reparented launch
	// runs it in the grandchild, the process that goes on to `exec`.
	#[cfg(unix)]
	seal_wrapped_command(&context, &mut cmd);

	match sys::process::spawn(cmd) {
		Ok(child) => {
			// Retrieve the pid.
			#[expect(
				clippy::cast_possible_wrap,
				reason = "child process ids fit the platform pid type"
			)]
			let pid = child.id().map(|id| id as i32);
			let mut actual_pgid = process_group_id;
			if let Some(pid) = &pid {
				if new_pg {
					actual_pgid = Some(*pid);
				}
			} else {
				tracing::warn!("could not retrieve pid for child process");
			}

			if let Some(pgid) = actual_pgid {
				if new_pg {
					tracing::info!(
						pid = ?pid,
						pgid,
						detached = context.params.detach_reparent,
						"shell process group started"
					);
				} else {
					tracing::debug!(
						pid = ?pid,
						pgid,
						"shell child joined process group"
					);
				}
			}

			// Report the spawned child for scoped teardown. Skipped for reparented
			// launches (`detach_reparent`, e.g. `nohup cmd &`): those double-fork
			// out of the descendant tree and must survive the host's cancellation
			// cleanup, so they are intentionally left unowned.
			if !context.params.detach_reparent
				&& let Some(observer) = context.params.spawn_observer()
				&& let Some(pid) = pid
			{
				observer.on_spawn(pid, actual_pgid);
			}

			let mut child_process = processes::ChildProcess::new(child, pid, actual_pgid);
			child_process.set_cancel_grace(context.params.cancel_grace().clone());
			if let Some((output, markers)) = marker_output.take() {
				child_process.set_completion_marker(
					output,
					markers.end_marker_prefix,
					markers.end_marker_suffix,
				);
			}
			Ok(ExecutionSpawnResult::StartedProcess(child_process))
		},
		Err(spawn_err) => {
			if let Some((mut output, markers)) = marker_output.take() {
				let _ = write_completion_marker(&mut output, &markers, 127);
			}

			if context.shell.options().interactive {
				sys::terminal::move_self_to_foreground()?;
			}

			if spawn_err.kind() == io::ErrorKind::NotFound {
				if !context.shell.working_dir().exists() {
					Err(
						error::ErrorKind::WorkingDirMissing(context.shell.working_dir().to_owned())
							.into(),
					)
				} else {
					Err(error::ErrorKind::CommandNotFound { name: context.command_name }.into())
				}
			} else {
				Err(error::ErrorKind::FailedToExecuteCommand(context.command_name, spawn_err).into())
			}
		},
	}
}

fn prepare_output_markers<SE: extensions::ShellExtensions>(
	context: &ExecutionContext<'_, SE>,
	executable_path: &str,
	args: &[&String],
) -> Option<(OpenFile, ExternalCommandOutputMarkers)> {
	let marker = context.params.command_output_marker()?;
	let markers = marker.markers_for_external_command(ExternalCommandInfo {
		command_name: context.command_name.as_str(),
		executable_path,
		args: args.iter().map(|arg| arg.as_str()).collect(),
	})?;
	let mut output = context.params.try_stdout(context.shell)?;
	if output.write_all(markers.start_marker.as_bytes()).is_err() {
		return None;
	}
	if output.flush().is_err() {
		return None;
	}
	Some((output, markers))
}

fn write_completion_marker(
	output: &mut OpenFile,
	markers: &ExternalCommandOutputMarkers,
	exit_code: i32,
) -> io::Result<()> {
	write!(output, "{}{}{}", markers.end_marker_prefix, exit_code, markers.end_marker_suffix)?;
	output.flush()
}

/// Starts a stage of a pipeline that runs in a subshell of its own.
///
/// It gets a thread of its own. A builtin such as `read` blocks its thread
/// while it waits for the stage before it. On a worker of the runtime that
/// could keep the other stage from ever running, or leave no worker to notice
/// that a child has ended. The runtime's blocking threads will not do either: a
/// stage holds its thread while it waits for the pipelines in it, so once
/// nested stages held them all, the inner ones and all other blocking work
/// would wait for ever.
///
/// When no thread can be started, or too many stages run (see
/// [`crate::stages`]), the wait for the stage fails, and with it the command.
pub(crate) fn spawn_stage(
	limits: StageLimits,
	stage: impl Future<Output = Result<ExecutionResult, error::Error>> + Send + 'static,
) -> ExecutionSpawnResult {
	ExecutionSpawnResult::StartedTask(spawn_on_own_thread(limits, stage))
}

/// Does what [`spawn_stage`] describes, also for a command substitution, whose
/// builtins block their thread in the same way.
fn spawn_on_own_thread(
	limits: StageLimits,
	stage: impl Future<Output = Result<ExecutionResult, error::Error>> + Send + 'static,
) -> task::JoinHandle<Result<ExecutionResult, error::Error>> {
	let started = start_on_own_thread(limits, stage);
	tokio::spawn(async move {
		let result = started.await.map_err(|refused| refused.error)?;
		result.await.map_err(|_| ErrorKind::StageLost)?
	})
}

/// A stage that did not start. It still holds its open files, so whoever reads
/// from it sees no end before it is dropped.
pub(crate) struct Refused<Stage> {
	pub(crate) error: error::Error,
	pub(crate) stage: Stage,
}

/// Starts `stage` on a thread of its own, now or when it gets a slot. The
/// returned wait for that ends with where the result of `stage` arrives. To
/// drop either of the two ends the stage (see [`start_stage`]).
pub(crate) fn start_on_own_thread<Stage>(
	limits: StageLimits,
	stage: Stage,
) -> impl Future<Output = StartedStage<Pin<Box<Stage>>>> + Send + 'static
where
	Stage: Future<Output = Result<ExecutionResult, error::Error>> + Send + 'static,
{
	// Not moved from here to the thread by value: each step on the way would keep
	// its own copy, of 10 KB and more, on a stack.
	let stage = Box::pin(stage);
	// Polled here once. So a stage that need not wait has started when this
	// returns, even if the caller goes on to block the only worker, and one that
	// must wait is in the queue before the later stages of its pipeline.
	let mut slot = Box::pin(task::unconstrained(limits.take()));
	let start = |stage, slot: Result<StageSlot, ErrorKind>| match slot {
		Ok(slot) => start_stage(stage, slot),
		Err(error) => Err(Refused { error: error.into(), stage }),
	};
	let started = match slot.as_mut().now_or_never() {
		Some(slot) => Either::Left(start(stage, slot)),
		None => Either::Right((slot, stage)),
	};
	async move {
		match started {
			Either::Left(result) => result,
			Either::Right((slot, stage)) => start(stage, slot.await),
		}
	}
}

/// Where the result of a stage arrives, or the stage that did not start.
type StartedStage<Stage> =
	Result<oneshot::Receiver<Result<ExecutionResult, error::Error>>, Refused<Stage>>;

/// Runs `stage`, which holds `slot`, on a new thread, and returns where its
/// result arrives. The thread has the default stack size, as the workers of the
/// runtime have.
///
/// Once nobody waits for the result any more, the stage is dropped where it
/// waits next, as an aborted task of the runtime is, and the thread ends.
fn start_stage<Stage>(stage: Stage, slot: StageSlot) -> StartedStage<Stage>
where
	Stage: Future<Output = Result<ExecutionResult, error::Error>> + Send + 'static,
{
	let runtime = runtime::Handle::current();
	let (mut sender, receiver) = oneshot::channel();
	// Handed over once the thread is there, because a failed start drops all that
	// the thread was given.
	let (give, take) = oneshot::channel();
	let started = thread::Builder::new()
		.name("shell-stage".into())
		.spawn(move || {
			let Ok((stage, slot)) = take.blocking_recv() else {
				return;
			};
			let result = runtime.block_on(async {
				tokio::select! {
					biased;
					() = sender.closed() => None,
					result = stage => Some(result),
				}
			});
			drop(slot);
			if let Some(result) = result {
				let _ = sender.send(result);
			}
		})
		.map_err(ErrorKind::StageThread);
	match started {
		Ok(_) => {
			let _ = give.send((stage, slot));
			Ok(receiver)
		},
		Err(error) => Err(Refused { error: error.into(), stage }),
	}
}

/// The result of a pipeline stage that ran in a subshell of its own.
///
/// An error ends that stage only, as it ends only a `( … )` subshell: it is
/// shown on the stage's `stderr` and becomes its status.
///
/// Two are passed on. Cancellation is no error of the stage. A refusal by the
/// path policy ends the whole command: as the status of a stage that is not the
/// last one it would be lost, and the host, which offers to approve the access
/// when a command fails, would never ask.
pub(crate) fn contain_stage_error<SE: extensions::ShellExtensions>(
	result: Result<ExecutionResult, error::Error>,
	shell: &Shell<SE>,
	stderr: &mut impl io::Write,
) -> Result<ExecutionResult, error::Error> {
	match result {
		Err(error) if !matches!(error.kind(), ErrorKind::Interrupted) && !error.is_path_denied() => {
			let _ = shell.display_error(stderr, &error);
			Ok(ExecutionResult::from(error.into_result(shell).exit_code))
		},
		result => result,
	}
}

async fn execute_builtin_command<SE: extensions::ShellExtensions>(
	builtin: &builtins::Registration<SE>,
	context: ExecutionContext<'_, SE>,
	args: Vec<CommandArg>,
) -> Result<ExecutionResult, error::Error> {
	// In POSIX mode, special builtins that return errors are to be treated as
	// fatal.
	let mark_errors_fatal = builtin.special_builtin && context.shell.options().posix_mode;

	match (builtin.execute_func)(context, args).await {
		Ok(result) => Ok(result),
		Err(e) => {
			// Broken pipe errors should silently return the appropriate exit code
			if let Some(io_err) = e.as_io_error() {
				if io_err.kind() == io::ErrorKind::BrokenPipe {
					return Ok(ExecutionExitCode::from(io_err).into());
				}
			}

			Err(if mark_errors_fatal { e.into_fatal() } else { e })
		},
	}
}

/// Invokes a shell function behind one dyn-erased allocation.
///
/// Function bodies re-enter the interpreter, so an opaque future here would
/// close a second opaque-type cycle alongside the compound-list one. The
/// concrete boxed signature keeps the call graph acyclic; the allocation is
/// once per function invocation, dominated by the body's execution.
pub(crate) fn invoke_shell_function<'a, SE: extensions::ShellExtensions>(
	function: functions::Registration,
	mut context: ExecutionContext<'a, SE>,
	args: &'a [CommandArg],
) -> Pin<Box<dyn Future<Output = Result<ExecutionSpawnResult, error::Error>> + Send + 'a>> {
	Box::pin(async move {
		let ast::FunctionBody(body, redirects) = &function.definition().body;

		// Apply any redirects specified at function definition-time.
		if let Some(redirects) = redirects {
			for redirect in &redirects.0 {
				interp::setup_redirect(context.shell, &mut context.params, redirect).await?;
			}
		}

		let positional_args = args.iter().map(|a| a.to_string());

		// Pass through open files.
		let params = context.params.clone();

		// Note that we're going deeper. Once we do this, we need to make sure we don't
		// bail early before "exiting" the function.
		context.shell.enter_function(
			context.command_name.as_str(),
			&function,
			positional_args,
			&context.params,
		)?;

		// Invoke the function.
		let result = body.execute(context.shell, &params).await;

		// Clean up parameters so any owned files are closed.
		drop(params);

		// We've come back out, reflect it.
		context.shell.leave_function()?;

		// Get the actual execution result from the body of the function.
		let mut result = result?;

		// Handle control-flow.
		match result.next_control_flow {
			ExecutionControlFlow::BreakLoop { .. } => {
				writeln!(
					context.params.stderr(context.shell),
					"break: only meaningful in a `for', `while', or `until' loop"
				)?;
				result.next_control_flow = ExecutionControlFlow::Normal;
			},
			ExecutionControlFlow::ContinueLoop { .. } => {
				writeln!(
					context.params.stderr(context.shell),
					"continue: only meaningful in a `for', `while', or `until' loop"
				)?;
				result.next_control_flow = ExecutionControlFlow::Normal;
			},
			ExecutionControlFlow::ReturnFromFunctionOrScript => {
				// It's now been handled.
				result.next_control_flow = ExecutionControlFlow::Normal;
			},
			_ => {},
		}

		Ok(result.into())
	})
}

pub(crate) async fn invoke_command_in_subshell_and_get_output(
	shell: &mut Shell<impl extensions::ShellExtensions>,
	params: &ExecutionParameters,
	s: String,
) -> Result<String, error::Error> {
	// Instantiate a subshell to run the command in.
	let mut subshell = shell.clone();

	// Command substitutions don't inherit errexit by default. Only inherit it when
	// command_subst_inherits_errexit is enabled, otherwise disable errexit in the
	// subshell.
	if !shell.options().command_subst_inherits_errexit {
		subshell.options_mut().exit_on_nonzero_command_exit = false;
	}

	// Get our own set of parameters we can customize and use.
	let mut params = params.clone();
	params.process_group_policy = ProcessGroupPolicy::SameProcessGroup;
	params.disable_command_output_marking();

	// Set up pipe so we can read the output.
	let (reader, writer) = io::pipe()?;
	params.set_fd(OpenFiles::STDOUT_FD, writer.into());

	let mut async_reader = AsyncPipeReader::new(reader)?;

	let cmd_join_handle = spawn_on_own_thread(
		shell.stage_limits.clone().until(params.cancel_token()),
		run_substitution_command(subshell, params, s),
	);

	let output_str = async_reader.read_to_string().await?;

	// Now observe the command's completion.
	let run_result = cmd_join_handle.await?;
	let cmd_result = run_result?;

	// Store the status.
	shell.set_last_exit_status(cmd_result.exit_code.into());

	// Note: $_ is naturally isolated from the parent because we cloned the
	// shell to run the substitution.

	Ok(output_str)
}

async fn run_substitution_command(
	mut shell: Shell<impl extensions::ShellExtensions>,
	mut params: ExecutionParameters,
	command: String,
) -> Result<ExecutionResult, error::Error> {
	// Parse the string into a whole shell program.
	let parse_result = shell.parse_string(command);

	// Check for a command that is only an input redirection ("< file").
	// If detected, emulate `cat file` to stdout and return immediately.
	// If we failed to parse, then we'll fall below and handle it there.
	if let Ok(program) = &parse_result {
		if let Some(redir) = try_unwrap_bare_input_redir_program(program) {
			interp::setup_redirect(&mut shell, &mut params, redir).await?;
			io::copy(&mut params.stdin(&shell), &mut params.stdout(&shell))?;
			return Ok(ExecutionResult::new(0));
		}
	}

	// TODO(source-info): review this
	let source_info = SourceInfo::from("main");

	// Handle the parse result using default shell behavior.
	shell
		.run_parsed_result(parse_result, &source_info, &params)
		.await
}

// Detects a subshell command that consists solely of a single input redirection
// (e.g., "< file"), returning the IoRedirect when present.
fn try_unwrap_bare_input_redir_program(program: &ast::Program) -> Option<&ast::IoRedirect> {
	// We're looking for exactly one complete command...
	let [complete] = program.complete_commands.as_slice() else {
		return None;
	};

	// ...a single list item...
	let ast::CompoundList(items) = complete;
	let [item] = items.as_slice() else {
		return None;
	};

	// ...with a single pipeline (no && or || chaining)...
	let and_or = &item.0;
	if !and_or.additional.is_empty() {
		return None;
	}

	// ...not negated...
	let pipeline = &and_or.first;
	if pipeline.bang {
		return None;
	}

	// ...with a single command in the pipeline...
	let [ast::Command::Simple(simple_cmd)] = pipeline.seq.as_slice() else {
		return None;
	};

	// ...with no program word/name and no suffix...
	if simple_cmd.word_or_name.is_some() || simple_cmd.suffix.is_some() {
		return None;
	}

	// ...and exactly one prefix containing an I/O redirect...
	let prefix = simple_cmd.prefix.as_ref()?;
	let [ast::CommandPrefixOrSuffixItem::IoRedirect(redir)] = prefix.0.as_slice() else {
		return None;
	};

	// ...that is a file input redirection to a filename, targeting stdin.
	match redir {
		ast::IoRedirect::File(
			fd,
			ast::IoFileRedirectKind::Read,
			ast::IoFileRedirectTarget::Filename(..),
		) if fd.is_none_or(|fd| fd == OpenFiles::STDIN_FD) => Some(redir),
		_ => None,
	}
}

/// What to do with the child's controlling-tty/session ownership immediately
/// before spawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildSessionAction {
	/// Call `setsid()` (via `cmd.detach_session()`) so the child cannot stop
	/// the parent through SIGTTIN/SIGTTOU on the inherited tty.
	DetachSession,
	/// Move the child to the foreground of its tty so it participates in
	/// interactive job control.
	TakeForeground,
	/// Leave session/foreground state alone.
	None,
}

/// Decide whether to detach the child's session, foreground it, or do nothing.
///
/// The pre-fix code only detached when `new_pg` was set, which is gated on
/// brush's interactive job-control path. When brush is embedded in a
/// non-interactive host (e.g. embedded shell execution), `new_pg` is false, the
/// child inherited the host's controlling tty, and any `/dev/tty` open or
/// `tcsetpgrp` call from the child could SIGTTIN/SIGTTOU and stop the host.
///
/// A child whose stdin is **not** a terminal therefore always detaches, even
/// when it is a stage of a multi-command pipeline. An interactive program in a
/// pipeline (`zsh -i ... | awk`) would otherwise open `/dev/tty`, `tcsetpgrp`
/// itself to the foreground, and leave the host stopped on its next tty read.
/// `setsid()` puts each stage in its own session with no controlling tty, so it
/// cannot reach `/dev/tty` at all. The historical EPERM hazard — a later stage
/// `setpgid()`-joining a leader that already moved to a new session — is
/// avoided in `execute_external_command`, which skips `process_group(...)`
/// entirely for detached children; pipeline stages no longer share one process
/// group, which the embedded host does not rely on (it cancels via the
/// descendant tree, and pipes are session-independent).
///
/// `in_pipeline_group` is no longer consulted: a pipeline stage that
/// legitimately needs the shared tty group has terminal stdin and is handled by
/// the `child_stdin_is_terminal` arm before pipeline membership would ever
/// matter.
///
/// Foregrounding remains gated on `new_pg && child_stdin_is_terminal`.
pub const fn child_session_action(
	new_pg: bool,
	child_stdin_is_terminal: bool,
	_in_pipeline_group: bool,
) -> ChildSessionAction {
	if new_pg && child_stdin_is_terminal {
		return ChildSessionAction::TakeForeground;
	}

	if child_stdin_is_terminal {
		return ChildSessionAction::None;
	}

	ChildSessionAction::DetachSession
}

/// The absolute file a launch of `command_name` starts: an absolute path as
/// given, a name with a path separator made absolute against the shell's
/// working directory, and a bare name (`exec curl`) as found on the shell's
/// `PATH`, or `None` when no `PATH` directory holds it.
fn launch_program<'n, SE: extensions::ShellExtensions>(
	shell: &Shell<SE>,
	command_name: &'n str,
) -> Option<Cow<'n, Path>> {
	#[cfg(test)]
	sandbox_tests::LAUNCH_RESOLUTIONS.with(|count| count.set(count.get() + 1));
	let program = Path::new(command_name);
	if program.is_absolute() {
		return Some(Cow::Borrowed(program));
	}
	if sys::fs::contains_path_separator(command_name) {
		return Some(Cow::Owned(shell.absolute_path(program)));
	}
	// An empty `PATH` entry names the working directory, so what the search
	// finds can still be relative.
	let found = shell.find_first_executable_in_path(command_name)?;
	Some(Cow::Owned(if found.is_absolute() {
		found
	} else {
		shell.absolute_path(found)
	}))
}

#[cfg(test)]
mod sandbox_tests {
	#[cfg(unix)]
	mod background_thread_tests;
	#[cfg(unix)]
	mod cancel_grace_tests;
	#[cfg(unix)]
	mod job_queue_tests;
	#[cfg(unix)]
	mod named_pipe_tests;
	#[cfg(unix)]
	mod pipeline_stage_tests;
	#[cfg(unix)]
	mod wrapped_property_tests;

	use std::{
		ffi::{OsStr, OsString},
		fs,
		sync::Arc,
	};

	use super::*;
	use crate::{
		OpenError, OpenRequest, PathAccess, PathDenied, PathPolicy, SpawnWrapper, stages::StageSlots,
	};

	/// Each observed launch: its program, if the shell found one, and its
	/// arguments.
	type Launches = parking_lot::Mutex<Vec<(Option<PathBuf>, Vec<OsString>)>>;

	/// Records one launch, resolving its program as a wrapper that keeps it
	/// would.
	fn record<'p>(
		launches: &Launches,
		program: &dyn Fn() -> Option<Cow<'p, Path>>,
		args: &mut dyn Iterator<Item = &OsStr>,
	) {
		launches
			.lock()
			.push((program().map(Cow::into_owned), args.map(OsStr::to_os_string).collect()));
	}

	fn launch(program: &str, args: &[&str]) -> (Option<PathBuf>, Vec<OsString>) {
		(Some(PathBuf::from(program)), args.iter().map(OsString::from).collect())
	}

	#[derive(Default)]
	struct EnvWrapper {
		prefix:   Vec<OsString>,
		observed: Launches,
	}

	impl SpawnWrapper for EnvWrapper {
		fn launcher(&self) -> Option<(&OsStr, &[OsString])> {
			Some((OsStr::new("/usr/bin/env"), &self.prefix))
		}

		fn env_allowed(&self, key: &str) -> bool {
			key != "FILTERED"
		}

		fn observe_launch<'p>(
			&self,
			program: &dyn Fn() -> Option<Cow<'p, Path>>,
			args: &mut dyn Iterator<Item = &OsStr>,
		) {
			record(&self.observed, program, args);
		}
	}

	/// The wrapper sees each launch once: its program, a relative path made
	/// absolute against the shell's working directory and a bare name found on
	/// `PATH` (none when no `PATH` directory holds it), and its arguments
	/// without the launcher prefix or the program itself.
	#[test]
	fn compose_std_command_prefixes_spawn_wrapper() -> crate::TestResult<()> {
		let mut shell: Shell = Shell::default();
		shell.set_working_dir("/")?;
		shell.set_env_global("PATH", crate::ShellVariable::new("/nonexistent:/bin"))?;
		let mut params = ExecutionParameters::default();
		let wrapper =
			Arc::new(EnvWrapper { prefix: vec![OsString::from("--")], ..EnvWrapper::default() });
		params.set_spawn_wrapper(wrapper.clone());
		let context = ExecutionContext { shell: &mut shell, command_name: "echo".into(), params };

		let cmd = compose_std_command(
			&context,
			"/bin/echo",
			"custom-argv0",
			&["hello", "https://example.com"],
			true,
		)?;
		assert_eq!(cmd.get_program(), OsStr::new("/usr/bin/env"));
		assert_eq!(cmd.get_args().collect::<Vec<_>>(), [
			OsStr::new("--"),
			OsStr::new("/bin/echo"),
			OsStr::new("hello"),
			OsStr::new("https://example.com")
		]);
		compose_std_command(&context, "./bin/tool", "tool", &["-q"], true)?;
		compose_std_command(&context, "echo", "echo", &["-n"], true)?;
		compose_std_command(&context, "nosuch", "nosuch", &["https://example.com"], true)?;
		assert_eq!(*wrapper.observed.lock(), [
			launch("/bin/echo", &["hello", "https://example.com"]),
			launch("/bin/tool", &["-q"]),
			launch("/bin/echo", &["-n"]),
			(None, vec![OsString::from("https://example.com")]),
		]);

		Ok(())
	}

	struct ArgsRecorder(Launches);

	impl SpawnWrapper for ArgsRecorder {
		fn launcher(&self) -> Option<(&OsStr, &[OsString])> {
			None
		}

		fn env_allowed(&self, _key: &str) -> bool {
			true
		}

		fn observe_launch<'p>(
			&self,
			program: &dyn Fn() -> Option<Cow<'p, Path>>,
			args: &mut dyn Iterator<Item = &OsStr>,
		) {
			record(&self.0, program, args);
		}
	}

	/// A running script hands the wrapper each external program it launches,
	/// with the expanded arguments, wherever the interpreter composes the
	/// launch: a simple command, each pipeline stage, a command substitution,
	/// a relative path made absolute against the working directory, and
	/// `exec`, whose bare name is found on `PATH` (none in a subshell whose
	/// `exec` names a program no `PATH` directory holds). A builtin hands it
	/// nothing. As in envd, the root shell is protected, so its `exec` runs a
	/// child and ends the script.
	#[cfg(unix)]
	#[tokio::test]
	async fn spawn_wrappers_observe_expanded_external_arguments() -> crate::TestResult<()> {
		let mut shell: Shell = Shell::builder()
			.builtins(builtins::default_builtins())
			.build()
			.await?;
		let recorder = Arc::new(ArgsRecorder(Launches::default()));
		let mut params = shell.default_exec_params();
		params.set_spawn_wrapper(recorder.clone());
		params.set_protect_host_process(true);
		let script = "PATH=/nonexistent:/bin
			url=https://example.com
			echo \"$url\" >/dev/null
			/bin/echo -n \"$url\" x >/dev/null
			/bin/echo -n \"$url\" p | /bin/cat >/dev/null
			subst=$(/bin/echo -n \"$url\" s)
			(exec -a fetch nosuch -q \"$url\") 2>/dev/null
			(cd /bin && ./echo -n y >/dev/null)
			exec echo -n \"$url\" e >/dev/null
			/bin/echo never";
		let result = shell
			.run_string(script, &SourceInfo::from("(spawn wrapper test)"), &params)
			.await?;
		assert!(result.is_success());
		assert_eq!(*recorder.0.lock(), [
			launch("/bin/echo", &["-n", "https://example.com", "x"]),
			launch("/bin/echo", &["-n", "https://example.com", "p"]),
			launch("/bin/cat", &[]),
			launch("/bin/echo", &["-n", "https://example.com", "s"]),
			(None, vec![OsString::from("-q"), OsString::from("https://example.com")]),
			launch("/bin/echo", &["-n", "y"]),
			launch("/bin/echo", &["-n", "https://example.com", "e"]),
		]);

		Ok(())
	}

	/// A descriptor of the host that an unsealed `exec` passes on: open without
	/// close-on-exec, at a number the shell's own table does not use.
	#[cfg(unix)]
	fn inheritable_host_fd() -> io::Result<std::os::fd::OwnedFd> {
		use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};

		let file = fs::File::open("/dev/null")?;
		// SAFETY: `F_DUPFD` only reads `file` and returns a new descriptor.
		let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 100) };
		if fd < 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: `fcntl` just returned `fd`, and nothing else owns it.
		Ok(unsafe { OwnedFd::from_raw_fd(fd) })
	}

	/// Runs `script` as [`try_fd_script`] does and expects it to succeed.
	#[cfg(unix)]
	async fn run_fd_script(
		script: &str,
		dir: &Path,
		wrapper: Option<Arc<dyn SpawnWrapper>>,
		detach_reparent: bool,
	) -> crate::TestResult<()> {
		let (success, stderr) = try_fd_script(script, dir, wrapper, detach_reparent).await?;
		assert!(success, "script failed: {script}: {stderr}");
		Ok(())
	}

	/// Runs `script` in `dir` under a protected root shell, as envd does, with
	/// `wrapper` installed for its external commands. Returns whether it
	/// succeeded, and its standard error.
	#[cfg(unix)]
	async fn try_fd_script(
		script: &str,
		dir: &Path,
		wrapper: Option<Arc<dyn SpawnWrapper>>,
		detach_reparent: bool,
	) -> crate::TestResult<(bool, String)> {
		use std::io::{Read as _, Seek as _};

		let mut stderr = tempfile::tempfile()?;
		let mut shell: Shell = Shell::builder()
			.builtins(builtins::default_builtins())
			.build()
			.await?;
		shell.set_working_dir(dir)?;
		let mut params = shell.default_exec_params();
		params.set_protect_host_process(true);
		params.detach_reparent = detach_reparent;
		params.set_fd(OpenFiles::STDERR_FD, stderr.try_clone()?.into());
		if let Some(wrapper) = wrapper {
			params.set_spawn_wrapper(wrapper);
		}
		let result = shell
			.run_string(script, &SourceInfo::from("(descriptor seal test)"), &params)
			.await?;
		stderr.rewind()?;
		let mut text = String::new();
		stderr.read_to_string(&mut text)?;
		Ok((result.is_success(), text))
	}

	/// A command behind a launcher never starts with a directory of the host as
	/// a descriptor, however the shell starts it: from there it could walk the
	/// host's mounts past its sandbox. The same launches run without a launcher
	/// and see the descriptor, so the refusal is what stops them.
	#[cfg(unix)]
	// `read < <(…)` blocks its thread until the substituted command writes.
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn wrapped_commands_never_get_a_directory_descriptor() -> crate::TestResult<()> {
		// Leaves `ran` in the working directory when it runs with the descriptor.
		let probe = |fd| std::format!("/bin/sh -c '[ -e /dev/fd/{fd} ] && : >ran'");
		let three = probe(3);
		for (script, detach_reparent) in [
			(std::format!("{three} 3<."), false),
			(std::format!("{three} 3</"), false),
			(std::format!("{} <.", probe(0)), false),
			(std::format!("{} 1<.", probe(1)), false),
			(std::format!("{} 2<.", probe(2)), false),
			(std::format!("exec 3<.\n{three}"), false),
			(std::format!("exec 3<.\n{three} | :"), false),
			(std::format!("exec 3<.\n: | {three}"), false),
			(std::format!("exec 3<.\n{three} &\nwait"), false),
			(std::format!("exec 3<.\nsubst=$({three})"), false),
			(std::format!("exec 3<.\nread -r line < <({three})"), false),
			(std::format!("exec 3<.\n(exec -a probe {three})"), false),
			(std::format!("exec 3<.\nexec {three}"), false),
			// The substitution reads to end of file, so it waits for the grandchild.
			(std::format!("exec 3<.\nsubst=$({three})"), true),
		] {
			let no_launcher = Arc::new(ArgsRecorder(Launches::default()));
			let wrappers: [(Option<Arc<dyn SpawnWrapper>>, bool); 3] = [
				(None, true),
				(Some(no_launcher), true),
				(Some(Arc::new(EnvWrapper::default())), false),
			];
			for (wrapper, runs) in wrappers {
				let dir = tempfile::tempdir()?;
				let (_, stderr) = try_fd_script(&script, dir.path(), wrapper, detach_reparent).await?;
				assert_eq!(dir.path().join("ran").exists(), runs, "{script}: {stderr}");
			}
		}
		Ok(())
	}

	/// A terminal that a run without a launcher kept in the session does not
	/// reach a command behind one, under any number. The run's own terminal
	/// does, as a standard stream, and so does a harmless device. Without a
	/// launcher every one of the commands runs.
	#[cfg(unix)]
	#[tokio::test]
	async fn wrapped_commands_never_get_a_terminal_the_session_kept() -> crate::TestResult<()> {
		let source = SourceInfo::from("(kept terminal test)");
		for (script, passes) in [
			("/bin/sh -c ': >ran'", false),
			("/bin/sh -c ': >ran' 3<&-", true),
			("/bin/sh -c ': >ran' <&3 3<&-", false),
			("/bin/sh -c ': >ran' >&3 3<&-", false),
			("/bin/sh -c ': >ran' 3</dev/null", true),
		] {
			for wrapped in [false, true] {
				let dir = tempfile::tempdir()?;
				let mut shell: Shell = Shell::builder()
					.builtins(builtins::default_builtins())
					.build()
					.await?;
				shell.set_working_dir(dir.path())?;

				let kept = nix::pty::openpty(None, None)?;
				let mut params = shell.default_exec_params();
				params.set_fd(5, fs::File::from(kept.slave).into());
				shell.run_string("exec 3<&5 5<&-", &source, &params).await?;

				let own = nix::pty::openpty(None, None)?;
				let terminal = fs::File::from(own.slave);
				let mut params = shell.default_exec_params();
				for stream in OpenFiles::STDIN_FD..=OpenFiles::STDERR_FD {
					params.set_fd(stream, terminal.try_clone()?.into());
				}
				if wrapped {
					params.set_spawn_wrapper(Arc::new(EnvWrapper::default()));
				}
				shell.run_string(script, &source, &params).await?;
				assert_eq!(
					dir.path().join("ran").exists(),
					passes || !wrapped,
					"{script}, wrapped: {wrapped}"
				);
			}
		}
		Ok(())
	}

	/// A protected input file above the limit for a copy fails the command, and
	/// the message names the limit, whether the command's own redirection or an
	/// earlier `exec` opens the file. Without a launcher the command gets the
	/// file. It is sparse: only a copy would take up the disk.
	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn wrapped_commands_get_no_copy_of_a_huge_file() -> crate::TestResult<()> {
		for script in ["/bin/sh -c ': >ran' <input", "exec 3<input; /bin/sh -c ': >ran' <&3"] {
			for wrapped in [false, true] {
				let dir = tempfile::tempdir()?;
				fs::File::create(dir.path().join("input"))?.set_len((1 << 30) + 1)?;
				let wrapper = wrapped.then(|| Arc::new(EnvWrapper::default()) as Arc<dyn SpawnWrapper>);
				let (_, stderr) = try_fd_script(script, dir.path(), wrapper, false).await?;
				let case = std::format!("{script}, wrapped: {wrapped}: {stderr}");
				assert_eq!(dir.path().join("ran").exists(), !wrapped, "{case}");
				assert_eq!(stderr.contains("1024 MiB limit"), wrapped, "{case}");
			}
		}
		Ok(())
	}

	/// A command behind a launcher cannot write a file through the read-only
	/// descriptor it was given, and still reads it from the shell's offset.
	/// Where the path policy admits writing, and without a launcher, it gets
	/// the file itself: there the same script changes it.
	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn wrapped_commands_cannot_reopen_a_read_only_file_for_writing() -> crate::TestResult<()> {
		let admit_all: Arc<dyn PathPolicy> = Arc::new(HiddenRoot(PathBuf::from("/nonexistent")));
		for (wrapped, policy, changes) in
			[(true, None, false), (true, Some(admit_all), true), (false, None, true)]
		{
			for (script, seen) in [
				("/bin/sh -c '/bin/cat; echo changed >/proc/self/fd/0' <input >seen", "one\ntwo\n"),
				(
					"exec 3<input; read -r line <&3
					/bin/sh -c '/bin/cat <&3; echo changed >/proc/self/fd/3' >seen",
					"two\n",
				),
			] {
				let dir = tempfile::tempdir()?;
				let input = dir.path().join("input");
				fs::write(&input, "one\ntwo\n")?;
				let mut shell: Shell = Shell::builder()
					.builtins(builtins::default_builtins())
					.build()
					.await?;
				shell.set_working_dir(dir.path())?;
				let mut params = shell.default_exec_params();
				params.set_fd(OpenFiles::STDERR_FD, crate::openfiles::null()?);
				if wrapped {
					params.set_spawn_wrapper(Arc::new(EnvWrapper::default()));
				}
				if let Some(policy) = &policy {
					params.set_path_policy(policy.clone());
				}
				shell
					.run_string(script, &SourceInfo::from("(read-only input test)"), &params)
					.await?;
				let case = std::format!("{script}, wrapped: {wrapped}, changes: {changes}");
				assert_eq!(fs::read_to_string(dir.path().join("seen"))?, seen, "{case}");
				assert_eq!(fs::read_to_string(&input)? != "one\ntwo\n", changes, "{case}");
			}
		}
		Ok(())
	}

	/// Commands and builtins that share an open file go on where the last one
	/// stopped, behind a launcher too, where a protected file is replaced by a
	/// copy. The script's own output without a launcher says what is right.
	#[cfg(unix)]
	#[tokio::test]
	async fn wrapped_commands_share_the_offset_of_an_open_file() -> crate::TestResult<()> {
		let lines = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";
		// More than is copied into memory.
		let large = (64 << 20) + 1;
		for (script, size) in [
			("{ /usr/bin/head -1; /bin/cat; } <input >out", None),
			("{ read -r a; echo \"read $a\"; /bin/cat; } <input >out", None),
			("while read -r a; do echo \"read $a\"; /usr/bin/head -1; done <input >out", None),
			("f() { /usr/bin/head -1; /usr/bin/head -1; }; f <input >out", None),
			("{ /usr/bin/head -1 | /bin/cat; /bin/cat | /bin/cat; } <input >out", None),
			("exec 3<input; /usr/bin/head -1 <&3 >out; /bin/cat <&3 >>out", None),
			(
				"exec 3<input 4<&3; /usr/bin/head -1 <&3 >out; read -r a <&4; echo \"read $a\" >>out
				/usr/bin/head -1 <&4 >>out; /bin/cat <&3 >>out",
				None,
			),
			(
				"exec 3<input 4</dev/fd/3; /usr/bin/head -1 <&3 >out; /usr/bin/head -1 <&4 >>out
				/bin/cat <&3 >>out",
				None,
			),
			(
				"exec 3<input; (/usr/bin/head -1 <&3) >out; a=$(/usr/bin/head -1 <&3)
				mapfile -n 1 -u 3 b; echo \"substituted $a, mapped ${b[0]}\" >>out; /bin/cat <&3 >>out",
				None,
			),
			(
				"exec 3<input 4<&3; /usr/bin/head -1 <&3 >out; read -r a <&4; echo \"read $a\" >>out
				/usr/bin/head -1 <&4 >>out; /bin/cat <&3 | /usr/bin/cksum >>out",
				Some(large),
			),
		] {
			let mut outputs = Vec::new();
			for wrapped in [false, true] {
				let dir = tempfile::tempdir()?;
				let input = dir.path().join("input");
				fs::write(&input, lines)?;
				if let Some(size) = size {
					fs::File::options()
						.write(true)
						.open(&input)?
						.set_len(size)?;
				}
				let wrapper = wrapped.then(|| Arc::new(EnvWrapper::default()) as Arc<dyn SpawnWrapper>);
				run_fd_script(script, dir.path(), wrapper, false).await?;
				outputs.push(fs::read_to_string(dir.path().join("out"))?);
			}
			assert!(outputs[0].contains("one\n"), "the reference read nothing: {script}");
			assert_eq!(outputs[1], outputs[0], "{script}");
		}
		Ok(())
	}

	/// A stage of a pipeline that fails with an error of the shell ends alone:
	/// the message goes to the stage's own standard error, the pipeline waits
	/// for its other stages, and the script goes on after it. Found by
	/// [`wrapped_property_tests`], where the count of the first script was
	/// missing: the script had ended while `wc` still ran.
	#[cfg(unix)]
	#[tokio::test(flavor = "multi_thread")]
	async fn pipelines_wait_for_every_stage_after_one_fails() -> crate::TestResult<()> {
		for (stage, reader, seen) in [
			("{ while read -r a; do :; done <&9; }", "/usr/bin/wc -l | /usr/bin/tr -d ' '", "1\n"),
			("while read -r a; do :; done <&9", "/bin/cat", ""),
			("read -r -u 9 a", "/bin/cat", "error: read: bad file descriptor: 9\n"),
			("f", "/bin/cat", "error: bad file descriptor: 9\n"),
		] {
			for wrapped in [false, true] {
				let dir = tempfile::tempdir()?;
				let script = std::format!(
					"f() {{ while read -r a; do :; done <&9; }}
					{stage} 2>&1 | {{ /bin/sleep 0.1; {reader}; }} >out; echo \"status $?\" >>out"
				);
				let wrapper = wrapped.then(|| Arc::new(EnvWrapper::default()) as Arc<dyn SpawnWrapper>);
				run_fd_script(&script, dir.path(), wrapper, false).await?;
				let out = fs::read_to_string(dir.path().join("out"))?;
				assert_eq!(out, std::format!("{seen}status 0\n"), "{script}, wrapped: {wrapped}");
			}
		}
		Ok(())
	}

	/// A compound command whose redirection fails ends alone: the message goes
	/// where its standard error points and the list around it goes on. Found by
	/// [`wrapped_property_tests`], where the message raced the redirected
	/// output.
	#[cfg(unix)]
	#[tokio::test(flavor = "multi_thread")]
	async fn a_failed_redirection_of_a_compound_command_ends_that_command_only()
	-> crate::TestResult<()> {
		for command in [
			"while :; do break; done <&9",
			"if :; then :; fi <&9",
			"{ :; } <&9",
			"(:) <&9",
			"[[ a ]] <&9",
		] {
			let dir = tempfile::tempdir()?;
			let script = std::format!("{{ {command}; echo \"status $?\"; }} >out 2>&1");
			run_fd_script(&script, dir.path(), None, false).await?;
			let out = fs::read_to_string(dir.path().join("out"))?;
			assert_eq!(out, "error: bad file descriptor: 9\nstatus 1\n", "{command}");
		}
		Ok(())
	}

	/// A stage that waits for input in a builtin does not keep the stage before
	/// it from going on. Found by [`wrapped_property_tests`] as a rare hang;
	/// with a single worker, which the reading stage would block, it is a
	/// certain one.
	#[cfg(unix)]
	#[test]
	fn reading_stages_leave_the_other_stages_running() -> crate::TestResult<()> {
		for reader in ["{ read -r a; read -r b; echo \"$a $b\"; }", "f"] {
			let dir = tempfile::tempdir()?;
			let script = std::format!(
				"f() {{ read -r a; read -r b; echo \"$a $b\"; }}
				{{ /bin/echo one; /bin/echo two; }} | {reader} >out"
			);
			let (sender, receiver) = std::sync::mpsc::channel();
			let path = dir.path().to_path_buf();
			// A thread that can be left behind when it hangs.
			std::thread::spawn(move || {
				let runtime = tokio::runtime::Builder::new_current_thread()
					.enable_all()
					.build()
					.expect("runtime");
				let ran = runtime
					.block_on(run_fd_script(&script, &path, None, false))
					.map_err(|error| error.to_string());
				let _ = sender.send(ran);
			});
			receiver.recv_timeout(std::time::Duration::from_secs(20))??;
			assert_eq!(fs::read_to_string(dir.path().join("out"))?, "one two\n", "{reader}");
		}
		Ok(())
	}

	/// Runs `script` in `dir`, with `stdin` and a token that cancels it, on a
	/// runtime that has two threads for blocking work. The outcome arrives in
	/// the channel; a run that hangs can be left behind.
	#[cfg(unix)]
	fn run_with_few_blocking_threads(
		script: &str,
		dir: &Path,
		stdin: OpenFile,
		token: CancellationToken,
	) -> std::sync::mpsc::Receiver<Result<bool, String>> {
		let (sender, receiver) = std::sync::mpsc::channel();
		let (script, dir) = (script.to_owned(), dir.to_path_buf());
		std::thread::spawn(move || {
			let runtime = tokio::runtime::Builder::new_multi_thread()
				.worker_threads(2)
				.max_blocking_threads(2)
				.enable_all()
				.build()
				.expect("runtime");
			let ran = runtime.block_on(async {
				let mut shell: Shell = Shell::builder()
					.builtins(builtins::default_builtins())
					.build()
					.await?;
				shell.set_working_dir(&dir)?;
				let mut params = shell.default_exec_params();
				params.set_protect_host_process(true);
				params.set_cancel_token(token);
				params.set_fd(OpenFiles::STDIN_FD, stdin);
				let source = SourceInfo::from("(pipeline stage test)");
				let result = shell.run_string(script, &source, &params).await?;
				Ok::<_, error::Error>(result.is_success())
			});
			let _ = sender.send(ran.map_err(|error| error.to_string()));
			runtime.shutdown_background();
		});
		receiver
	}

	/// Stages nested deeper than the runtime has blocking threads all run, be
	/// they functions, groups or builtins.
	#[cfg(unix)]
	#[test]
	fn nested_stages_need_no_blocking_threads() -> crate::TestResult<()> {
		for stage in ["f $(($1-1))", "{ f $(($1-1)); }", "eval 'f $(($1-1))'"] {
			let dir = tempfile::tempdir()?;
			let script = std::format!(
				"f() {{ if (($1)); then {stage} | /bin/cat; else echo deep; fi; }}; f 20 >out"
			);
			let null = crate::openfiles::null()?;
			let ran =
				run_with_few_blocking_threads(&script, dir.path(), null, CancellationToken::new())
					.recv_timeout(std::time::Duration::from_secs(30))
					.map_err(|error| std::format!("{stage}: {error}"))??;
			assert!(ran, "{stage}");
			assert_eq!(fs::read_to_string(dir.path().join("out"))?, "deep\n", "{stage}");
		}
		Ok(())
	}

	/// Cancellation ends a run whose stages all wait, also for a builtin that
	/// does not notice it: here `mapfile`, which reads a pipe that stays open.
	#[cfg(unix)]
	#[test]
	fn cancellation_ends_a_run_with_waiting_stages() -> crate::TestResult<()> {
		for waits in ["read -r a", "mapfile m", "/bin/sleep 60"] {
			let dir = tempfile::tempdir()?;
			let script = std::format!(
				"f() {{ if (($1)); then f $(($1-1)) | /bin/cat; else : >started; {waits}; fi; }}; f 20"
			);
			let (reader, writer) = io::pipe()?;
			let token = CancellationToken::new();
			let run = run_with_few_blocking_threads(&script, dir.path(), reader.into(), token.clone());
			let limit = std::time::Instant::now() + std::time::Duration::from_secs(30);
			while !dir.path().join("started").exists() {
				assert!(std::time::Instant::now() < limit, "{waits}: the innermost stage never ran");
				std::thread::sleep(std::time::Duration::from_millis(10));
			}
			// The innermost stage reaches its wait after it has made the file.
			std::thread::sleep(std::time::Duration::from_millis(200));
			assert!(run.try_recv().is_err(), "{waits}: the run ended before it was cancelled");
			token.cancel();
			let ran = run
				.recv_timeout(std::time::Duration::from_secs(10))
				.map_err(|error| std::format!("{waits}: {error}"))?;
			assert!(!matches!(ran, Ok(true)), "{waits}");
			drop(writer);
		}
		Ok(())
	}

	/// A stage above the limit is refused with an error that says so, and one
	/// that ends makes room for the next.
	#[tokio::test(flavor = "multi_thread")]
	async fn stages_above_the_limit_are_refused() -> crate::TestResult<()> {
		let limits =
			StageLimits::new(1, Arc::new(StageSlots::new(2)), std::time::Duration::from_millis(50));
		let (release, held) = oneshot::channel::<()>();
		let first = start_stage(
			async {
				let _ = held.await;
				Ok(ExecutionResult::new(7))
			},
			limits.clone().take().await?,
		)
		.map_err(|refused| refused.error)?;
		let refused = limits.clone().take().await;
		let message = refused.err().map(|error| error.to_string());
		assert_eq!(message.as_deref(), Some("cannot start another pipeline stage: 1 are running"));
		let _ = release.send(());
		assert_eq!(u8::from(first.await??.exit_code), 7);
		let next = start_stage(async { Ok(ExecutionResult::new(8)) }, limits.take().await?)
			.map_err(|refused| refused.error)?;
		assert_eq!(u8::from(next.await??.exit_code), 8);
		Ok(())
	}

	/// A stage that waits for a slot when its run is cancelled never starts, not
	/// even if a slot becomes free at the same moment. The control does start.
	#[tokio::test(flavor = "multi_thread")]
	async fn a_waiting_stage_ends_with_its_run() -> crate::TestResult<()> {
		let limit = std::time::Duration::from_secs(10);
		for (cancelled, freed) in [(true, false), (true, true), (false, true)] {
			let limits = StageLimits::new(1, Arc::new(StageSlots::new(2)), limit * 3);
			let held = limits.clone().take().await?;
			let token = CancellationToken::new();
			let (started, starts) = oneshot::channel();
			let waiting = spawn_on_own_thread(limits.until(Some(token.clone())), async move {
				let _ = started.send(());
				Ok(ExecutionResult::success())
			});
			assert!(!waiting.is_finished());
			if cancelled {
				token.cancel();
			}
			let held = (!freed).then_some(held);
			let result = tokio::time::timeout(limit, waiting).await??;
			drop(held);
			let interrupted =
				result.is_err_and(|error| matches!(error.kind(), ErrorKind::Interrupted));
			assert_eq!(interrupted, cancelled, "freed: {freed}");
			assert_eq!(starts.await.is_err(), cancelled, "freed: {freed}");
		}
		Ok(())
	}

	/// What the path policy refuses to any stage of a pipeline fails the whole
	/// command. The host reads that status: it offers to approve a refused
	/// access only when the command failed. The other stages end first. The same
	/// stage that fails for a reason of its own, a missing directory, fails
	/// alone.
	#[cfg(unix)]
	#[tokio::test(flavor = "multi_thread")]
	async fn a_denial_in_any_stage_fails_the_command() -> crate::TestResult<()> {
		for (stage, message) in [
			("{ echo x; } >DIR/x", "sandbox denied"),
			("while read -r a; do :; done <DIR/x", "sandbox denied"),
			("f", "sandbox denied"),
			("{ { echo x; } >DIR/x | /bin/cat; }", "sandbox denied"),
			("source DIR/x", "failed to source file"),
		] {
			for (dir_name, denied) in [("hidden", true), ("missing", false)] {
				let dir = tempfile::tempdir()?;
				let root = dir.path().canonicalize()?;
				let script = std::format!(
					"f() {{ {{ echo x; }} >DIR/x; }}
					{stage} | {{ /bin/sleep 0.1; /bin/cat; : >waited; }}; : >after"
				)
				.replace("DIR", dir_name);
				let mut stderr = tempfile::tempfile()?;
				let mut shell: Shell = Shell::builder()
					.builtins(builtins::default_builtins())
					.build()
					.await?;
				shell.set_working_dir(&root)?;
				let mut params = shell.default_exec_params();
				params.set_protect_host_process(true);
				params.set_path_policy(Arc::new(HiddenRoot(root.join("hidden"))));
				params.set_fd(OpenFiles::STDIN_FD, crate::openfiles::null()?);
				params.set_fd(OpenFiles::STDERR_FD, stderr.try_clone()?.into());
				let result = shell
					.run_string(&script, &SourceInfo::from("(denied stage test)"), &params)
					.await?;
				let mut text = String::new();
				io::Seek::rewind(&mut stderr)?;
				io::Read::read_to_string(&mut stderr, &mut text)?;
				let case = std::format!("{script}: {text}");
				assert_eq!(result.is_success(), !denied, "{case}");
				assert!(!denied || text.matches(message).count() == 1, "{case}");
				assert!(denied || !text.contains("sandbox denied"), "{case}");
				assert!(root.join("waited").exists(), "{case}");
				assert_eq!(root.join("after").exists(), !denied, "{case}");
			}
		}
		Ok(())
	}

	/// The refusal names the descriptor, fails the command and is not observed
	/// as a launch.
	#[cfg(unix)]
	#[tokio::test]
	async fn directory_descriptor_refusal_names_the_descriptor() -> crate::TestResult<()> {
		let dir = tempfile::tempdir()?;
		for (script, descriptor) in [("/bin/echo x 3<.", 3), ("/bin/cat <.", 0)] {
			let wrapper = Arc::new(EnvWrapper::default());
			let (success, stderr) =
				try_fd_script(script, dir.path(), Some(wrapper.clone()), false).await?;
			assert!(!success, "{script}");
			let expected = std::format!(
				"cannot pass descriptor {descriptor} to a sandboxed command: it is a directory"
			);
			assert!(stderr.contains(&expected), "{script}: {stderr}");
			assert!(wrapper.observed.lock().is_empty(), "{script}");
		}
		Ok(())
	}

	/// Asks an external command, on every path that starts one, whether it sees
	/// a host descriptor, and expects `answer` from each.
	#[cfg(unix)]
	async fn assert_host_fd_on_every_path(
		wrapper: Option<Arc<dyn SpawnWrapper>>,
		answer: &str,
	) -> crate::TestResult<()> {
		use std::os::fd::AsRawFd as _;

		let host_fd = inheritable_host_fd()?;
		let probe = std::format!(
			"/bin/sh -c 'if [ -e /dev/fd/{} ]; then echo visible; else echo absent; fi'",
			host_fd.as_raw_fd()
		);
		let dir = tempfile::tempdir()?;
		let script = std::format!(
			"{probe} >simple
			{probe} | /bin/cat >first_stage
			: | {probe} >last_stage
			{probe} >background &
			wait
			subst=$({probe})
			echo \"$subst\" >command_substitution
			/bin/cat <({probe}) >process_substitution
			(exec -a probe {probe}) >exec_in_subshell
			exec {probe} >exec_in_root"
		);
		run_fd_script(&script, dir.path(), wrapper.clone(), false).await?;
		// The substitution reads to end of file, so it waits for the grandchild.
		let script = std::format!("subst=$({probe})\necho \"$subst\" >reparented");
		run_fd_script(&script, dir.path(), wrapper, true).await?;

		for path in [
			"simple",
			"first_stage",
			"last_stage",
			"background",
			"command_substitution",
			"process_substitution",
			"exec_in_subshell",
			"exec_in_root",
			"reparented",
		] {
			let seen = fs::read_to_string(dir.path().join(path))?;
			assert_eq!(seen.trim_end(), answer, "host descriptor in `{path}`");
		}
		Ok(())
	}

	/// A command behind a launcher does not inherit a descriptor the host left
	/// open without close-on-exec, however the shell starts it.
	#[cfg(unix)]
	#[tokio::test]
	async fn wrapped_commands_do_not_inherit_host_descriptors() -> crate::TestResult<()> {
		assert_host_fd_on_every_path(Some(Arc::new(EnvWrapper::default())), "absent").await
	}

	/// Without a launcher nothing is sealed, so the same probe sees the
	/// descriptor: with no wrapper, and with one that has no launcher and so
	/// only observes launches and filters the environment. This also proves that
	/// the probe can tell the difference.
	#[cfg(unix)]
	#[tokio::test]
	async fn unwrapped_commands_still_inherit_host_descriptors() -> crate::TestResult<()> {
		assert_host_fd_on_every_path(None, "visible").await?;
		let no_launcher = ArgsRecorder(Launches::default());
		assert_host_fd_on_every_path(Some(Arc::new(no_launcher)), "visible").await
	}

	/// The seal keeps what the shell passes on purpose: a process substitution,
	/// a redirection of one command, and one `exec` made for the whole shell.
	/// Unwrapped commands read the same.
	#[cfg(unix)]
	#[tokio::test]
	async fn wrapped_commands_keep_descriptors_the_shell_passes() -> crate::TestResult<()> {
		let script = "/bin/cat <(/bin/echo substituted) >substitution
			/bin/sh -c '/bin/cat <&5' 5<input >redirection
			exec 6<input
			/bin/sh -c '/bin/cat <&6' >persistent";
		for wrapped in [true, false] {
			let dir = tempfile::tempdir()?;
			fs::write(dir.path().join("input"), "from file\n")?;
			let wrapper = wrapped.then(|| Arc::new(EnvWrapper::default()) as Arc<dyn SpawnWrapper>);
			run_fd_script(script, dir.path(), wrapper, false).await?;
			for (path, expected) in [
				("substitution", "substituted\n"),
				("redirection", "from file\n"),
				("persistent", "from file\n"),
			] {
				let read = fs::read_to_string(dir.path().join(path))?;
				assert_eq!(read, expected, "`{path}`, wrapped: {wrapped}");
			}
		}
		Ok(())
	}

	/// Commands that `compgen` starts for a script go through the script's
	/// spawn wrapper, so they run in its sandbox.
	#[cfg(unix)]
	#[tokio::test]
	async fn completion_commands_reach_the_spawn_wrapper() -> crate::TestResult<()> {
		for script in [
			"compgen -W '$(/bin/echo word)'",
			"compgen -C '/bin/echo word'",
			"f() { COMPREPLY=(\"$(/bin/echo word)\"); }; compgen -F f",
		] {
			let mut shell: Shell = Shell::builder()
				.builtins(builtins::default_builtins())
				.build()
				.await?;
			let recorder = Arc::new(ArgsRecorder(Launches::default()));
			let mut params = shell.default_exec_params();
			params.set_spawn_wrapper(recorder.clone());
			params.set_fd(OpenFiles::STDOUT_FD, crate::openfiles::null()?);
			shell
				.run_string(script, &SourceInfo::from("(completion test)"), &params)
				.await?;
			let programs: Vec<_> = recorder
				.0
				.lock()
				.iter()
				.map(|(program, _)| program.clone())
				.collect();
			assert_eq!(programs, [Some(PathBuf::from("/bin/echo"))], "{script}");
		}
		Ok(())
	}

	/// Refuses every path under one root, as a `read_deny` root does.
	struct HiddenRoot(PathBuf);

	impl HiddenRoot {
		fn judge(&self, path: &Path, access: PathAccess) -> Result<(), PathDenied> {
			if path.starts_with(&self.0) {
				Err(PathDenied { path: path.to_path_buf(), access })
			} else {
				Ok(())
			}
		}
	}

	impl PathPolicy for HiddenRoot {
		fn check_read(&self, path: &Path) -> Result<(), PathDenied> {
			self.judge(path, PathAccess::Read)
		}

		fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
			self.judge(path, PathAccess::Write)
		}

		fn open(&self, path: &Path, request: OpenRequest) -> Result<fs::File, OpenError> {
			let access = request.access;
			self.judge(path, access)?;
			let mut options = fs::File::options();
			match access {
				PathAccess::Read => options.read(true),
				PathAccess::CreateNew => options.write(true).create_new(true),
				PathAccess::Truncate => options.write(true).create(true).truncate(true),
				PathAccess::Append => options.append(true).create(true),
				PathAccess::ReadWrite => options.read(true).write(true).create(true),
				PathAccess::Write => options.write(true).create(true),
			};
			Ok(options.open(path)?)
		}
	}

	/// A workspace holding `hidden/tool`, an executable that leaves `ran` in
	/// the workspace when it runs.
	#[cfg(unix)]
	fn hidden_tool() -> std::io::Result<(tempfile::TempDir, PathBuf, PathBuf)> {
		use std::os::unix::fs::PermissionsExt as _;

		let workspace = tempfile::tempdir()?;
		// Canonical, so the policy judges the spelling the shell resolves.
		let root = workspace.path().canonicalize()?;
		let hidden = root.join("hidden");
		fs::create_dir(&hidden)?;
		let tool = hidden.join("tool");
		fs::write(&tool, std::format!("#!/bin/sh\n: > '{}'\n", root.join("ran").display()))?;
		fs::set_permissions(&tool, fs::Permissions::from_mode(0o755))?;
		Ok((workspace, root, tool))
	}

	/// The shell reads every program it composes through the path policy before
	/// the launch, so one the policy hides fails with a path denial and the
	/// wrapper never observes it, however it is named: an absolute path, a
	/// relative one, or a bare name (`exec tool`) found on `PATH`. A program
	/// the policy admits is observed as before.
	#[cfg(unix)]
	#[test]
	fn compose_std_command_refuses_programs_the_path_policy_hides() -> crate::TestResult<()> {
		let (_workspace, root, tool) = hidden_tool()?;
		let hidden = root.join("hidden");
		let mut shell: Shell = Shell::default();
		shell.set_working_dir(&root)?;
		shell.set_env_global(
			"PATH",
			crate::ShellVariable::new(std::format!("{}:/bin", hidden.display())),
		)?;
		let mut params = ExecutionParameters::default();
		let wrapper = Arc::new(ArgsRecorder(Launches::default()));
		params.set_spawn_wrapper(wrapper.clone());
		params.set_path_policy(Arc::new(HiddenRoot(hidden)));
		let context = ExecutionContext { shell: &mut shell, command_name: "tool".into(), params };

		let absolute = tool.to_str().expect("UTF-8 workspace");
		for name in [absolute, "hidden/tool", "tool"] {
			let denied =
				compose_std_command(&context, name, "tool", &["https://example.com"], true).err();
			assert!(
				denied.as_ref().is_some_and(|error| matches!(
					error.kind(),
					ErrorKind::PathDenied(denied) if denied.path == tool
				)),
				"{name} must end in a read denial of the program"
			);
		}
		compose_std_command(&context, "echo", "echo", &["-n"], true)?;
		assert_eq!(*wrapper.0.lock(), [launch("/bin/echo", &["-n"])]);
		Ok(())
	}

	/// `exec` launches only a program the path policy lets the shell read, as a
	/// simple command does, so a sandbox whose backend would still exec a
	/// hidden native binary (Seatbelt's `read_deny` refuses only reads) never
	/// gets the chance: in the protected root shell, in a subshell with an
	/// `exec` flag and in one without, by path or by a bare name on `PATH`, the
	/// hidden program never runs. The same `exec` of an admitted copy runs it.
	#[cfg(unix)]
	#[tokio::test]
	async fn exec_refuses_programs_the_path_policy_hides() -> crate::TestResult<()> {
		let (_workspace, root, tool) = hidden_tool()?;
		let hidden = root.join("hidden");
		let ran = root.join("ran");
		let mut shell: Shell = Shell::builder()
			.builtins(builtins::default_builtins())
			.working_dir(root.clone())
			.build()
			.await?;
		let mut params = shell.default_exec_params();
		params.set_path_policy(Arc::new(HiddenRoot(hidden.clone())));
		params.set_protect_host_process(true);
		let source = SourceInfo::from("(exec path policy test)");
		let tool = tool.display();
		for script in [
			std::format!("{tool} 2>/dev/null"),
			std::format!("exec {tool} 2>/dev/null"),
			std::format!("(exec -a fetch {tool}) 2>/dev/null"),
			std::format!("(exec {tool}) 2>/dev/null"),
			std::format!("PATH={}:/bin; exec tool 2>/dev/null", hidden.display()),
		] {
			let result = shell.run_string(&script, &source, &params).await?;
			assert!(!result.is_success(), "{script}");
			assert!(!ran.exists(), "{script} ran a program the policy hides");
		}

		let admitted = root.join("tool");
		fs::copy(hidden.join("tool"), &admitted)?;
		let script = std::format!("exec {}", admitted.display());
		let result = shell.run_string(&script, &source, &params).await?;
		assert!(result.is_success(), "{script}");
		assert!(ran.exists(), "{script} runs an admitted program");
		Ok(())
	}

	std::thread_local! {
		/// How many programs [`launch_program`] has resolved on this thread.
		pub(super) static LAUNCH_RESOLUTIONS: std::cell::Cell<usize> =
			const { std::cell::Cell::new(0) };
	}

	/// Counts the launches it observes and never asks for their program.
	#[derive(Default)]
	struct LaunchCounter(parking_lot::Mutex<usize>);

	impl SpawnWrapper for LaunchCounter {
		fn launcher(&self) -> Option<(&OsStr, &[OsString])> {
			None
		}

		fn env_allowed(&self, _key: &str) -> bool {
			true
		}

		fn observe_launch<'p>(
			&self,
			_program: &dyn Fn() -> Option<Cow<'p, Path>>,
			_args: &mut dyn Iterator<Item = &OsStr>,
		) {
			*self.0.lock() += 1;
		}
	}

	/// Composing a launch resolves its program only when something asks for
	/// it. With no path policy and a wrapper that never calls `program`, a
	/// relative path is not joined and a bare `exec` name is not searched on
	/// `PATH`. A path policy's read check resolves each launch once, and a
	/// wrapper that then asks shares that resolution.
	#[test]
	fn compose_std_command_resolves_programs_only_when_asked() -> crate::TestResult<()> {
		let launches = ["./bin/echo", "echo", "/bin/echo"];
		let mut shell: Shell = Shell::default();
		shell.set_working_dir("/")?;
		shell.set_env_global("PATH", crate::ShellVariable::new("/nonexistent:/bin"))?;

		let counter = Arc::new(LaunchCounter::default());
		let mut params = ExecutionParameters::default();
		params.set_spawn_wrapper(counter.clone());
		let context = ExecutionContext { shell: &mut shell, command_name: "echo".into(), params };
		LAUNCH_RESOLUTIONS.set(0);
		for name in launches {
			compose_std_command(&context, name, name, &["https://example.com"], true)?;
		}
		assert_eq!(*counter.0.lock(), launches.len(), "each launch is observed");
		assert_eq!(LAUNCH_RESOLUTIONS.get(), 0, "nothing asked, nothing resolved");

		let recorder = Arc::new(ArgsRecorder(Launches::default()));
		let mut params = ExecutionParameters::default();
		params.set_spawn_wrapper(recorder.clone());
		params.set_path_policy(Arc::new(HiddenRoot(PathBuf::from("/nonexistent"))));
		let context = ExecutionContext { shell: &mut shell, command_name: "echo".into(), params };
		for name in launches {
			compose_std_command(&context, name, name, &["-n"], true)?;
		}
		assert_eq!(*recorder.0.lock(), [
			launch("/bin/echo", &["-n"]),
			launch("/bin/echo", &["-n"]),
			launch("/bin/echo", &["-n"]),
		]);
		assert_eq!(
			LAUNCH_RESOLUTIONS.get(),
			launches.len(),
			"the read check and the wrapper share one resolution per launch"
		);
		Ok(())
	}
}
