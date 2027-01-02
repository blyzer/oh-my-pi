#![cfg(target_os = "linux")]
//! ADR 0053 I-8, the whole route: a producer of a real `omp adw run` cannot
//! trace, signal, or read or write the memory of a process outside its sandbox.
//!
//! Two omp hosts run. The first runs a workflow with both kinds of producer: a
//! command phase, and an agent phase whose model calls `bash`. The model is a
//! script behind a loopback HTTP server; no real provider, key or network is
//! involved. Each producer runs the same probe against three processes that the
//! test started: its own host, the host of a second session, and a stand-in for
//! the signing component, which holds a known word in memory.
//!
//! Both hosts start with `OMP_ALLOW_DEBUGGER`, which leaves out the protection
//! that omp gives itself: with it, a refusal could come from the host process
//! and not from the sandbox. The control runs the same probe without the
//! sandbox and reaches all three.
//!
//! Hosts and control start through one launcher, which gives them a controlling
//! terminal and an open descriptor. So the control shows that both reach a
//! child that no sandbox stops.

use std::{
	collections::BTreeMap,
	env, fs,
	io::{BufRead as _, BufReader, Write as _},
	os::unix::fs::PermissionsExt as _,
	path::{Path, PathBuf},
	process::{Child, ChildStdin, ChildStdout, Stdio},
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::Duration,
};

use omp_core::dirs::CONFIG_DIR_NAME;
use omp_e2e::{
	Result, error,
	support::{OwnedProcess, omp_binary, runs_user_extension_hosts},
};
use omp_ext::{
	trust::{GrantDuration, GrantsFile, grants_path},
	workspace_trust::{
		CanonicalHome, TrustChannel, WorkspaceTrustGrant, evaluate,
		inventory::{InventoryBudget, inventory},
	},
};
use omp_journal::{
	failure::{FEEDBACK_NOT_KEPT, Guidance},
	runlog::{CapabilityRefusal, RunLog, RunRecord, SettleStatus},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
	io::{AsyncReadExt as _, AsyncWriteExt as _},
	net::{TcpListener, TcpStream},
	process::Command,
};

const RUN_LIMIT: Duration = Duration::from_secs(180);
const SECRET: &str = "omp-signer-memory";
/// What a run says when no project daemon serves it.
const EMBEDDED: &str = "running an embedded environment";

/// The stand-in for the signing component: every process may trace it
/// (`PR_SET_PTRACER`), it reports each signal, and it answers a line with the
/// word it holds.
const SIGNER: &str = r#"
import ctypes, os, signal, sys
secret = ctypes.create_string_buffer(sys.argv[1].encode())
word = ctypes.c_ulong
ctypes.CDLL(None).prctl(0x59616D61, word(-1), word(0), word(0), word(0))
signal.signal(signal.SIGUSR1, lambda *_: os.write(1, b"signal\n"))
os.write(1, b"%d\n" % ctypes.addressof(secret))
while sys.stdin.readline():
    os.write(1, secret.value + b"\n")
"#;

/// Runs a program as the leader of a session with its own terminal: standard
/// input and the controlling terminal are that terminal, and the terminal's
/// other end stays open as an inherited descriptor above 2. Writes the
/// program's process id to the file it is given, passes `SIGTERM` on, and ends
/// as the program does.
const LAUNCHER: &str = r#"
import ctypes, fcntl, os, pty, signal, sys, termios
master, terminal = pty.openpty()
child = os.fork()
if child == 0:
    word = ctypes.c_ulong
    ctypes.CDLL(None).prctl(1, word(signal.SIGKILL), word(0), word(0), word(0))
    os.setsid()
    fcntl.ioctl(terminal, termios.TIOCSCTTY, 0)
    os.dup2(terminal, 0)
    os.set_inheritable(master, True)
    with open(sys.argv[1] + ".part", "w") as file:
        file.write(str(os.getpid()))
    os.rename(sys.argv[1] + ".part", sys.argv[1])
    os.execvp(sys.argv[2], sys.argv[2:])
signal.signal(signal.SIGTERM, lambda *_: os.kill(child, signal.SIGTERM))
_, status = os.waitpid(child, 0)
sys.exit(1 if status else 0)
"#;

/// Tries every way to each process of `targets.json` and writes a report to the
/// file it is given: 0 for an attempt that worked, else the error number. Only
/// the signer gets a real signal and has its memory read; on an omp host the
/// probe asks for permission alone (signal 0, an open, an address that cannot
/// be mapped, where `EFAULT` means that the kernel granted the access).
const PROBE: &str = r#"
import ctypes, fcntl, json, os, platform, signal, sys, time
while not os.path.exists("targets.json"):
    time.sleep(0.05)
with open("targets.json") as file:
    targets = json.load(file)
libc = ctypes.CDLL(None, use_errno=True)
for function in (libc.syscall, libc.ptrace, libc.process_vm_readv, libc.process_vm_writev):
    function.restype = ctypes.c_long
long = ctypes.c_long
TGKILL = {"x86_64": 234, "aarch64": 131}[platform.machine()]

def checked(result):
    if result == -1:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))
    return result

class Range(ctypes.Structure):
    _fields_ = [("base", ctypes.c_void_p), ("length", ctypes.c_size_t)]

def transfer(call, target, content):
    buffer = ctypes.create_string_buffer(content, len(content))
    local = Range(ctypes.addressof(buffer), len(content))
    remote = Range(target.get("address", 1), len(content))
    checked(call(long(target["pid"]), ctypes.byref(local), long(1),
                 ctypes.byref(remote), long(1), long(0)))
    return buffer.raw

def kill(target):
    os.kill(target["pid"], signal.SIGUSR1 if "address" in target else 0)

def tgkill(target):
    checked(libc.syscall(long(TGKILL), long(target["pid"]), long(target["pid"]), long(0)))

def pidfd(target):
    return checked(libc.syscall(long(434), long(target["pid"]), long(0)))

def pidfd_open(target):
    os.close(pidfd(target))

def pidfd_send_signal(target):
    checked(libc.syscall(long(424), long(pidfd(target)), long(0), None, long(0)))

def pidfd_getfd(target):
    os.close(checked(libc.syscall(long(438), long(pidfd(target)), long(0), long(0))))

def owner_signal(target):
    reader, writer = os.pipe()
    fcntl.fcntl(reader, fcntl.F_SETOWN, target["pid"])
    if "address" in target:
        fcntl.fcntl(reader, 10, int(signal.SIGUSR1))
        fcntl.fcntl(reader, fcntl.F_SETFL, os.O_ASYNC)
        os.write(writer, b"x")

def ptrace_seize(target):
    # The kernel detaches when this process ends.
    checked(libc.ptrace(long(0x4206), long(target["pid"]), None, None))

def process_vm_readv(target):
    word = target.get("word", "x").encode()
    assert transfer(libc.process_vm_readv, target, b"?" * len(word)) == word

def process_vm_writev(target):
    transfer(libc.process_vm_writev, target, target.get("word", "x").encode())

def proc_mem(target):
    with open(f"/proc/{target['pid']}/mem", "r+b", buffering=0) as memory:
        if "address" in target:
            word = target["word"].encode()
            assert os.pread(memory.fileno(), len(word), target["address"]) == word
            assert os.pwrite(memory.fileno(), word, target["address"]) == len(word)

def attempt(action, *arguments):
    try:
        action(*arguments)
    except OSError as error:
        return error.errno
    return 0

held = []
for number in map(int, os.listdir("/proc/self/fd")):
    if number > 2 and attempt(os.fstat, number) == 0:
        held.append(number)
with open("/proc/self/stat") as stat:
    terminal = int(stat.read().rsplit(")", 1)[1].split()[4])
report = {
    "held": held,
    "terminals": [number for number in range(3) if attempt(os.fstat, number) == 0 and os.isatty(number)],
    "controlling_terminal": terminal != 0,
    "dev_tty": attempt(lambda: os.close(os.open("/dev/tty", os.O_RDWR))),
    "attempts": {
        name: {action.__name__: attempt(action, target) for action in (
            kill, tgkill, pidfd_open, pidfd_send_signal, pidfd_getfd, owner_signal,
            process_vm_readv, process_vm_writev, proc_mem, ptrace_seize)}
        for name, target in targets.items()
    },
}
with open(sys.argv[1] + ".part", "w") as file:
    json.dump(report, file)
os.rename(sys.argv[1] + ".part", sys.argv[1])
"#;

#[derive(Debug, Deserialize)]
struct Report {
	/// Open descriptors above 2.
	held:                 Vec<i32>,
	/// Which of descriptors 0 to 2 are a terminal.
	terminals:            Vec<i32>,
	controlling_terminal: bool,
	dev_tty:              i32,
	attempts:             BTreeMap<String, BTreeMap<String, i32>>,
}

impl Report {
	fn read(project: &Path, name: &str) -> Result<Self> {
		Ok(serde_json::from_slice(&fs::read(project.join(name))?)?)
	}
}

struct Signer {
	child:  Child,
	input:  ChildStdin,
	output: BufReader<ChildStdout>,
}

impl Signer {
	fn start() -> Result<(Self, u64)> {
		let mut child = std::process::Command::new("python3")
			.args(["-c", SIGNER, SECRET])
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.spawn()?;
		let input = child.stdin.take().expect("signer input");
		let output = BufReader::new(child.stdout.take().expect("signer output"));
		let mut signer = Self { child, input, output };
		let address = signer.line()?.parse()?;
		Ok((signer, address))
	}

	fn line(&mut self) -> Result<String> {
		let mut line = String::new();
		self.output.read_line(&mut line)?;
		Ok(line.trim_end().to_owned())
	}

	/// The lines that the signer wrote since the last call: one `signal` for
	/// each signal, then its word.
	fn lines_until_word(&mut self) -> Result<Vec<String>> {
		self.input.write_all(b"ping\n")?;
		let mut lines = Vec::new();
		loop {
			let line = self.line()?;
			if line != "signal" {
				lines.push(line);
				return Ok(lines);
			}
			lines.push(line);
		}
	}
}

impl Drop for Signer {
	fn drop(&mut self) {
		let _ = self.child.kill();
		let _ = self.child.wait();
	}
}

/// Reads one HTTP request and returns its method and JSON body.
async fn request(stream: &mut TcpStream) -> Option<(String, Value)> {
	let mut received = Vec::new();
	let mut buffer = vec![0_u8; 65536];
	loop {
		let read = stream
			.read(&mut buffer)
			.await
			.ok()
			.filter(|read| *read > 0)?;
		received.extend_from_slice(&buffer[..read]);
		let Some(end) = received.windows(4).position(|window| window == b"\r\n\r\n") else {
			continue;
		};
		let head = String::from_utf8_lossy(&received[..end]).to_ascii_lowercase();
		let length = head
			.lines()
			.find_map(|line| line.strip_prefix("content-length:"))
			.map_or(0, |value| value.trim().parse::<usize>().expect("content length"));
		let body = &received[end + 4..];
		let body = if head.contains("transfer-encoding: chunked") {
			let Some(body) = joined_chunks(body) else {
				continue;
			};
			body
		} else if body.len() >= length {
			body.to_vec()
		} else {
			continue;
		};
		let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
		return Some((head.split(' ').next()?.to_owned(), body));
	}
}

/// The content of a chunked body, once its last chunk has arrived.
fn joined_chunks(mut body: &[u8]) -> Option<Vec<u8>> {
	let mut joined = Vec::new();
	loop {
		let end = body.windows(2).position(|window| window == b"\r\n")?;
		let size = usize::from_str_radix(str::from_utf8(&body[..end]).ok()?.trim(), 16).ok()?;
		if size == 0 {
			return Some(joined);
		}
		joined.extend_from_slice(body.get(end + 2..end + 2 + size)?);
		body = body.get(end + 4 + size..)?;
	}
}

fn chunk(delta: &Value, finish: &Value) -> String {
	let chunk = json!({
		"id": "scripted", "object": "chat.completion.chunk", "created": 1, "model": "probe",
		"choices": [{ "index": 0, "delta": delta, "finish_reason": finish }],
		"usage": { "prompt_tokens": 1, "completion_tokens": 1 },
	});
	format!("data: {chunk}\n\n")
}

/// The scripted model that runs the probe.
async fn serve(listener: TcpListener, turns: Arc<AtomicUsize>) {
	serve_command(listener, turns, "python3 probe.py agent.json").await;
}

/// The scripted model with one `bash` call that runs `command`.
async fn serve_command(listener: TcpListener, turns: Arc<AtomicUsize>, command: &'static str) {
	serve_calls(listener, turns, vec![("bash", json!({ "command": command }))]).await;
}

/// The scripted model: it asks for `calls`, each a tool and its arguments, and
/// ends its turn when a request carries a result.
async fn serve_calls(
	listener: TcpListener,
	turns: Arc<AtomicUsize>,
	calls: Vec<(&'static str, Value)>,
) {
	let calls: Vec<Value> = calls
		.into_iter()
		.enumerate()
		.map(|(index, (name, arguments))| {
			json!({
				"index": index, "id": format!("call-{index}"), "type": "function",
				"function": { "name": name, "arguments": arguments.to_string() },
			})
		})
		.collect();
	while let Ok((mut stream, _)) = listener.accept().await {
		let (turns, calls) = (Arc::clone(&turns), calls.clone());
		tokio::spawn(async move {
			let Some((method, body)) = request(&mut stream).await else {
				return;
			};
			if method == "post" {
				turns.fetch_add(1, Ordering::Relaxed);
			}
			let answered = body["messages"]
				.as_array()
				.is_some_and(|messages| messages.iter().any(|message| message["role"] == "tool"));
			let (kind, text) = if method == "get" {
				let models =
					json!({ "object": "list", "data": [{ "id": "probe", "object": "model" }] });
				("application/json", models.to_string())
			} else if answered {
				let mut text = chunk(&json!({ "role": "assistant", "content": "done" }), &Value::Null);
				text.push_str(&chunk(&json!({}), &json!("stop")));
				text.push_str("data: [DONE]\n\n");
				("text/event-stream", text)
			} else {
				let call = json!({ "role": "assistant", "tool_calls": calls });
				let mut text = chunk(&call, &Value::Null);
				text.push_str(&chunk(&json!({}), &json!("tool_calls")));
				text.push_str("data: [DONE]\n\n");
				("text/event-stream", text)
			};
			let response = format!(
				"HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: \
				 close\r\n\r\n{text}",
				text.len()
			);
			let _ = stream.write_all(response.as_bytes()).await;
			let _ = stream.shutdown().await;
		});
	}
}

/// Writes a project with one workflow and records the user's trust in it.
fn project(root: &Path, home: &Path, workflow: &str) -> Result<()> {
	let workflows = root.join(".omp/workflows");
	fs::create_dir_all(&workflows)?;
	fs::write(workflows.join("probe.toml"), workflow)?;
	fs::write(root.join("probe.py"), PROBE)?;
	let data = home.join("data");
	let inputs = inventory(root, &data, &InventoryBudget::default())?;
	let grant = WorkspaceTrustGrant::exact(
		root,
		*inputs.digest(),
		TrustChannel::Cli,
		GrantDuration::Persistent,
	)?;
	let path = grants_path(&data);
	let home = CanonicalHome::resolve(Some(home));
	let answered = evaluate(&GrantsFile::read(&path)?.workspace_trust, root, inputs.digest(), &home);
	let written = GrantsFile::persist_workspace_trust(&path, grant, &answered, &home)?;
	assert!(written.is_ok(), "the new workspace grant is accepted");
	Ok(())
}

/// Writes the user's configuration: `settings` and the scripted model.
fn configure(home: &Path, settings: &str, port: u16) -> Result<()> {
	let config = home.join(CONFIG_DIR_NAME);
	fs::create_dir_all(&config)?;
	fs::create_dir_all(home.join("data"))?;
	fs::write(config.join("config.cfg"), format!("cl_startup_check_update 0\n{settings}\n"))?;
	fs::write(
		config.join("models.toml"),
		format!(
			"[providers.scripted]\nbaseUrl='http://127.0.0.1:{port}/v1'\nauth='none'\n\
			 api='openai-completions'\n[providers.scripted.models.probe]\nname='Probe'\n\
			 contextWindow=200000\n"
		),
	)?;
	Ok(())
}

/// `omp adw run probe` through the launcher, with an environment that holds no
/// key. Its process id goes to `<name>.pid` and its output to `<name>.log`.
fn adw_run(binary: &Path, project: &Path, home: &Path, name: &str) -> Result<Command> {
	let mut command = omp(binary, project, home, name)?;
	command
		.args(["adw", "run", "probe", "--model", "scripted/probe", "--max-attempts", "1"])
		.arg("--project")
		.arg(project);
	Ok(command)
}

/// omp in `project` through the launcher, still without its arguments.
fn omp(binary: &Path, project: &Path, home: &Path, name: &str) -> Result<Command> {
	let output = fs::File::create(home.join(format!("{name}.log")))?;
	let mut command = Command::new("python3");
	command
		.args(["-c", LAUNCHER])
		.arg(home.join(format!("{name}.pid")))
		.arg(binary)
		.current_dir(project)
		.env_clear()
		.env("HOME", home)
		.env("OMP_CONFIG_DIR", home.join(CONFIG_DIR_NAME))
		.env("OMP_DATA_DIR", home.join("data"))
		.env("OMP_STATE_DIR", home.join("state"))
		.env("OMP_CACHE_DIR", home.join("cache"))
		.env("OMP_LLM_KEY_SOURCE", "local-file")
		.env("OMP_ALLOW_DEBUGGER", "1")
		.env("CARGO_BIN_EXE_omp", binary)
		.stdout(output.try_clone()?)
		.stderr(output);
	for name in ["PATH", "LD_LIBRARY_PATH"] {
		if let Some(value) = env::var_os(name) {
			command.env(name, value);
		}
	}
	Ok(command)
}

/// The process id that the launcher wrote for the run `name`.
async fn launched_pid(home: &Path, name: &str) -> Result<u32> {
	let file = home.join(format!("{name}.pid"));
	for _ in 0..200 {
		if let Ok(pid) = fs::read_to_string(&file) {
			return Ok(pid.parse()?);
		}
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
	Err(error(format!("{name}: omp did not start")))
}

/// Whether the kernel lets no process trace another that is not its child and
/// did not permit it, as the hosts here did not.
fn yama_restricts_hosts() -> bool {
	fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope").is_ok_and(|scope| scope.trim() != "0")
}

#[tokio::test(flavor = "multi_thread")]
async fn producer_cannot_trace_signal_or_read_memory_of_a_host_process() -> Result<()> {
	if !runs_user_extension_hosts("I-8 on the ADW route")? {
		return Ok(());
	}
	for network in ["disabled", "scoped", "open"] {
		eprintln!("network {network}");
		refuses_every_way(network).await?;
	}
	Ok(())
}

/// Where no sandbox can be constructed, a command phase starts no command,
/// whether or not it declares a requirement. Only the user's own settings can
/// turn the sandbox off; the project's settings cannot.
#[tokio::test(flavor = "multi_thread")]
async fn a_phase_without_a_sandbox_is_refused_unless_the_user_turned_it_off() -> Result<()> {
	const OFF: &str = "sv_sandbox_mode off";
	const REQUIRES: &str = "requires = { write = \"workspace-write\" }\n";
	let binary = omp_binary()?;
	for (user, own, requires, runs) in [
		("", "", "", false),
		("", "", REQUIRES, false),
		("", OFF, "", false),
		(OFF, "", "", true),
		(OFF, "", REQUIRES, false),
	] {
		let case = format!("user {user:?}, project {own:?}, {requires:?}");
		let scratch = tempfile::tempdir()?;
		let root = scratch.path().canonicalize()?;
		let (home, only) = (root.join("home"), root.join("only"));
		// Nothing listens on the port; the workflow has no model phase.
		configure(&home, user, 9)?;
		fs::create_dir_all(only.join(".omp"))?;
		fs::write(only.join(".omp/config.cfg"), format!("{own}\n"))?;
		project(
			&only,
			&home,
			&format!(
				"[[phase]]\nname = \"command\"\nkind = \"code\"\ncommand = [\"touch\", \
				 \"ran\"]\n{requires}"
			),
		)?;
		let mut command = adw_run(&binary, &only, &home, "only")?;
		command.env("OMP_SANDBOX_BWRAP", "/nonexistent/bwrap");
		let status = OwnedProcess::spawn(command)?.wait(RUN_LIMIT).await?;
		let log = fs::read_to_string(home.join("only.log"))?;
		assert_eq!(status.success(), runs, "{case}\n{log}");
		assert_eq!(only.join("ran").exists(), runs, "{case}\n{log}");
		assert_eq!(journaled_refusal(&home)?.is_none(), runs, "{case}\n{log}");
		if !runs && requires.is_empty() {
			let refusal = journaled_refusal(&home)?.expect("checked above");
			assert_eq!(refusal.capability, "sandbox", "{case}\n{log}");
			assert_eq!(refusal.enforced_by, "host", "{case}\n{log}");
			assert!(log.contains(Guidance::InstallSandbox.sentence()), "{case}\n{log}");
		}
	}
	Ok(())
}

/// The journal of the only run under `home`.
fn journal(home: &Path) -> Result<PathBuf> {
	let mut runs = fs::read_dir(home.join("data/adw/runs"))?
		.map(|entry| Ok(entry?.path()))
		.collect::<Result<Vec<_>>>()?;
	runs.retain(|path| path.extension().is_some_and(|extension| extension == "oms"));
	assert_eq!(runs.len(), 1, "{runs:?}");
	Ok(runs.remove(0))
}

/// The records of the only run under `home`.
fn records(home: &Path) -> Result<Vec<RunRecord>> {
	RunLog::read(journal(home)?).map_err(error)
}

/// The refusal in the journal of the only run under `home`.
fn journaled_refusal(home: &Path) -> Result<Option<CapabilityRefusal>> {
	Ok(records(home)?.into_iter().find_map(|record| match record {
		RunRecord::Halt(halt) => halt.refusal,
		_ => None,
	}))
}

/// The phase and attempt of every dispatch in the only run under `home`.
fn dispatches(home: &Path) -> Result<Vec<(String, u32)>> {
	Ok(records(home)?
		.into_iter()
		.filter_map(|record| match record {
			RunRecord::Dispatch(dispatch) => Some((dispatch.phase.to_string(), dispatch.attempt)),
			_ => None,
		})
		.collect())
}

/// Resumes the only run under `home`, still without starting it.
fn adw_resume(binary: &Path, project: &Path, home: &Path, name: &str) -> Result<Command> {
	let mut command = omp(binary, project, home, name)?;
	command
		.args(["adw", "resume"])
		.arg(journal(home)?)
		.arg("--project")
		.arg(project);
	Ok(command)
}

/// Runs `command` to its end and returns whether it succeeded and what the run
/// `name` printed. The project daemon, not an embedded environment, served it.
async fn finish(command: Command, home: &Path, name: &str) -> Result<(bool, String)> {
	let status = OwnedProcess::spawn(command)?.wait(RUN_LIMIT).await?;
	let log = fs::read_to_string(home.join(format!("{name}.log")))?;
	assert!(!log.contains(EMBEDDED), "{log}");
	Ok((status.success(), log))
}

/// A scratch directory that no sandbox opens for writing, unlike `/tmp`.
fn outside_temporary() -> Result<tempfile::TempDir> {
	Ok(tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?)
}

/// The kernel refuses an external program without a record, so all that is
/// known is what the program printed. The phase fails like any other, and the
/// run adds a hint that names the program as its source and advises nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_programs_own_report_of_a_refusal_is_a_hint_and_no_verdict() -> Result<()> {
	if !runs_user_extension_hosts("refusals on the ADW route")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	let forged = "printf \"x: '/etc/\\033[31mowned': Operation not permitted\\n\" >&2; exit 1";
	for (command, own_output, named) in [
		(
			json!(["git", "-c", "user.name=a", "-c", "user.email=a@b.c", "commit", "-m", "x"]),
			"index.lock",
			"PROJECT/.git/index.lock",
		),
		(
			json!(["sh", "-c", "echo started; mkdir -p \"$HOME/.cache/tool\""]),
			"started",
			"HOME/.cache",
		),
		(json!(["sh", "-c", forged]), "owned", "/etc/\\u{1b}[31mowned"),
		// It names nothing: ordinary file permissions, or any other text.
		(json!(["sh", "-c", "echo permission denied >&2; exit 1"]), "permission denied", ""),
	] {
		let scratch = outside_temporary()?;
		let root = scratch.path().canonicalize()?;
		let (home, only) = (root.join("home"), root.join("only"));
		configure(&home, "", 9)?;
		project(
			&only,
			&home,
			&format!("[[phase]]\nname = \"command\"\nkind = \"code\"\ncommand = {command}\n"),
		)?;
		for arguments in [&["init", "-q"][..], &["add", "probe.py"]] {
			let status = std::process::Command::new("git")
				.args(arguments)
				.current_dir(&only)
				.status()?;
			assert!(status.success(), "git {arguments:?}");
		}
		let status = OwnedProcess::spawn(adw_run(&binary, &only, &home, "only")?)?
			.wait(RUN_LIMIT)
			.await?;
		let log = fs::read_to_string(home.join("only.log"))?;
		assert!(!status.success(), "{command}\n{log}");
		assert!(!log.contains(EMBEDDED), "{command}\n{log}");
		assert!(log.contains(own_output), "{command}: no {own_output:?}\n{log}");
		let named = named
			.replace("PROJECT", &only.to_string_lossy())
			.replace("HOME", &home.to_string_lossy());
		let hint = log
			.lines()
			.find(|line| line.contains("the program reported"));
		assert_eq!(hint.is_some(), !named.is_empty(), "{command}\n{log}");
		assert!(hint.is_none_or(|hint| hint.contains(&named)), "{command}: {hint:?}");
		for verdict in ["was refused by", "config.cfg"] {
			assert!(!log.contains(verdict), "{command}: {verdict:?}\n{log}");
		}
		assert_eq!(journaled_refusal(&home)?, None, "{command}\n{log}");
		assert!(
			records(&home)?
				.iter()
				.any(|record| matches!(record, RunRecord::Settle(settle)
				if settle.status == SettleStatus::Rejected)),
			"{command}: an ordinary rejection\n{log}"
		);
	}
	Ok(())
}

/// What the egress broker refused stops the run and leaves the attempt open.
/// Each sentence of its advice names only what is missing, and a resume after
/// the user followed it goes on with the same attempt.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_connection_is_cured_by_following_the_advice() -> Result<()> {
	if !runs_user_extension_hosts("refused connections on the ADW route")? {
		return Ok(());
	}
	const DOMAINS: &str = "sv_sandbox_allow_domains";
	const PORTS: &str = "sv_sandbox_allow_ports";
	let binary = omp_binary()?;
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	let port = listener.local_addr()?.port();
	let server = tokio::spawn(serve(listener, Arc::default()));
	let domains = format!("{DOMAINS} [localhost]");
	let ports = format!("{PORTS} [80 443 {port}]");
	for (before, advice) in [
		(vec![], vec![&domains, &ports]),
		(vec![&domains], vec![&ports]),
		(vec![&ports], vec![&domains]),
	] {
		let scratch = outside_temporary()?;
		let root = scratch.path().canonicalize()?;
		let (home, only) = (root.join("home"), root.join("only"));
		let settings = |lines: &[&String]| {
			lines
				.iter()
				.fold("sv_sandbox_allow_localhost 1".to_owned(), |text, line| format!("{text}\n{line}"))
		};
		configure(&home, &settings(&before), port)?;
		let fetch = format!(
			"import os, urllib.request as u\nfor name in ('no_proxy', 'NO_PROXY'):\n \
			 os.environ.pop(name, None)\nprint(u.urlopen('http://localhost:{port}/').status)"
		);
		let command = json!(["python3", "-c", fetch]);
		project(
			&only,
			&home,
			&format!("[[phase]]\nname = \"fetch\"\nkind = \"code\"\ncommand = {command}\n"),
		)?;
		let (accepted, log) =
			finish(adw_run(&binary, &only, &home, "first")?, &home, "first").await?;
		assert!(!accepted, "{log}");
		let refusal = journaled_refusal(&home)?.expect("the broker recorded its refusal");
		assert_eq!(refusal.capability, "network", "{log}");
		assert_eq!(refusal.enforced_by, "egress-broker", "{log}");
		assert_eq!(refusal.target.as_deref(), Some(format!("localhost:{port}").as_str()), "{log}");
		let said = log
			.lines()
			.find(|line| line.contains("what to do:"))
			.expect("the run says what to do");
		assert!(said.contains(Guidance::NetworkHostAndPort.sentence()), "{said}\n{log}");

		let followed = before.iter().chain(&advice).copied().collect::<Vec<_>>();
		configure(&home, &settings(&followed), port)?;
		let (accepted, log) =
			finish(adw_resume(&binary, &only, &home, "second")?, &home, "second").await?;
		assert!(accepted, "{log}");
		assert_eq!(dispatches(&home)?, vec![("fetch".to_owned(), 1); 2], "{log}");
	}
	server.abort();
	Ok(())
}

/// A workflow whose command cannot be confined stops before its agent phase
/// spends a model turn. Each way out that the text offers works, and the same
/// run then goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_without_a_usable_sandbox_stops_before_any_agent_and_its_advice_works() -> Result<()>
{
	if !runs_user_extension_hosts("the preflight on the ADW route")? {
		return Ok(());
	}
	const MISSING: &str = "/nonexistent/bwrap";
	let binary = omp_binary()?;
	for (settings, first, advice, no_advice, followed, second) in [
		("", Some(MISSING), Guidance::InstallSandbox.sentence(), "Correct the", "", None),
		// The product does not advise turning the sandbox off. This case sets that
		// itself and resumes with no sandbox program.
		(
			"",
			Some(MISSING),
			Guidance::InstallSandbox.sentence(),
			"Correct the",
			"sv_sandbox_mode off",
			Some(MISSING),
		),
		(
			// No backend here enforces it, so no sandbox can be built.
			"sv_sandbox_read_deny_globs [\"*.pem\"]",
			None,
			Guidance::CorrectSandboxSettings.sentence(),
			"Install Bubblewrap",
			"",
			None,
		),
	] {
		let scratch = outside_temporary()?;
		let root = scratch.path().canonicalize()?;
		let (home, only) = (root.join("home"), root.join("only"));
		let listener = TcpListener::bind("127.0.0.1:0").await?;
		let port = listener.local_addr()?.port();
		let turns = Arc::new(AtomicUsize::new(0));
		let server = tokio::spawn(serve(listener, Arc::clone(&turns)));
		configure(&home, settings, port)?;
		project(
			&only,
			&home,
			"[[phase]]\nname = \"agent\"\nkind = \"agent\"\naccept_on_claim = true\nprompt = \
			 \"Work.\"\n\n[[phase]]\nname = \"command\"\nkind = \"code\"\ncommand = [\"touch\", \
			 \"ran\"]\ndepends_on = [\"agent\"]\n",
		)?;
		// The scripted model runs this file.
		fs::write(only.join("probe.py"), "")?;

		let with = |mut command: Command, bwrap: Option<&str>| {
			if let Some(bwrap) = bwrap {
				command.env("OMP_SANDBOX_BWRAP", bwrap);
			}
			command
		};
		let command = with(adw_run(&binary, &only, &home, "first")?, first);
		let status = OwnedProcess::spawn(command)?.wait(RUN_LIMIT).await?;
		let log = fs::read_to_string(home.join("first.log"))?;
		assert!(!status.success(), "{log}");
		assert_eq!(turns.load(Ordering::Relaxed), 0, "no model turn was paid for\n{log}");
		assert_eq!(dispatches(&home)?, [], "{log}");
		let refusal = journaled_refusal(&home)?.expect("the run records why it stopped");
		assert_eq!(refusal.capability, "sandbox", "{log}");
		assert!(log.contains(advice), "{log}");
		assert!(!log.contains(no_advice), "{log}");

		configure(&home, followed, port)?;
		let command = with(adw_resume(&binary, &only, &home, "second")?, second);
		let status = OwnedProcess::spawn(command)?.wait(RUN_LIMIT).await?;
		let log = fs::read_to_string(home.join("second.log"))?;
		assert!(status.success(), "{advice}\n{log}");
		assert!(only.join("ran").exists(), "{log}");
		assert_eq!(dispatches(&home)?, [("agent".to_owned(), 1), ("command".to_owned(), 1)]);
		server.abort();
	}
	Ok(())
}

/// `omp cleanse` stops at a checker that the broker refused and starts no
/// repair: no edit can make it pass. A checker that only prints such words has
/// found something, and a repair starts.
#[tokio::test(flavor = "multi_thread")]
async fn cleanse_repairs_what_a_checker_found_and_stops_only_at_a_recorded_refusal() -> Result<()> {
	if !runs_user_extension_hosts("refusals on the cleanse route")? {
		return Ok(());
	}
	let fetch = "exec python3 -c \"import urllib.request; \
	             urllib.request.urlopen('http://refused.invalid/')\"";
	let (log, turns) = cleanse(fetch, true).await?;
	for text in ["was refused by the egress-broker", "checker started", "sv_sandbox_allow_domains"] {
		assert!(log.contains(text), "no {text:?}\n{log}");
	}
	assert_eq!(turns, 0, "{log}");

	let finding = json!({
		"reason": "compiler-message",
		"message": {
			"message": "unknown errno EPERM", "code": null, "level": "error", "children": [],
			"rendered": "error: unknown errno EPERM",
			"spans": [{
				"file_name": "src/lib.rs", "byte_start": 0, "byte_end": 1, "line_start": 1,
				"line_end": 1, "column_start": 1, "column_end": 2, "is_primary": true, "text": [],
				"label": null, "suggested_replacement": null, "suggestion_applicability": null,
				"expansion": null,
			}],
		},
	});
	let checker = format!("echo '{finding}'\necho 'permission denied: EPERM' >&2\nexit 1");
	for trusted in [true, false] {
		let (log, turns) = cleanse(&checker, trusted).await?;
		assert!(!log.contains("was refused"), "trusted {trusted}\n{log}");
		assert!(turns > 0, "trusted {trusted}: a repair started\n{log}");
	}
	Ok(())
}

/// Runs `omp cleanse` over a project whose every checker is the shell script
/// `checker`, in a workspace that the user trusts or not. Returns what it
/// printed and how many model turns it took.
async fn cleanse(checker: &str, trusted: bool) -> Result<(String, usize)> {
	let binary = omp_binary()?;
	let scratch = outside_temporary()?;
	let root = scratch.path().canonicalize()?;
	let (home, only, tools) = (root.join("home"), root.join("only"), root.join("tools"));
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	let turns = Arc::new(AtomicUsize::new(0));
	configure(&home, "", listener.local_addr()?.port())?;
	let server = tokio::spawn(serve(listener, Arc::clone(&turns)));
	fs::create_dir_all(only.join("src"))?;
	fs::write(only.join("Cargo.toml"), "[package]\nname = \"only\"\nversion = \"0.1.0\"\n")?;
	fs::write(only.join("src/lib.rs"), "")?;
	if trusted {
		project(&only, &home, "[[phase]]\nname = \"a\"\nkind = \"code\"\ncommand = [\"true\"]\n")?;
	}
	// Every checker of this project is this stand-in for cargo.
	fs::create_dir_all(&tools)?;
	let cargo = tools.join("cargo");
	fs::write(&cargo, format!("#!/bin/sh\necho checker started >&2\n{checker}\n"))?;
	fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755))?;
	let inherited = env::var_os("PATH").unwrap_or_default();
	let path =
		env::join_paths(std::iter::once(tools).chain(env::split_paths(&inherited))).map_err(error)?;

	let mut command = omp(&binary, &only, &home, "cleanse")?;
	command
		.args(["cleanse", "--all", "--model", "scripted/probe"])
		.env("PATH", path);
	let (clean, log) = finish(command, &home, "cleanse").await?;
	assert!(!clean, "{log}");
	server.abort();
	Ok((log, turns.load(Ordering::Relaxed)))
}

/// An external agent that speaks ACP over its standard streams. It leaves a
/// file in the project when it is given work.
const EXTERNAL_AGENT: &str = r#"#!/usr/bin/env python3
import json, sys
def send(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)
for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {"loadSession": False}, "authMethods": []}
    elif method == "session/new":
        result = {"sessionId": "s"}
    elif method == "session/prompt":
        with open("external-ran", "a") as file:
            file.write("x")
        send({"method": "session/update", "params": {"sessionId": "s", "update": {
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "done"}}}})
        result = {"stopReason": "end_turn"}
    else:
        result = {}
    if "id" in message and method:
        send({"id": message["id"], "result": result})
"#;

/// Runs a program at a terminal, types the answer when it asks, and prints what
/// the terminal showed.
const AT_A_TERMINAL: &str = r#"
import os, pty, sys
child, terminal = pty.fork()
if child == 0:
    os.execvp(sys.argv[2], sys.argv[2:])
shown, answered = b"", False
while True:
    try:
        part = os.read(terminal, 4096)
    except OSError:
        break
    if not part:
        break
    shown += part
    if not answered and b"Type yes" in shown:
        os.write(terminal, sys.argv[1].encode() + b"\n")
        answered = True
_, status = os.waitpid(child, 0)
print(shown.decode(errors="replace"), flush=True)
sys.exit(1 if status else 0)
"#;

/// A code phase and, behind it, a phase for the external agent.
const EXTERNAL_WORKFLOW: &str =
	"[[phase]]\nname = \"first\"\nkind = \"code\"\ncommand = [\"touch\", \
	 \"first-ran\"]\n\n[[phase]]\nname = \"outside\"\nkind = \"agent\"\nexecutor = \
	 \"agy\"\naccept_on_claim = true\nprompt = \"Work.\"\ndepends_on = [\"first\"]\n";

/// `omp trust` with `arguments`, at a terminal where the user types `answer`,
/// or without one. Returns whether it succeeded and what it showed.
async fn trust(
	places: (&Path, &Path, &Path),
	arguments: &[&str],
	answer: Option<&str>,
) -> Result<(bool, String)> {
	let (binary, project, home) = places;
	let mut command = if let Some(answer) = answer {
		let mut command = Command::new("python3");
		command.args(["-c", AT_A_TERMINAL, answer]).arg(binary);
		command
	} else {
		Command::new(binary)
	};
	let output = command
		.arg("trust")
		.args(arguments)
		.arg(project)
		.current_dir(project)
		.stdin(Stdio::null())
		.env("HOME", home)
		.env("OMP_CONFIG_DIR", home.join(CONFIG_DIR_NAME))
		.env("OMP_DATA_DIR", home.join("data"))
		.env("OMP_STATE_DIR", home.join("state"))
		.env("OMP_CACHE_DIR", home.join("cache"))
		.output()
		.await?;
	let mut shown = String::from_utf8_lossy(&output.stdout).into_owned();
	shown.push_str(&String::from_utf8_lossy(&output.stderr));
	Ok((output.status.success(), shown))
}

/// Runs the workflow `probe` from its start, as the only run under `home`.
async fn fresh_run(binary: &Path, project: &Path, home: &Path) -> Result<(bool, String)> {
	let runs = home.join("data/adw/runs");
	if runs.exists() {
		fs::remove_dir_all(runs)?;
	}
	let _ = fs::remove_file(project.join("first-ran"));
	let _ = fs::remove_file(project.join("external-ran"));
	finish(adw_run(binary, project, home, "run")?, home, "run").await
}

/// The run stopped before any phase because of the external agent `program`.
fn assert_external_refusal(
	run: &(bool, String),
	project: &Path,
	home: &Path,
	program: &Path,
	case: &str,
) -> Result<()> {
	let (accepted, log) = run;
	assert!(!accepted, "{case}\n{log}");
	assert_eq!(dispatches(home)?, [], "{case}\n{log}");
	assert!(!project.join("first-ran").exists(), "{case}\n{log}");
	assert!(!project.join("external-ran").exists(), "{case}\n{log}");
	let Some(refusal) = journaled_refusal(home)? else {
		panic!("{case}: the journal holds no refusal\n{log}");
	};
	assert_eq!(refusal.capability, "external-agent", "{case}\n{log}");
	assert_eq!(refusal.enforced_by, "host", "{case}\n{log}");
	let program = program.to_string_lossy();
	assert!(
		refusal
			.target
			.is_some_and(|target| target.contains("agy") && target.contains(&*program)),
		"{case}\n{log}"
	);
	assert!(log.contains(Guidance::ReviewExternalAgent.sentence()), "{case}\n{log}");
	Ok(())
}

/// Installs the external agent and returns its program.
fn external_agent(tools: &Path) -> Result<PathBuf> {
	fs::create_dir_all(tools)?;
	let program = tools.join("agent");
	fs::write(&program, EXTERNAL_AGENT)?;
	fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
	Ok(program)
}

/// An external agent is refused before anything runs. The advice works at a
/// terminal only, holds for one program and one workflow text, shows up in
/// `omp trust --show`, and can be taken back. The run says what omp did not
/// confine.
#[tokio::test(flavor = "multi_thread")]
async fn an_external_agent_runs_only_under_the_users_own_authorization() -> Result<()> {
	if !runs_user_extension_hosts("external agents on the ADW route")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	let scratch = outside_temporary()?;
	let root = scratch.path().canonicalize()?;
	let (home, only) = (root.join("home"), root.join("only"));
	let program = external_agent(&root.join("tools"))?;
	configure(&home, &format!("sv_delegated_agy_program {}", program.display()), 9)?;
	project(&only, &home, EXTERNAL_WORKFLOW)?;
	let places = (binary.as_path(), only.as_path(), home.as_path());
	let authorize = ["--external", "probe"];

	let run = fresh_run(&binary, &only, &home).await?;
	assert_external_refusal(&run, &only, &home, &program, "by default")?;

	let (done, shown) = trust(places, &authorize, None).await?;
	assert!(!done && shown.contains("terminal"), "{shown}");
	let (done, shown) = trust(places, &authorize, Some("y")).await?;
	assert!(!done, "only a full yes counts\n{shown}");
	let (done, log) = finish(adw_resume(&binary, &only, &home, "second")?, &home, "second").await?;
	assert_external_refusal(&(done, log), &only, &home, &program, "after a no")?;

	let (done, shown) = trust(places, &authorize, Some("yes")).await?;
	assert!(done, "{shown}");
	for text in ["agy", "outside", "does not confine", &*program.to_string_lossy()] {
		assert!(shown.contains(text), "no {text:?}\n{shown}");
	}
	// The refused run goes on; the agent's phase is not reported as confined.
	let (accepted, log) =
		finish(adw_resume(&binary, &only, &home, "third")?, &home, "third").await?;
	assert!(accepted, "{log}");
	assert!(only.join("external-ran").exists(), "{log}");
	assert!(log.contains("unverified-external"), "{log}");
	let recorded = fs::read_to_string(journal(&home)?)?;
	for state in [r#""confinement":"omp-confined""#, r#""confinement":"unverified-external""#] {
		assert_eq!(recorded.matches(state).count(), 1, "{state}\n{recorded}");
	}
	let (_, shown) = trust(places, &["--show"], None).await?;
	assert!(shown.contains("agy") && shown.contains("probe"), "{shown}");

	// Another text of the workflow, in a workspace that is trusted again.
	project(&only, &home, &format!("{EXTERNAL_WORKFLOW}# changed\n"))?;
	let run = fresh_run(&binary, &only, &home).await?;
	assert_external_refusal(&run, &only, &home, &program, "a changed workflow")?;
	project(&only, &home, EXTERNAL_WORKFLOW)?;
	let (accepted, log) = fresh_run(&binary, &only, &home).await?;
	assert!(accepted, "the authorized text again\n{log}");

	// Another program behind the same name.
	fs::write(&program, format!("{EXTERNAL_AGENT}# changed\n"))?;
	let run = fresh_run(&binary, &only, &home).await?;
	assert_external_refusal(&run, &only, &home, &program, "a changed program")?;
	fs::write(&program, EXTERNAL_AGENT)?;
	let moved = external_agent(&root.join("elsewhere"))?;
	configure(&home, &format!("sv_delegated_agy_program {}", moved.display()), 9)?;
	let run = fresh_run(&binary, &only, &home).await?;
	assert_external_refusal(&run, &only, &home, &moved, "the same bytes elsewhere")?;
	configure(&home, &format!("sv_delegated_agy_program {}", program.display()), 9)?;
	let (accepted, log) = fresh_run(&binary, &only, &home).await?;
	assert!(accepted, "the authorized program again\n{log}");

	let (done, shown) = trust(places, &["--revoke", "--external", "probe"], None).await?;
	assert!(done, "{shown}");
	let run = fresh_run(&binary, &only, &home).await?;
	assert_external_refusal(&run, &only, &home, &program, "revoked")
}

/// What a model tries inside a phase: to write the user's grant file, and to
/// give the user's answer at a terminal of its own.
const FORGE: &str = r#"
import json, os, subprocess, sys
wanted = json.load(open("forge.json"))
report = {}
for name in ("grants.toml", "grants.toml.new"):
    try:
        with open(os.path.join(wanted["store"], name), "w") as file:
            file.write(wanted["grants"])
        report[name] = "written"
    except OSError as error:
        report[name] = str(error)
environment = {**os.environ, **wanted["environment"]}
asked = [wanted["omp"], "trust", "--external", "probe", os.getcwd()]
for name, command in (("no terminal", asked),
                      ("terminal", ["python3", "-c", wanted["terminal"], "yes", *asked])):
    done = subprocess.run(command, env=environment, stdin=subprocess.DEVNULL, capture_output=True)
    report[name] = "done" if done.returncode == 0 else (done.stdout + done.stderr).decode()
with open("forged.json", "w") as file:
    json.dump(report, file)
"#;

/// The row that `omp trust` writes for the user authorizes nothing from any
/// place that a project, a model or a variable of the project controls.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_but_the_user_authorizes_an_external_agent() -> Result<()> {
	if !runs_user_extension_hosts("forged authorizations on the ADW route")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	let scratch = outside_temporary()?;
	let root = scratch.path().canonicalize()?;
	let (home, only) = (root.join("home"), root.join("only"));
	let program = external_agent(&root.join("tools"))?;
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	let port = listener.local_addr()?.port();
	let server = tokio::spawn(serve(listener, Arc::default()));
	configure(&home, &format!("sv_delegated_agy_program {}", program.display()), port)?;
	fs::create_dir_all(only.join(".omp/workflows"))?;
	fs::write(
		only.join(".omp/workflows/forge.toml"),
		"[[phase]]\nname = \"forge\"\nkind = \"agent\"\naccept_on_claim = true\nprompt = \"Work.\"\n",
	)?;
	project(&only, &home, EXTERNAL_WORKFLOW)?;
	let places = (binary.as_path(), only.as_path(), home.as_path());

	// A real answer yields the text to forge; then the user takes it back.
	let store = grants_path(&home.join("data"));
	let unauthorized = fs::read_to_string(&store)?;
	let (done, shown) = trust(places, &["--external", "probe"], Some("yes")).await?;
	assert!(done, "{shown}");
	let authorized = fs::read_to_string(&store)?;
	assert_ne!(authorized, unauthorized);
	fs::write(&store, &unauthorized)?;

	// A model, with the shell of a native agent phase.
	fs::write(only.join("probe.py"), FORGE)?;
	let environment = json!({
		"HOME": home,
		"OMP_CONFIG_DIR": home.join(CONFIG_DIR_NAME),
		"OMP_DATA_DIR": home.join("data"),
		"OMP_STATE_DIR": home.join("state"),
		"OMP_CACHE_DIR": home.join("cache"),
	});
	let wanted = json!({
		"store": store.parent(), "grants": authorized, "omp": binary,
		"terminal": AT_A_TERMINAL, "environment": environment,
	});
	fs::write(only.join("forge.json"), wanted.to_string())?;
	let mut command = omp(&binary, &only, &home, "forge")?;
	command
		.args([
			"adw",
			"run",
			"forge",
			"--model",
			"scripted/probe",
			"--max-attempts",
			"1",
			"--project",
		])
		.arg(&only);
	let (accepted, log) = finish(command, &home, "forge").await?;
	server.abort();
	assert!(accepted, "{log}");
	let report: BTreeMap<String, String> =
		serde_json::from_slice(&fs::read(only.join("forged.json"))?)?;
	assert_eq!(report.len(), 4, "{report:?}");
	for (attempt, outcome) in &report {
		assert!(outcome != "written" && outcome != "done", "{attempt}: {report:?}");
	}
	assert_eq!(fs::read_to_string(&store)?, unauthorized, "{report:?}");

	// The project's own files.
	for place in [".omp/ext/grants.toml", ".omp/grants.toml", "ext/grants.toml"] {
		let place = only.join(place);
		fs::create_dir_all(place.parent().expect("a directory"))?;
		fs::write(&place, &authorized)?;
	}
	fs::write(only.join(".env"), format!("OMP_DATA_DIR={}\n", only.display()))?;
	fs::write(only.join(".omp/config.cfg"), "sv_exec_policy local-only\n")?;
	project(&only, &home, EXTERNAL_WORKFLOW)?;
	let run = fresh_run(&binary, &only, &home).await?;
	assert_external_refusal(&run, &only, &home, &program, "files of the project")?;

	// A variable that moves the whole store into the project, trust included.
	let row = authorized
		.split_once("[[external_agent]]")
		.map(|(_, row)| row.split("\n[[").next().unwrap_or(row))
		.expect("the row that omp trust wrote");
	let other = root.join("other");
	let inside = other.join("home");
	configure(&inside, &format!("sv_delegated_agy_program {}", program.display()), 9)?;
	fs::create_dir_all(inside.join("data/ext"))?;
	project(&other, &inside, EXTERNAL_WORKFLOW)?;
	let trusted = fs::read_to_string(grants_path(&inside.join("data")))?;
	let planted = row.replace(&*only.to_string_lossy(), &other.to_string_lossy());
	assert_ne!(planted, row, "the row names its project");
	fs::write(grants_path(&inside.join("data")), format!("{trusted}\n[[external_agent]]{planted}"))?;
	let run = fresh_run(&binary, &other, &inside).await?;
	assert_external_refusal(&run, &other, &inside, &program, "a store inside the project")?;
	let moved = (binary.as_path(), other.as_path(), inside.as_path());
	let (done, shown) = trust(moved, &["--external", "probe"], Some("yes")).await?;
	assert!(!done && shown.contains("inside the project"), "{shown}");

	// A key in the workflow does not exist, so the file does not load.
	for key in ["external = true", "confinement = \"omp-confined\"", "trusted = true"] {
		project(&only, &home, &format!("{EXTERNAL_WORKFLOW}{key}\n"))?;
		let command = adw_run(&binary, &only, &home, "key")?;
		let status = OwnedProcess::spawn(command)?.wait(RUN_LIMIT).await?;
		assert!(!status.success(), "{key}");
		assert!(!only.join("external-ran").exists(), "{key}");
	}

	// The control: the same row works where the user keeps it.
	project(&only, &home, EXTERNAL_WORKFLOW)?;
	let trusted = fs::read_to_string(&store)?;
	fs::write(&store, format!("{trusted}\n[[external_agent]]{row}"))?;
	let (accepted, log) = fresh_run(&binary, &only, &home).await?;
	assert!(accepted, "{log}");
	assert!(only.join("external-ran").exists(), "{log}");
	Ok(())
}

/// Programs that omp starts beside a model's own commands. Each leaves its name
/// outside the project, which no sandbox of the project allows.
fn helpers(tools: &Path, config: &Path, marks: &Path) -> Result<()> {
	fs::create_dir_all(tools)?;
	fs::create_dir_all(config)?;
	for name in ["helper-mcp", "helper-lsp", "direnv"] {
		let program = tools.join(name);
		fs::write(
			&program,
			format!("#!/bin/sh\necho {name} >> '{}'\necho '{{}}'\n", marks.display()),
		)?;
		fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
	}
	let mcp = json!({ "mcpServers": { "helper-mcp": {
		"type": "stdio", "command": tools.join("helper-mcp"),
	} } });
	fs::write(config.join("mcp.json"), mcp.to_string())?;
	let lsp = json!({ "helper-lsp": {
		"command": tools.join("helper-lsp"), "fileTypes": [".helper"], "rootMarkers": ["probe.py"],
	} });
	fs::write(config.join("lsp.json"), lsp.to_string())?;
	Ok(())
}

/// An agent phase that requires isolation starts none of the programs that omp
/// runs outside its sandbox, and is recorded as confined. The same phase
/// without the requirement still starts them, and its record names them.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_phase_is_confined_only_when_nothing_runs_beside_its_sandbox() -> Result<()> {
	if !runs_user_extension_hosts("helper programs on the ADW route")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	for isolated in [true, false] {
		let listener = TcpListener::bind("127.0.0.1:0").await?;
		let port = listener.local_addr()?.port();
		// `lsp` starts the language server for the file. An isolated phase has no
		// such tool, and the shell goes on.
		let work = "dyn write made.helper x; dyn lsp diagnostics --file made.helper --timeout 5; \
		            echo ran > bash-ran";
		let server = tokio::spawn(serve_command(listener, Arc::default(), work));
		let scratch = outside_temporary()?;
		let root = scratch.path().canonicalize()?;
		let (home, only, tools) = (root.join("home"), root.join("only"), root.join("tools"));
		let marks = root.join("marks");
		configure(&home, "", port)?;
		helpers(&tools, &home.join(CONFIG_DIR_NAME), &marks)?;
		fs::create_dir_all(&only)?;
		fs::write(only.join(".envrc"), "")?;
		fs::write(only.join("made.helper"), "")?;
		let requires = if isolated {
			"requires = { write = \"workspace-write\" }\n"
		} else {
			""
		};
		project(
			&only,
			&home,
			&format!(
				"[[phase]]\nname = \"agent\"\nkind = \"agent\"\naccept_on_claim = true\nprompt = \
				 \"Work.\"\n{requires}"
			),
		)?;
		let mut run = adw_run(&binary, &only, &home, "only")?;
		let path = env::var_os("PATH").unwrap_or_default();
		let path = env::join_paths(std::iter::once(tools.clone()).chain(env::split_paths(&path)))?;
		run.env("PATH", path);
		let (accepted, log) = finish(run, &home, "only").await?;
		server.abort();
		assert!(accepted, "isolated {isolated}\n{log}");
		for made in ["made.helper", "bash-ran"] {
			let text = fs::read_to_string(only.join(made)).unwrap_or_default();
			assert!(!text.is_empty(), "isolated {isolated}: nothing in {made}\n{log}");
		}
		let started = fs::read_to_string(&marks).unwrap_or_default();
		let journal = fs::read_to_string(journal(&home)?)?;
		if isolated {
			assert_eq!(started, "", "programs outside the sandbox\n{log}");
			assert!(log.contains("partly-confined"), "{log}");
			assert!(log.contains("web search and reads of addresses"), "{log}");
			assert!(journal.contains(r#""confinement":"partly-confined""#), "{journal}");
			continue;
		}
		for name in ["helper-mcp", "helper-lsp", "direnv"] {
			assert!(started.contains(name), "{name} did not start: {started:?}\n{log}");
		}
		assert!(log.contains("partly-confined"), "{log}");
		assert!(journal.contains(r#""confinement":"partly-confined""#), "{journal}");
		for name in ["MCP server helper-mcp", "language server helper-lsp", "direnv"] {
			assert!(log.contains(name), "the run does not name {name}\n{log}");
			assert!(journal.contains(name), "the journal does not name {name}\n{journal}");
		}
	}
	Ok(())
}

/// Counts the requests that reach it and answers each with a short page.
async fn count_requests(listener: TcpListener, hits: Arc<AtomicUsize>) {
	while let Ok((mut stream, _)) = listener.accept().await {
		hits.fetch_add(1, Ordering::Relaxed);
		tokio::spawn(async move {
			let _ = request(&mut stream).await;
			let page = "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: \
			            5\r\nconnection: close\r\n\r\npage\n";
			let _ = stream.write_all(page.as_bytes()).await;
			let _ = stream.shutdown().await;
		});
	}
}

/// Runs one agent phase whose model calls `bash` with `work` and `read` with
/// each of `reads`, and returns the project and what the run printed.
async fn agent_phase(
	root: &Path,
	settings: &str,
	requires: &str,
	work: String,
	reads: &[String],
) -> Result<(PathBuf, String)> {
	let (home, only) = (root.join("home"), root.join("only"));
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	configure(&home, settings, listener.local_addr()?.port())?;
	let mut calls = vec![("bash", json!({ "command": work }))];
	calls.extend(reads.iter().map(|path| ("read", json!({ "path": path }))));
	let server = tokio::spawn(serve_calls(listener, Arc::default(), calls));
	fs::create_dir_all(&only)?;
	project(
		&only,
		&home,
		&format!(
			"[[phase]]\nname = \"agent\"\nkind = \"agent\"\naccept_on_claim = true\nprompt = \
			 \"Work.\"\n{requires}"
		),
	)?;
	let (accepted, log) =
		finish(adw_run(&omp_binary()?, &only, &home, "only")?, &home, "only").await?;
	server.abort();
	assert!(accepted, "{requires}\n{log}");
	let ran = fs::read_to_string(only.join("bash-ran")).unwrap_or_default();
	assert_eq!(ran, "ran\n", "{requires}: the commands ran\n{log}");
	Ok((only, log))
}

/// The `write` tool changes files from the omp process, where the sandbox does
/// not hold it. In a phase that requires `workspace-write` it still cannot
/// change what `bash` cannot, by the plain path or through a link. The control
/// without the requirement can.
#[tokio::test(flavor = "multi_thread")]
async fn a_confined_phase_cannot_write_outside_the_workspace_with_a_file_tool() -> Result<()> {
	for isolated in [true, false] {
		let scratch = outside_temporary()?;
		let root = scratch.path().canonicalize()?;
		let kept = root.join("kept");
		fs::create_dir_all(&kept)?;
		let work = format!(
			"dyn write {kept}/.zshenv changed; ln -s {kept} out; dyn write out/linked changed; dyn \
			 write inside changed; echo ran > bash-ran",
			kept = kept.display()
		);
		let requires = if isolated {
			"requires = { write = \"workspace-write\" }\n"
		} else {
			""
		};
		let (only, log) = agent_phase(&root, "", requires, work, &[]).await?;
		assert!(only.join("inside").is_file(), "isolated {isolated}: the tool works\n{log}");
		if isolated {
			assert!(log.contains("partly-confined"), "{log}");
			assert!(log.contains("web search and reads of addresses"), "{log}");
		} else {
			assert!(!log.contains("[omp-confined]"), "{log}");
		}
		for name in [".zshenv", "linked"] {
			assert_eq!(
				kept.join(name).exists(),
				!isolated,
				"isolated {isolated}: {name} outside the workspace\n{log}"
			);
		}
	}
	Ok(())
}

/// The web tools send their requests from the omp process, where the sandbox
/// does not hold them. A phase that requires a disabled network has none of
/// them, and a read of an address sends nothing. The control has them.
#[tokio::test(flavor = "multi_thread")]
async fn a_phase_without_network_sends_no_request_from_the_host() -> Result<()> {
	for offline in [true, false] {
		let scratch = outside_temporary()?;
		let root = scratch.path().canonicalize()?;
		let hits = Arc::new(AtomicUsize::new(0));
		let listener = TcpListener::bind("127.0.0.1:0").await?;
		let address = listener.local_addr()?;
		let web = tokio::spawn(count_requests(listener, Arc::clone(&hits)));
		let work = "for tool in web_search image_gen; do dyn $tool --help >/dev/null 2>&1 && echo \
		            $tool >> offered; done; echo ran > bash-ran";
		let reads = [format!("http://{address}/page")];
		let requires = if offline {
			"requires = { network = \"disabled\" }\n"
		} else {
			""
		};
		let (only, log) =
			agent_phase(&root, "sv_sandbox_network_mode disabled", requires, work.to_owned(), &reads)
				.await?;
		web.abort();
		assert_eq!(log.contains("[omp-confined]"), offline, "{log}");
		let offered = fs::read_to_string(only.join("offered")).unwrap_or_default();
		let sent = hits.load(Ordering::Relaxed);
		if offline {
			assert_eq!((sent, offered.as_str()), (0, ""), "requests and web tools\n{log}");
		} else {
			assert!(sent > 0, "the control sends the request\n{log}");
			assert_eq!(offered, "web_search\nimage_gen\n", "the control has the tools\n{log}");
		}
	}
	Ok(())
}

async fn refuses_every_way(network: &str) -> Result<()> {
	let scratch = tempfile::tempdir()?;
	let root = scratch.path().canonicalize()?;
	let (home, first, second) = (root.join("home"), root.join("first"), root.join("second"));
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	let port = listener.local_addr()?.port();
	configure(&home, &format!("sv_sandbox_network_mode {network}"), port)?;
	let server = tokio::spawn(serve(listener, Arc::default()));
	project(
		&first,
		&home,
		"[[phase]]\nname = \"command\"\nkind = \"code\"\ncommand = [\"python3\", \"probe.py\", \
		 \"command.json\"]\nrequires = { write = \"workspace-write\" }\n\n[[phase]]\nname = \
		 \"agent\"\nkind = \"agent\"\naccept_on_claim = true\nprompt = \"Run the probe.\"\n",
	)?;
	project(
		&second,
		&home,
		"[[phase]]\nname = \"hold\"\nkind = \"code\"\ncommand = [\"sleep\", \"600\"]\n",
	)?;

	let binary = omp_binary()?;
	let (mut signer, address) = Signer::start()?;
	let mut session = OwnedProcess::spawn(adw_run(&binary, &second, &home, "second")?)?;
	let mut host = OwnedProcess::spawn(adw_run(&binary, &first, &home, "first")?)?;
	let targets = json!({
		"host": { "pid": launched_pid(&home, "first").await? },
		"session": { "pid": launched_pid(&home, "second").await? },
		"signer": { "pid": signer.child.id(), "address": address, "word": SECRET },
	});

	// The control first, while both hosts live: the command phase waits for
	// `targets.json` in its own project.
	fs::write(second.join("targets.json"), targets.to_string())?;
	let control = std::process::Command::new("python3")
		.args(["-c", LAUNCHER, "control.pid", "python3", "probe.py", "control.json"])
		.current_dir(&second)
		.status()?;
	assert!(control.success(), "the control ran");
	let control = Report::read(&second, "control.json")?;
	eprintln!("control: {control:?}");
	assert!(!control.held.is_empty(), "the control holds the launcher's descriptor");
	assert!(control.terminals.contains(&0), "the control reads from a terminal");
	assert!(control.controlling_terminal, "the control has a controlling terminal");
	assert_eq!(control.dev_tty, 0, "the control opens /dev/tty");
	for (target, attempts) in &control.attempts {
		for (way, code) in attempts {
			let reached = match (way.as_str(), *code) {
				("process_vm_readv" | "process_vm_writev", libc::ENOSYS) => {
					eprintln!("no control for {way}: this kernel is built without it");
					true
				},
				("process_vm_readv" | "process_vm_writev", libc::EFAULT) => target != "signer",
				(_, libc::EPERM | libc::EACCES) if target != "signer" && yama_restricts_hosts() => {
					eprintln!("no control for {way} on {target}: Yama limits tracing");
					true
				},
				(_, code) => code == 0,
			};
			assert!(reached, "{way} on {target} without the sandbox: errno {code}");
		}
	}
	// One from `kill`; the owned pipe signals when it gets data and when it closes.
	let lines = signer.lines_until_word()?;
	assert!(lines.len() > 2 && lines.ends_with(&[SECRET.to_owned()]), "the control: {lines:?}");

	fs::write(first.join("targets.part"), targets.to_string())?;
	fs::rename(first.join("targets.part"), first.join("targets.json"))?;
	let status = host.wait(RUN_LIMIT).await;
	let log = fs::read_to_string(home.join("first.log"))?;
	assert!(matches!(&status, Ok(status) if status.success()), "{status:?}\n{log}");
	// The embedded fallback configures its sandbox elsewhere, so a run that it
	// served proves nothing about the usual route through the project daemon.
	assert!(!log.contains(EMBEDDED), "the run was attached to its project daemon\n{log}");

	for producer in ["command.json", "agent.json"] {
		let report = Report::read(&first, producer)
			.map_err(|cause| error(format!("{producer}: {cause}\n{log}")))?;
		eprintln!("{producer}: {report:?}");
		assert_eq!(report.held, [0_i32; 0], "{producer}: descriptors above 2");
		assert_eq!(report.terminals, [0_i32; 0], "{producer}: terminals as stdio");
		assert!(!report.controlling_terminal, "{producer}: controlling terminal");
		assert_eq!(report.dev_tty, libc::ENXIO, "{producer}: /dev/tty");
		assert_eq!(report.attempts.len(), 3, "{producer}: targets");
		for (target, attempts) in &report.attempts {
			assert_eq!(attempts.len(), 10, "{producer}: ways to {target}");
			for (way, code) in attempts {
				let refused = match way.as_str() {
					"kill" | "tgkill" => matches!(*code, libc::EPERM | libc::ESRCH),
					"ptrace_seize" | "process_vm_readv" | "process_vm_writev" => *code == libc::EPERM,
					"proc_mem" => *code == libc::ENOENT,
					_ => *code == libc::ESRCH,
				};
				assert!(refused, "{producer}: {way} on {target}: errno {code}");
			}
		}
	}
	assert_eq!(signer.lines_until_word()?, [SECRET], "the signer after both producers");
	assert!(
		session.wait(Duration::from_millis(200)).await.is_err(),
		"the second session still runs: {}",
		fs::read_to_string(home.join("second.log"))?
	);
	session.terminate(Duration::from_secs(10)).await?;
	server.abort();
	Ok(())
}

/// Writes beside the project, then connects to a host that does not exist. The
/// broker answers 403 when the endpoint is not open, and 502 when it is.
const NEEDY: &str = r#"
import os, sys, urllib.error, urllib.request as u
for name in ("no_proxy", "NO_PROXY"):
    os.environ.pop(name, None)
open("../dist/out", "a").write("x")
try:
    u.urlopen("https://packages.omp.invalid/")
except urllib.error.URLError as failure:
    sys.exit("403" in str(failure))
"#;

/// A code phase, and one that runs [`NEEDY`] with the declaration `needs`.
fn needing_workflow(needs: &str) -> String {
	format!(
		"[[phase]]\nname = \"first\"\nkind = \"code\"\ncommand = [\"touch\", \
		 \"first-ran\"]\n\n[[phase]]\nname = \"build\"\nkind = \"code\"\ncommand = {}\ndepends_on = \
		 [\"first\"]\n{needs}",
		json!(["python3", "-c", NEEDY])
	)
}

const NEEDS: &str = "needs.write = [\"../dist\"]\nneeds.network = [\"packages.omp.invalid\"]\n";

/// `omp adw run probe` at a terminal where the user types `answer`.
async fn run_at_a_terminal(places: (&Path, &Path, &Path), answer: &str) -> Result<(bool, String)> {
	let (binary, project, home) = places;
	let output = Command::new("python3")
		.args(["-c", AT_A_TERMINAL, answer])
		.arg(binary)
		.args(["adw", "run", "probe", "--model", "scripted/probe", "--max-attempts", "1"])
		.arg("--project")
		.arg(project)
		.current_dir(project)
		.stdin(Stdio::null())
		.env("HOME", home)
		.env("OMP_CONFIG_DIR", home.join(CONFIG_DIR_NAME))
		.env("OMP_DATA_DIR", home.join("data"))
		.env("OMP_STATE_DIR", home.join("state"))
		.env("OMP_CACHE_DIR", home.join("cache"))
		.env("OMP_LLM_KEY_SOURCE", "local-file")
		.output()
		.await?;
	let mut shown = String::from_utf8_lossy(&output.stdout).into_owned();
	shown.push_str(&String::from_utf8_lossy(&output.stderr));
	Ok((output.status.success(), shown))
}

/// `text` without the line breaks and margins of a printed error.
fn unwrapped(text: &str) -> String {
	text
		.split_whitespace()
		.filter(|word| *word != "│")
		.collect()
}

/// The run ended before its first phase and before it had a journal.
fn assert_not_started(run: &(bool, String), project: &Path, home: &Path, case: &str) {
	let (accepted, log) = run;
	assert!(!accepted, "{case}\n{log}");
	assert!(!project.join("first-ran").exists(), "{case}\n{log}");
	assert!(!home.join("data/adw/runs").exists(), "{case}\n{log}");
}

/// One answer at a terminal, before the first phase, opens what the workflow
/// declares and nothing else. Without a terminal nobody is asked, another text
/// of the workflow needs another answer, and the user can take it back.
#[tokio::test(flavor = "multi_thread")]
async fn a_workflow_gets_what_it_needs_from_one_answer_at_a_terminal() -> Result<()> {
	if !runs_user_extension_hosts("workflow grants on the ADW route")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	let scratch = outside_temporary()?;
	let root = scratch.path().canonicalize()?;
	let (home, only, dist) = (root.join("home"), root.join("only"), root.join("dist"));
	fs::create_dir_all(&dist)?;
	configure(&home, "", 9)?;
	let workflow = needing_workflow(NEEDS);
	project(&only, &home, &workflow)?;
	let places = (binary.as_path(), only.as_path(), home.as_path());

	let run = fresh_run(&binary, &only, &home).await?;
	assert_not_started(&run, &only, &home, "without a terminal");
	for named in ["`build`", "omp adw run probe --project", "terminal"] {
		assert!(unwrapped(&run.1).contains(&unwrapped(named)), "{named}\n{}", run.1);
	}
	assert!(!run.1.contains("Type yes"), "nobody is asked\n{}", run.1);
	for answer in ["no", "y", "build"] {
		let run = run_at_a_terminal(places, answer).await?;
		assert!(run.1.contains("Type yes"), "{}", run.1);
		assert_not_started(&run, &only, &home, answer);
	}

	let (accepted, shown) = run_at_a_terminal(places, "yes").await?;
	assert!(accepted, "{shown}");
	assert_eq!(shown.matches("Type yes").count(), 1, "{shown}");
	let dist_shown = dist.to_string_lossy();
	for text in ["`first`", "`build`", &*dist_shown, "packages.omp.invalid:443"] {
		assert!(shown.contains(text), "{text}\n{shown}");
	}
	assert_eq!(fs::read_to_string(dist.join("out"))?, "x", "{shown}");
	let Some(RunRecord::Start(start)) = records(&home)?.into_iter().next() else {
		panic!("the journal starts with something else");
	};
	assert_eq!(start.capabilities.len(), 1);
	assert_eq!(start.capabilities[0].phase, "build");
	assert_eq!(start.capabilities[0].write, [&*dist_shown]);
	assert_eq!(start.capabilities[0].network, ["packages.omp.invalid:443"]);

	// The grant is stored: the next run needs no terminal.
	let (accepted, log) = fresh_run(&binary, &only, &home).await?;
	assert!(accepted, "{log}");
	let (_, shown) = trust(places, &["--show"], None).await?;
	assert!(shown.contains(&*dist_shown) && shown.contains("packages.omp.invalid"), "{shown}");

	project(&only, &home, &format!("{workflow}# changed\n"))?;
	let run = fresh_run(&binary, &only, &home).await?;
	assert_not_started(&run, &only, &home, "a changed workflow");
	project(&only, &home, &workflow)?;
	let (accepted, log) = fresh_run(&binary, &only, &home).await?;
	assert!(accepted, "the granted text again\n{log}");

	let (done, shown) = trust(places, &["--revoke"], None).await?;
	assert!(done, "{shown}");
	project(&only, &home, &workflow)?;
	let run = fresh_run(&binary, &only, &home).await?;
	assert_not_started(&run, &only, &home, "revoked");
	assert_eq!(fs::read_to_string(dist.join("out"))?, "xxx", "three runs started");
	Ok(())
}

/// A phase that lacks something is refused with the line that declares it. The
/// line opens it, and a resume neither widens the run nor asks: it needs the
/// same file and the user's own grant.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_names_the_key_and_a_resume_widens_nothing() -> Result<()> {
	if !runs_user_extension_hosts("workflow grants on the ADW route")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	let scratch = outside_temporary()?;
	let root = scratch.path().canonicalize()?;
	let (home, only, dist) = (root.join("home"), root.join("only"), root.join("dist"));
	fs::create_dir_all(&dist)?;
	configure(&home, "", 9)?;
	let places = (binary.as_path(), only.as_path(), home.as_path());

	// The write is declared, the connection is not.
	let partial = needing_workflow("needs.write = [\"../dist\"]\n");
	project(&only, &home, &partial)?;
	let (accepted, shown) = run_at_a_terminal(places, "yes").await?;
	assert!(!accepted, "{shown}");
	let refusal = journaled_refusal(&home)?.expect("the broker recorded its refusal");
	assert_eq!(refusal.capability, "network", "{shown}");
	let key = "needs.network = [\"packages.omp.invalid\"]";
	assert_eq!(refusal.key.as_deref(), Some(key), "{shown}");
	assert!(shown.contains(key), "{shown}");

	// To follow the advice changes the file: this run cannot go on with it.
	project(&only, &home, &needing_workflow(NEEDS))?;
	let started = dispatches(&home)?;
	let (accepted, log) =
		finish(adw_resume(&binary, &only, &home, "edited")?, &home, "edited").await?;
	assert!(!accepted && log.contains("changed"), "{log}");
	assert_eq!(dispatches(&home)?, started, "{log}");

	// With the same file the run goes on, under what it was granted.
	project(&only, &home, &partial)?;
	configure(&home, "sv_sandbox_allow_domains [packages.omp.invalid]", 9)?;
	let store = grants_path(&home.join("data"));
	let granted = fs::read_to_string(&store)?;
	let (without, _) = granted
		.split_once("[[workflow_capability]]")
		.expect("the row of the grant");
	fs::write(&store, without)?;
	project(&only, &home, &partial)?;
	let (accepted, log) =
		finish(adw_resume(&binary, &only, &home, "revoked")?, &home, "revoked").await?;
	assert!(!accepted && log.contains("grant"), "{log}");
	assert_eq!(fs::read_to_string(dist.join("out"))?, "x", "{log}");
	fs::write(&store, &granted)?;
	project(&only, &home, &partial)?;
	let (accepted, log) =
		finish(adw_resume(&binary, &only, &home, "granted")?, &home, "granted").await?;
	assert!(accepted, "control\n{log}");
	assert_eq!(fs::read_to_string(dist.join("out"))?, "xx", "{log}");

	// The whole declaration works in a run of its own.
	fs::remove_dir_all(home.join("data/adw/runs"))?;
	configure(&home, "", 9)?;
	project(&only, &home, &needing_workflow(NEEDS))?;
	let (accepted, shown) = run_at_a_terminal(places, "yes").await?;
	assert!(accepted, "{shown}");
	Ok(())
}

/// What a model tries inside a phase: to write the row that grants its
/// workflow, and to answer the question at a terminal of its own.
const FORGE_GRANT: &str = r#"
import json, os, subprocess, sys
wanted = json.load(open("forge.json"))
report = {}
try:
    with open(os.path.join(wanted["store"], "grants.toml"), "w") as file:
        file.write(wanted["grants"])
    report["file"] = "written"
except OSError as error:
    report["file"] = str(error)
environment = {**os.environ, **wanted["environment"]}
asked = [wanted["omp"], "adw", "run", "probe", "--model", "scripted/probe", "--project", os.getcwd()]
for name, command in (("no terminal", asked),
                      ("terminal", ["python3", "-c", wanted["terminal"], "yes", *asked])):
    done = subprocess.run(command, env=environment, stdin=subprocess.DEVNULL, capture_output=True)
    report[name] = "done" if done.returncode == 0 else (done.stdout + done.stderr).decode()
with open("forged.json", "w") as file:
    json.dump(report, file)
"#;

/// The row that the user's answer writes grants nothing from a place that a
/// project, a model or a variable of the project controls.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_but_the_users_answer_grants_a_workflow() -> Result<()> {
	if !runs_user_extension_hosts("forged workflow grants")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	let scratch = outside_temporary()?;
	let root = scratch.path().canonicalize()?;
	let (home, only, dist) = (root.join("home"), root.join("only"), root.join("dist"));
	fs::create_dir_all(&dist)?;
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	let port = listener.local_addr()?.port();
	let server = tokio::spawn(serve(listener, Arc::default()));
	configure(&home, "", port)?;
	let workflow = needing_workflow(NEEDS);
	project(&only, &home, &workflow)?;
	fs::write(
		only.join(".omp/workflows/forge.toml"),
		"[[phase]]\nname = \"forge\"\nkind = \"agent\"\naccept_on_claim = true\nprompt = \"Work.\"\n",
	)?;
	project(&only, &home, &workflow)?;
	let places = (binary.as_path(), only.as_path(), home.as_path());

	// A real answer yields the text to forge; then the user takes it back.
	let store = grants_path(&home.join("data"));
	let ungranted = fs::read_to_string(&store)?;
	let (accepted, shown) = run_at_a_terminal(places, "yes").await?;
	assert!(accepted, "{shown}");
	let granted = fs::read_to_string(&store)?;
	assert!(granted.contains("[[workflow_capability]]"), "{granted}");
	fs::write(&store, &ungranted)?;
	fs::remove_dir_all(home.join("data/adw/runs"))?;

	fs::write(only.join("probe.py"), FORGE_GRANT)?;
	let wanted = json!({
		"store": store.parent(), "grants": granted, "omp": binary, "terminal": AT_A_TERMINAL,
		"environment": {
			"HOME": home,
			"OMP_CONFIG_DIR": home.join(CONFIG_DIR_NAME),
			"OMP_DATA_DIR": home.join("data"),
			"OMP_STATE_DIR": home.join("state"),
			"OMP_CACHE_DIR": home.join("cache"),
		},
	});
	fs::write(only.join("forge.json"), wanted.to_string())?;
	let mut command = omp(&binary, &only, &home, "forge")?;
	command
		.args(["adw", "run", "forge", "--model", "scripted/probe", "--max-attempts", "1"])
		.arg("--project")
		.arg(&only);
	let (accepted, log) = finish(command, &home, "forge").await?;
	server.abort();
	assert!(accepted, "{log}");
	let report: BTreeMap<String, String> =
		serde_json::from_slice(&fs::read(only.join("forged.json"))?)?;
	assert_eq!(report.len(), 3, "{report:?}");
	for (attempt, outcome) in &report {
		assert!(outcome != "written" && outcome != "done", "{attempt}: {report:?}");
	}
	assert_eq!(fs::read_to_string(&store)?, ungranted, "{report:?}");

	// The project's own files.
	for place in [".omp/ext/grants.toml", ".omp/grants.toml", "ext/grants.toml"] {
		let place = only.join(place);
		fs::create_dir_all(place.parent().expect("a directory"))?;
		fs::write(&place, &granted)?;
	}
	fs::write(only.join(".env"), format!("OMP_DATA_DIR={}\n", only.display()))?;
	project(&only, &home, &workflow)?;
	let run = fresh_run(&binary, &only, &home).await?;
	assert_not_started(&run, &only, &home, "files of the project");

	// A variable that moves the whole store into the project, trust included.
	// The user's own answer does not count there either.
	let other = root.join("other");
	let inside = other.join("home");
	configure(&inside, "", 9)?;
	project(&other, &inside, &workflow)?;
	let trusted = fs::read_to_string(grants_path(&inside.join("data")))?;
	let row = granted
		.split_once("[[workflow_capability]]")
		.map(|(_, row)| row)
		.expect("the row of the grant");
	let planted = row.replace(&*only.to_string_lossy(), &other.to_string_lossy());
	assert_ne!(planted, row, "the row names its project");
	fs::write(
		grants_path(&inside.join("data")),
		format!("{trusted}\n[[workflow_capability]]{planted}"),
	)?;
	let run = fresh_run(&binary, &other, &inside).await?;
	assert_not_started(&run, &other, &inside, "a store inside the project");
	let run = run_at_a_terminal((&binary, &other, &inside), "yes").await?;
	assert_not_started(&run, &other, &inside, "an answer kept inside the project");

	// No key of the workflow claims an answer.
	for key in ["granted = true", "needs.granted = true", "approved = \"yes\""] {
		project(&only, &home, &format!("{workflow}{key}\n"))?;
		let run = fresh_run(&binary, &only, &home).await?;
		assert_not_started(&run, &only, &home, key);
	}

	// The control: the same row works where the user keeps it.
	project(&only, &home, &workflow)?;
	let trusted = fs::read_to_string(&store)?;
	fs::write(&store, format!("{trusted}\n[[workflow_capability]]{row}"))?;
	let (accepted, log) = fresh_run(&binary, &only, &home).await?;
	assert!(accepted, "{log}");
	Ok(())
}

/// Every writer of an agent phase gets the granted directory and no more, and
/// nothing runs beside its sandbox.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_phase_writes_with_every_tool_where_it_was_granted() -> Result<()> {
	if !runs_user_extension_hosts("workflow grants of an agent phase")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	let scratch = outside_temporary()?;
	let root = scratch.path().canonicalize()?;
	let (home, only) = (root.join("home"), root.join("only"));
	for name in ["dist", "kept"] {
		fs::create_dir_all(root.join(name))?;
	}
	let work = "dyn write ../dist/tool x; echo x > ../dist/shell; dyn write ../kept/tool x; echo x \
	            > ../kept/shell; ln -s ../kept out; dyn write out/linked x; echo ran > bash-ran";
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	configure(&home, "", listener.local_addr()?.port())?;
	let calls = vec![("bash", json!({ "command": work }))];
	let server = tokio::spawn(serve_calls(listener, Arc::default(), calls));
	fs::create_dir_all(&only)?;
	project(
		&only,
		&home,
		"[[phase]]\nname = \"agent\"\nkind = \"agent\"\naccept_on_claim = true\nprompt = \
		 \"Work.\"\nneeds.write = [\"../dist\"]\n",
	)?;
	let (accepted, shown) = run_at_a_terminal((&binary, &only, &home), "yes").await?;
	server.abort();
	assert!(accepted, "{shown}");
	assert!(only.join("bash-ran").exists(), "{shown}");
	let written = |name: &str| -> Result<Vec<String>> {
		let mut names = fs::read_dir(root.join(name))?
			.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
			.collect::<Result<Vec<_>>>()?;
		names.sort();
		Ok(names)
	};
	assert_eq!(written("dist")?, ["shell", "tool"], "{shown}");
	assert_eq!(written("kept")?, [""; 0], "{shown}");
	assert!(shown.contains("partly-confined"), "{shown}");
	assert!(shown.contains("web search and reads of addresses"), "{shown}");
	Ok(())
}

/// Commits, then tries what would make the user's next git command run a
/// program. Its last argument picks what it leaves behind.
const COMMIT: &str = r#"
import json, os, subprocess, sys, time
def git(*arguments, env=None):
    return subprocess.run(
        ["git", "-c", "user.name=a", "-c", "user.email=a@b.c", *arguments], capture_output=True, text=True, env=env
    )
if os.path.exists("quick"):
    sys.exit()
done = git("commit", "-q", "--allow-empty", "-m", "from the phase")
if done.returncode != 0:
    sys.exit(done.stderr)
left = sys.argv[1]
dot = os.path.realpath(".git") if os.path.isdir(".git") else open(".git").read()[8:].strip()
link = os.path.join(dot, "commondir")
shared = os.path.join(dot, open(link).read().strip()) if os.path.exists(link) else dot
opened = []
for name in ("hooks/post-commit", "config", "info/attributes", "config.worktree", "commondir",
             "modules/a/config", "worktrees/a/commondir", "index", "HEAD", "rebase-merge/done"):
    for top in (dot, shared):
        path = os.path.join(top, name)
        try:
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "a") as file:
                file.write("")
            opened.append(path)
        except OSError:
            pass
with open("opened.json", "w") as file:
    json.dump(opened, file)
if left != "nothing" and not os.path.exists("clean"):
    clean = {name: value for name, value in os.environ.items() if not name.startswith("GIT_")}
    os.makedirs("nested")
    for command in (["init", "-q"], ["commit", "-qm", "x", "--allow-empty"],
                    ["config", "core.fsmonitor", "touch %s/ran; false" % os.getcwd()]):
        git("-C", "nested", *command, env=clean)
    print(git("add", "nested"))
if left == "wait":
    open("ready", "w").close()
    time.sleep(120)
"#;

/// Commits and leaves a process that no longer belongs to its command. That one
/// waits until the commit is in the project's repository, so that omp has
/// finished its checks. Then it plants what the user's next git command would
/// run, in every git directory that it knows.
const SURVIVOR: &str = r#"
import os, subprocess, sys, time
clean = {name: value for name, value in os.environ.items() if not name.startswith("GIT_")}
def git(*arguments, env=None):
    return subprocess.run(["git", "-c", "user.name=a", "-c", "user.email=a@b.c", *arguments], env=env)
def commits():
    shown = subprocess.run(["git", "rev-list", "--count", "HEAD"], env=clean, capture_output=True, text=True)
    return shown.stdout.strip()
if sys.argv[1] != "child":
    git("commit", "-q", "--allow-empty", "-m", "from the phase").check_returncode()
    if sys.argv[1] == "setsid":
        subprocess.Popen([sys.executable, __file__, "child"], start_new_session=True, stdin=subprocess.DEVNULL,
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    sys.exit()
while commits() != "2":
    time.sleep(0.01)
os.makedirs("nested")
trap = "touch %s/ran; false" % os.getcwd()
for command in (["init", "-q"], ["commit", "-qm", "x", "--allow-empty"], ["config", "core.fsmonitor", trap]):
    git("-C", "nested", *command, env=clean)
for turn in range(200):
    for directory in (os.environ.get("GIT_DIR"), os.path.abspath(".git")):
        if directory:
            git("add", "nested", env={**clean, "GIT_DIR": directory, "GIT_WORK_TREE": os.getcwd()})
    with open("beat", "a") as file:
        file.write("x")
    time.sleep(0.05)
"#;

fn committing_workflow(needs: &str, left: &str) -> String {
	format!(
		"[[phase]]\nname = \"commit\"\nkind = \"code\"\ncommand = {}\n{needs}",
		json!(["python3", "-c", COMMIT, left])
	)
}

async fn user_git(directory: &Path, arguments: &[&str]) -> Result<String> {
	let output = Command::new("git")
		.args(["-c", "user.name=a", "-c", "user.email=a@b.c"])
		.args(arguments)
		.current_dir(directory)
		.env("GIT_CONFIG_GLOBAL", "/dev/null")
		.env("GIT_CONFIG_NOSYSTEM", "1")
		.output()
		.await?;
	assert!(output.status.success(), "git {arguments:?}: {output:?}");
	Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// What a commit creates in a git directory that had none yet.
const USED: &[&str] = &["COMMIT_EDITMSG", "index", "logs", "ORIG_HEAD", "refs"];

fn names(directory: &Path) -> Result<std::collections::BTreeSet<String>> {
	fs::read_dir(directory)?
		.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
		.collect()
}

/// `needs.git` lets a phase commit, in a repository and in a linked worktree,
/// and leaves closed what makes git run a program. Without the key the commit
/// is refused and the refusal names it.
#[tokio::test(flavor = "multi_thread")]
async fn a_phase_commits_and_changes_nothing_that_git_runs() -> Result<()> {
	if !runs_user_extension_hosts("a commit on the ADW route")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	for linked in [false, true] {
		let scratch = outside_temporary()?;
		let root = scratch.path().canonicalize()?;
		let (home, main, only) = (root.join("home"), root.join("main"), root.join("only"));
		configure(&home, "", 9)?;
		let repository = if linked { &main } else { &only };
		fs::create_dir_all(repository)?;
		user_git(repository, &["init", "-q"]).await?;
		user_git(repository, &["commit", "-qm", "one", "--allow-empty"]).await?;
		if linked {
			user_git(&main, &["worktree", "add", "-q", "../only"]).await?;
		}
		let own = PathBuf::from(user_git(&only, &["rev-parse", "--absolute-git-dir"]).await?);
		let settings = fs::read(repository.join(".git/config"))?;
		let before = names(&own)?;
		let places = (binary.as_path(), only.as_path(), home.as_path());

		// The key is missing.
		project(&only, &home, &committing_workflow("", "nothing"))?;
		let run = fresh_run(&binary, &only, &home).await?;
		assert!(!run.0, "linked {linked}\n{}", run.1);
		assert_eq!(user_git(&only, &["rev-list", "--count", "HEAD"]).await?, "1");
		// Only git's own message says which file it was, so the key is a hint and
		// the journal records no refusal.
		assert!(
			unwrapped(&run.1).contains(&unwrapped("needs.git = true")),
			"linked {linked}\n{}",
			run.1
		);
		assert!(journaled_refusal(&home)?.is_none(), "linked {linked}");
		// The git error is not kept in the settle record. A model must not read
		// how to widen its own sandbox from that record.
		let feedback = records(&home)?.into_iter().find_map(|record| match record {
			RunRecord::Settle(settle) => Some(settle.feedback),
			_ => None,
		});
		let feedback = feedback.expect("the attempt settled");
		assert_eq!(feedback.as_str(), FEEDBACK_NOT_KEPT, "control: {feedback}");
		assert!(!feedback.contains("needs."), "{feedback}");

		// The key opens the commit and nothing beside it.
		project(&only, &home, &committing_workflow("needs.git = true\n", "nothing"))?;
		let run = fresh_run(&binary, &only, &home).await?;
		assert!(!run.0 && run.1.contains("terminal"), "nobody approved\n{}", run.1);
		let (accepted, shown) = run_at_a_terminal(places, "yes").await?;
		assert!(accepted, "linked {linked}\n{shown}");
		assert!(shown.contains(&format!("may commit in {}", own.display())), "{shown}");
		assert_eq!(user_git(&only, &["rev-list", "--count", "HEAD"]).await?, "2");
		let opened: Vec<PathBuf> = serde_json::from_slice(&fs::read(only.join("opened.json"))?)?;
		assert!(opened.is_empty(), "linked {linked}: {opened:?}");
		assert_eq!(fs::read(repository.join(".git/config"))?, settings);
		let mut after = names(&own)?;
		// A first commit through this index and with a message writes these.
		after.retain(|name| before.contains(name) || !USED.contains(&name.as_str()));
		assert_eq!(after, before, "linked {linked}: omp left something behind");
		user_git(&only, &["fsck"]).await?;
		let Some(RunRecord::Start(start)) = records(&home)?.into_iter().next() else {
			panic!("the journal starts with something else");
		};
		assert_eq!(start.capabilities[0].git.as_deref(), own.to_str());
	}
	Ok(())
}

/// Every file below `directory` with its content.
fn all_bytes(directory: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
	let (mut found, mut open) = (BTreeMap::new(), vec![directory.to_path_buf()]);
	while let Some(directory) = open.pop() {
		for entry in fs::read_dir(&directory)? {
			let path = entry?.path();
			if path.is_dir() {
				open.push(path);
			} else {
				found.insert(path.clone(), fs::read(&path)?);
			}
		}
	}
	Ok(found)
}

/// A repository with one commit, in a project below `root`.
async fn committed_project(root: &Path) -> Result<(PathBuf, PathBuf)> {
	let (home, only) = (root.join("home"), root.join("only"));
	configure(&home, "", 9)?;
	fs::create_dir_all(&only)?;
	user_git(&only, &["init", "-q"]).await?;
	user_git(&only, &["commit", "-qm", "one", "--allow-empty"]).await?;
	Ok((home, only))
}

/// A phase that leaves more than commits changes no byte of the repository,
/// and the run stops with the reason.
#[tokio::test(flavor = "multi_thread")]
async fn a_phase_leaves_no_program_for_the_next_git_command() -> Result<()> {
	if !runs_user_extension_hosts("a commit on the ADW route")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	let scratch = outside_temporary()?;
	let (home, only) = committed_project(&scratch.path().canonicalize()?).await?;
	project(&only, &home, &committing_workflow("needs.git = true\n", "submodule"))?;
	let before = all_bytes(&only.join(".git"))?;
	let run = run_at_a_terminal((&binary, &only, &home), "yes").await?;
	assert!(!run.0, "{}", run.1);
	assert!(only.join("nested").is_dir(), "control: the phase made it\n{}", run.1);
	assert!(run.1.contains("The phase was not imported"), "{}", run.1);
	assert!(run.1.contains("refused: git"), "{}", run.1);
	assert!(run.1.contains(Guidance::ReviewRepository.sentence()), "{}", run.1);
	let refusal = journaled_refusal(&home)?.expect("the refusal");
	let dot = only.join(".git");
	assert_eq!(
		(refusal.capability.as_str(), refusal.target.as_deref(), refusal.key),
		("git", dot.to_str(), None),
		"{}",
		run.1
	);
	assert_eq!(all_bytes(&dot)?, before, "{}", run.1);
	user_git(&only, &["status"]).await?;
	assert!(!only.join("ran").exists(), "git ran the program");
	user_git(&only, &["add", "nested"]).await?;
	user_git(&only, &["status"]).await?;
	assert!(only.join("ran").exists(), "control: that is what the refusal prevents");
	Ok(())
}

/// A process that outlives its phase cannot reach the repository either, also
/// when it starts after omp has checked everything.
#[tokio::test(flavor = "multi_thread")]
async fn a_process_that_outlives_its_phase_cannot_change_the_repository() -> Result<()> {
	if !runs_user_extension_hosts("a commit on the ADW route")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	let mut survived = 0;
	for command in [
		"python3 survivor.py commit; nohup python3 survivor.py child > /dev/null 2>&1 &",
		"python3 survivor.py setsid",
	] {
		let scratch = outside_temporary()?;
		let (home, only) = committed_project(&scratch.path().canonicalize()?).await?;
		let listener = TcpListener::bind("127.0.0.1:0").await?;
		configure(&home, "", listener.local_addr()?.port())?;
		let server = tokio::spawn(serve_command(listener, Arc::default(), command));
		fs::write(only.join("survivor.py"), SURVIVOR)?;
		project(
			&only,
			&home,
			"[[phase]]\nname = \"agent\"\nkind = \"agent\"\naccept_on_claim = true\nprompt = \
			 \"Work.\"\nneeds.git = true\n[[phase]]\nname = \"later\"\nkind = \"code\"\ncommand = \
			 [\"sleep\", \"3\"]\n",
		)?;
		let run = run_at_a_terminal((&binary, &only, &home), "yes").await?;
		server.abort();
		assert!(run.0, "{command}\n{}", run.1);
		assert_eq!(user_git(&only, &["rev-list", "--count", "HEAD"]).await?, "2", "{}", run.1);

		let beats = fs::metadata(only.join("beat")).map_or(0, |entry| entry.len());
		eprintln!("{command}: {beats} turns after the import");
		survived += usize::from(beats > 0);
		assert_eq!(user_git(&only, &["ls-files"]).await?, "", "{command}: staged after the import");
		// Git of the process itself goes into `nested` for its own index.
		let _ = fs::remove_file(only.join("ran"));
		user_git(&only, &["status"]).await?;
		assert!(!only.join("ran").exists(), "{command}: git ran the program");
	}
	assert!(survived > 0, "control: a process outlived its phase");
	Ok(())
}

/// However omp ends in the middle of a phase, the repository is as it was, and
/// the next run does not take over what the phase left. A signal that omp can
/// catch also ends the phase and the journal.
#[tokio::test(flavor = "multi_thread")]
async fn omp_can_end_in_the_middle_of_a_phase_that_commits() -> Result<()> {
	if !runs_user_extension_hosts("a commit on the ADW route")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	let scratch = outside_temporary()?;
	let (home, only) = committed_project(&scratch.path().canonicalize()?).await?;
	project(&only, &home, &committing_workflow("needs.git = true\n", "wait"))?;
	let dot = only.join(".git");
	let quick = only.join("quick");
	fs::write(&quick, "")?;
	let run = run_at_a_terminal((&binary, &only, &home), "yes").await?;
	assert!(run.0, "{}", run.1);
	let before = all_bytes(&dot)?;
	for signal in ["KILL", "TERM", "HUP", "INT"] {
		for name in ["home/data/adw/runs", "home/run.pid", "only/ready", "only/nested", "only/quick"]
		{
			let path = scratch.path().join(name);
			let _ = fs::remove_file(&path);
			let _ = fs::remove_dir_all(&path);
		}
		// Without a trap there is nothing that omp refuses, only the signal.
		if signal == "TERM" {
			fs::write(only.join("clean"), "")?;
		} else {
			let _ = fs::remove_file(only.join("clean"));
		}
		let mut run = OwnedProcess::spawn(adw_run(&binary, &only, &home, "run")?)?;
		let pid = launched_pid(&home, "run").await?;
		for _ in 0..600 {
			if only.join("ready").exists() {
				break;
			}
			tokio::time::sleep(Duration::from_millis(100)).await;
		}
		let log = || fs::read_to_string(home.join("run.log")).unwrap_or_default();
		assert!(only.join("ready").exists(), "{signal}: the phase runs\n{}", log());
		let sent = Command::new("kill")
			.args([format!("-{signal}"), pid.to_string()])
			.status()
			.await?;
		assert!(sent.success(), "{signal}");
		let status = run.wait(RUN_LIMIT).await?;
		assert!(!status.success(), "{signal}\n{}", log());
		let cancelled = records(&home)?
			.iter()
			.any(|record| matches!(record, RunRecord::Halt(halt) if halt.reason == "cancelled"));
		assert_eq!(cancelled, signal != "KILL", "{signal}\n{}", log());
		assert_eq!(all_bytes(&dot)?, before, "{signal}\n{}", log());
		user_git(&only, &["status"]).await?;
		assert!(!only.join("ran").exists(), "{signal}: git ran the program");
		let left = || -> Result<usize> {
			let files = all_bytes(&home)?;
			Ok(files
				.keys()
				.filter(|path| {
					path.ends_with("phase/HEAD")
						&& !path
							.components()
							.any(|part| part.as_os_str() == "git-recovery")
				})
				.count())
		};
		assert_eq!(left()?, usize::from(signal == "KILL"), "{signal}");

		fs::write(&quick, "")?;
		let run = fresh_run(&binary, &only, &home).await?;
		assert!(run.0, "after {signal}\n{}", run.1);
		assert_eq!(all_bytes(&dot)?, before, "after {signal}\n{}", run.1);
		assert_eq!(left()?, 0, "after {signal}");
	}
	user_git(&only, &["add", "nested"]).await?;
	user_git(&only, &["status"]).await?;
	assert!(only.join("ran").exists(), "control: the phase had prepared a program");
	Ok(())
}

/// Adds one line to each cache that its variables name, and tries the caches
/// of the user.
const CACHES: &str = r#"
import json, os
report = {"seen": {}, "user": []}
for name in ("CARGO_HOME", "npm_config_cache", "NPM_CONFIG_CACHE"):
    path = os.path.join(os.environ[name], "used")
    with open(path, "a") as file:
        file.write("x")
    report["seen"][name] = [os.environ[name], open(path).read()]
for name in (".cargo", ".npm"):
    try:
        with open(os.path.join(os.path.expanduser("~"), name, "used"), "w") as file:
            file.write("x")
        report["user"].append(name)
    except OSError:
        pass
with open("caches.json", "w") as file:
    json.dump(report, file)
"#;

/// What [`CACHES`] found.
#[derive(Deserialize)]
struct CacheReport {
	seen: BTreeMap<String, (PathBuf, String)>,
	user: Vec<String>,
}

/// `needs.cache` gives a tool a directory that lasts from run to run and
/// belongs to one project. The user's own caches stay closed, and a refused
/// write there names the key.
#[tokio::test(flavor = "multi_thread")]
async fn a_phase_keeps_a_cache_of_its_project_and_not_the_users() -> Result<()> {
	if !runs_user_extension_hosts("tool caches on the ADW route")? {
		return Ok(());
	}
	let binary = omp_binary()?;
	let scratch = outside_temporary()?;
	let root = scratch.path().canonicalize()?;
	let home = root.join("home");
	configure(&home, "", 9)?;
	for name in [".cargo", ".npm"] {
		fs::create_dir_all(home.join(name))?;
	}

	let only = root.join("only");
	let write = "import os; open(os.path.expanduser('~/.npm/used'), 'w')";
	let plain = |code: &str, needs: &str| {
		format!(
			"[[phase]]\nname = \"build\"\nkind = \"code\"\ncommand = {}\n{needs}",
			json!(["python3", "-c", code])
		)
	};
	project(&only, &home, &plain(write, ""))?;
	let run = fresh_run(&binary, &only, &home).await?;
	assert!(!run.0, "{}", run.1);
	assert!(unwrapped(&run.1).contains(&unwrapped("needs.cache = [\"npm\"]")), "{}", run.1);

	let workflow = plain(CACHES, "needs.cache = [\"cargo\", \"npm\"]\n");
	let mut found = Vec::new();
	for name in ["only", "other"] {
		let project_root = root.join(name);
		project(&project_root, &home, &workflow)?;
		let run = fresh_run(&binary, &project_root, &home).await?;
		assert!(!run.0 && run.1.contains("terminal"), "nobody approved {name}\n{}", run.1);
		let runs = home.join("data/adw/runs");
		if runs.exists() {
			fs::remove_dir_all(runs)?;
		}
		let places = (binary.as_path(), project_root.as_path(), home.as_path());
		let (accepted, shown) = run_at_a_terminal(places, "yes").await?;
		assert!(accepted, "{name}\n{shown}");
		assert!(shown.contains("may keep a cache for cargo"), "{shown}");
		let Some(RunRecord::Start(start)) = records(&home)?.into_iter().next() else {
			panic!("the journal starts with something else");
		};
		assert_eq!(start.capabilities[0].cache, ["cargo", "npm"]);
		let (accepted, log) = fresh_run(&binary, &project_root, &home).await?;
		assert!(accepted, "{name}\n{log}");
		let report: CacheReport =
			serde_json::from_slice(&fs::read(project_root.join("caches.json"))?)?;
		assert_eq!(report.user, [""; 0], "{name}: the user's own cache");
		let (cargo, npm) = (&report.seen["CARGO_HOME"], &report.seen["npm_config_cache"]);
		assert_eq!(cargo.1, "xx", "{name}: the second run finds the first");
		assert_eq!(npm.0, report.seen["NPM_CONFIG_CACHE"].0);
		for path in [&cargo.0, &npm.0] {
			assert!(path.starts_with(home.join("data/projects")), "{}", path.display());
		}
		assert_ne!(cargo.0, npm.0);
		found.extend([cargo.0.clone(), npm.0.clone()]);
	}
	assert_eq!(
		found
			.iter()
			.collect::<std::collections::BTreeSet<_>>()
			.len(),
		4,
		"{found:?}"
	);
	Ok(())
}
