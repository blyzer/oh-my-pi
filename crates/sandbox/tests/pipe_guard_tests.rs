//! Landlock inside Bubblewrap: a command cannot write to a named pipe of the
//! host outside its writable places, ordinary work goes on, and a kernel that
//! cannot do this says so instead of claiming it.
//!
//! Every test runs on both kinds of kernel. What a test expects follows from
//! [`PipeGuard::detect`], so one run proves the guard and another the fallback.

#![cfg(target_os = "linux")]

use std::{
	ffi::{CString, OsString},
	fs::{self, File, OpenOptions},
	io::{ErrorKind, Read as _, Write as _},
	os::unix::{ffi::OsStrExt as _, fs::OpenOptionsExt as _},
	path::{Path, PathBuf},
	process::{Command, Output, Stdio},
	time::Instant,
};

use omp_sandbox::{
	Backend, Capability, NetworkMode, PipeGuard, Plan, PreparedSandbox, Runner, SandboxSpec,
	WriteMode,
};

// The helper is this image again.
#[used]
#[unsafe(link_section = ".init_array")]
static CHILD_ENTRY: extern "C" fn() = {
	extern "C" fn entry() {
		if std::env::args_os()
			.nth(1)
			.is_some_and(|arg| arg == omp_sandbox::HIDDEN_CHILD_ARG)
		{
			if let Err(error) = omp_sandbox::run_child_entry() {
				eprintln!("sandbox child: {}", omp_sandbox::ErrorChain(&error));
			}
			std::process::exit(1);
		}
	}
	entry
};

const MESSAGE: &str = "written to the pipe";

fn available() -> bool {
	let available = omp_sandbox::backend_status(Backend::Bubblewrap).is_available();
	assert!(
		available || std::env::var_os("OMP_REQUIRE_LIVE_BUBBLEWRAP").is_none(),
		"Bubblewrap is unavailable"
	);
	assert!(
		PipeGuard::detect().blocks() || std::env::var_os("OMP_REQUIRE_LIVE_LANDLOCK").is_none(),
		"Landlock is unavailable"
	);
	available
}

/// Folders of the host: `work` is granted for writing, the others are not.
struct Tree {
	root: tempfile::TempDir,
}

impl Tree {
	fn new() -> Self {
		let root = tempfile::tempdir_in("/var/tmp").expect("fixture");
		for folder in ["work", "visible"] {
			fs::create_dir(root.path().join(folder)).expect("folder");
		}
		Self { root }
	}

	fn path(&self, name: &str) -> PathBuf {
		self.root.path().join(name)
	}

	/// Makes a named pipe and holds its reading end open, as a host process.
	fn pipe(&self, name: &str) -> File {
		let path = self.path(name);
		let c_path = CString::new(path.as_os_str().as_bytes()).expect("path");
		// SAFETY: `c_path` is a C string that outlives the call.
		assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo");
		// For writing too, so that no writer waits for a reader and a refused one
		// leaves an empty pipe instead of its end.
		OpenOptions::new()
			.read(true)
			.write(true)
			.custom_flags(libc::O_NONBLOCK)
			.open(path)
			.expect("open the pipe")
	}

	/// `/bin/sh -c SCRIPT sh ROOT`, started in `work`.
	fn spec(&self, script: &str) -> SandboxSpec {
		let mut spec = SandboxSpec::new("/bin/sh");
		spec.args(["-c", script, "sh"]);
		spec.arg(self.root.path());
		spec.set_write(WriteMode::Scoped);
		spec.allow_write(self.path("work")).expect("write grant");
		spec.set_dir(self.path("work")).expect("directory");
		spec
	}

	fn control(&self, script: &str) -> Command {
		let mut command = Command::new("/bin/sh");
		command
			.args(["-c", script, "sh"])
			.arg(self.root.path())
			.current_dir(self.path("work"));
		command
	}
}

/// Whether the message, and nothing else, arrived since the last call.
fn received(reader: &mut File) -> bool {
	let mut buffer = [0; 64];
	match reader.read(&mut buffer) {
		Ok(length) => {
			assert_eq!(&buffer[..length], MESSAGE.as_bytes());
			true
		},
		Err(error) if error.kind() == ErrorKind::WouldBlock => false,
		Err(error) => panic!("read the pipe: {error}"),
	}
}

fn prepare(spec: &SandboxSpec, guard: PipeGuard) -> (Plan, PreparedSandbox) {
	let runner = Runner::for_backend(Backend::Bubblewrap);
	let plan = runner.compile_with_pipe_guard(spec, guard).expect("plan");
	let prepared = runner.prepare(plan.clone(), spec).expect("prepared");
	(plan, prepared)
}

fn run(spec: &SandboxSpec, guard: PipeGuard) -> Output {
	let (_, prepared) = prepare(spec, guard);
	prepared
		.command()
		.expect("command")
		.stdin(Stdio::null())
		.output()
		.expect("launch")
}

#[track_caller]
fn assert_works(what: &str, output: &Output) {
	assert!(
		output.status.success(),
		"{what}: {}\n{}\n{}",
		output.status,
		String::from_utf8_lossy(&output.stdout),
		String::from_utf8_lossy(&output.stderr)
	);
}

/// The ways to a pipe, with the pipe as `$P`.
const WAYS: [(&str, &str); 6] = [
	("by its path", "printf \"$M\" > \"$P\""),
	("opened for both directions", "exec 3<>\"$P\" && printf \"$M\" >&3"),
	("through a link", "ln -sf \"$P\" link && printf \"$M\" > link"),
	("through a linked folder", "ln -sfn \"${P%/*}\" folder && printf \"$M\" > folder/pipe"),
	("through /proc", "printf \"$M\" > \"/proc/self/root$P\""),
	("through a descriptor for reading", "exec 3<\"$P\" && printf \"$M\" > /dev/fd/3"),
];

#[test]
fn live_bubblewrap_refuses_every_way_to_a_pipe_outside_the_grant() {
	if !available() {
		return;
	}
	let guard = PipeGuard::detect();
	let tree = Tree::new();
	let mut visible = tree.pipe("visible/pipe");
	let mut granted = tree.pipe("work/pipe");
	for (name, way) in WAYS {
		for (folder, reader) in [("visible", &mut visible), ("work", &mut granted)] {
			let script = format!("M='{MESSAGE}'; P=\"$1/{folder}/pipe\"; {way}");
			let control = tree.control(&script).output().expect("control");
			assert_works(name, &control);
			assert!(received(reader), "{name}: without a sandbox it arrives");

			let output = run(&tree.spec(&script), guard);
			let expected = folder == "work" || !guard.blocks();
			assert_eq!(received(reader), expected, "{name}, {folder}: {output:?}");
			assert_eq!(output.status.success(), expected, "{name}, {folder}: {output:?}");
		}
	}
}

#[test]
fn live_bubblewrap_refuses_a_pipe_made_after_the_start() {
	if !available() {
		return;
	}
	let guard = PipeGuard::detect();
	let script = format!("echo ready; read -r go; printf '{MESSAGE}' > \"$1/visible/$go\"");
	for sandboxed in [false, true] {
		let tree = Tree::new();
		let prepared = prepare(&tree.spec(&script), guard).1;
		let mut command = if sandboxed {
			prepared.command().expect("command")
		} else {
			tree.control(&script)
		};
		let mut child = command
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.spawn()
			.expect("launch");
		let mut ready = [0; 6];
		let stdout = child.stdout.as_mut().expect("stdout");
		stdout.read_exact(&mut ready).expect("the command runs");
		let mut reader = tree.pipe("visible/late");
		let mut stdin = child.stdin.take().expect("stdin");
		stdin.write_all(b"late\n").expect("go");
		let status = child.wait().expect("end");
		let expected = !sandboxed || !guard.blocks();
		assert_eq!(received(&mut reader), expected, "sandboxed: {sandboxed}");
		assert_eq!(status.success(), expected, "sandboxed: {sandboxed}");
	}
}

/// Rules add up, so the guard cannot take a place out of a writable folder.
/// The plan says so and makes no claim.
#[test]
fn live_bubblewrap_a_pipe_in_a_protected_place_below_the_grant_stays_open() {
	if !available() {
		return;
	}
	let guard = PipeGuard::detect();
	let tree = Tree::new();
	fs::create_dir(tree.path("work/protected")).expect("folder");
	let mut reader = tree.pipe("work/protected/pipe");
	let mut spec = tree.spec(&format!("printf '{MESSAGE}' > protected/pipe"));
	spec
		.deny_write(tree.path("work/protected"))
		.expect("write denial");
	let (plan, _) = prepare(&spec, guard);
	assert!(!plan.enforced().contains(Capability::IpcRestrict));
	assert!(caveat(&plan).is_some(), "{:?}", plan.caveats());
	assert_works("the known gap", &run(&spec, guard));
	assert!(received(&mut reader));
}

/// A denial of the whole grant is a mount over it, which leaves no rule.
#[test]
fn live_bubblewrap_a_protected_grant_refuses_its_pipes() {
	if !available() {
		return;
	}
	let guard = PipeGuard::detect();
	let tree = Tree::new();
	fs::create_dir(tree.path("work/approved")).expect("folder");
	let mut denied = tree.pipe("work/pipe");
	let mut approved = tree.pipe("work/approved/pipe");
	let mut spec = tree.spec(&format!(
		"printf '{MESSAGE}' > approved/pipe && : > approved/file && printf '{MESSAGE}' > pipe"
	));
	spec.deny_write(tree.path("work")).expect("write denial");
	spec
		.allow_write_override(tree.path("work/approved"))
		.expect("approved write");
	let (plan, _) = prepare(&spec, guard);
	assert_eq!(plan.enforced().contains(Capability::IpcRestrict), guard.blocks());
	let output = run(&spec, guard);
	assert_eq!(received(&mut denied), !guard.blocks(), "{output:?}");
	assert_eq!(output.status.success(), !guard.blocks(), "{output:?}");
	assert!(received(&mut approved), "{output:?}");
	assert!(tree.path("work/approved/file").exists(), "{output:?}");
}

/// Programs write the shared memory of the sandbox, and rules add up.
#[test]
fn live_bubblewrap_a_pipe_of_an_approved_read_in_shared_memory_stays_open() {
	if !available() {
		return;
	}
	let guard = PipeGuard::detect();
	let tree = Tree::new();
	let shared = tempfile::tempdir_in("/dev/shm").expect("shared memory");
	let pipe = shared.path().join("pipe");
	let mut reader = tree.pipe(pipe.to_str().expect("text"));
	let mut spec = tree.spec(&format!("printf '{MESSAGE}' > '{}'", pipe.display()));
	spec
		.allow_read_override(shared.path())
		.expect("approved read");
	let (plan, _) = prepare(&spec, guard);
	assert!(!plan.enforced().contains(Capability::IpcRestrict));
	assert!(caveat(&plan).is_some(), "{:?}", plan.caveats());
	assert_works("the known gap", &run(&spec, guard));
	assert!(received(&mut reader));
}

/// What the plan says about local IPC.
fn caveat(plan: &Plan) -> Option<&str> {
	plan
		.caveats()
		.iter()
		.find(|caveat| caveat.capability == Some(Capability::IpcRestrict))
		.map(|caveat| caveat.message.as_str())
}

#[test]
fn live_bubblewrap_without_landlock_runs_and_does_not_claim() {
	if !available() {
		return;
	}
	let tree = Tree::new();
	let mut reader = tree.pipe("visible/pipe");
	// Nothing here tolerates the missing capability, as for extension hosts.
	let spec = tree.spec(&format!("printf '{MESSAGE}' > \"$1/visible/pipe\""));
	let chosen = Runner::for_spec(&spec).expect("a backend on every kind of kernel");
	assert_eq!(chosen.backend(), Backend::Bubblewrap);
	for (abi, reason) in [(None, "no Landlock, or it is off"), (Some(1), "too old")] {
		let guard = PipeGuard::for_abi(abi);
		let (plan, _) = prepare(&spec, guard);
		assert!(!plan.enforced().contains(Capability::IpcRestrict), "{guard:?}");
		assert!(plan.conceded().contains(Capability::IpcRestrict), "{guard:?}");
		let said = caveat(&plan).expect("a caveat names the gap");
		assert!(said.contains(reason) && said.contains("are not blocked"), "{said}");
		assert_works(reason, &run(&spec, guard));
		assert!(received(&mut reader), "{guard:?}: the caveat is true");
	}
	let (plan, _) = prepare(&spec, PipeGuard::for_abi(Some(2)));
	assert!(plan.enforced().contains(Capability::IpcRestrict));
	assert!(plan.conceded().is_empty() && caveat(&plan).is_none(), "{:?}", plan.caveats());
}

/// The oldest kernels that qualify lack rights that newer ones have.
#[test]
fn live_bubblewrap_blocks_with_the_rights_of_an_older_kernel() {
	if !available() {
		return;
	}
	let PipeGuard::Blocks { abi: newest } = PipeGuard::detect() else {
		return;
	};
	let tree = Tree::new();
	let mut reader = tree.pipe("visible/pipe");
	let work = "rm -rf a b && mkdir a b && echo x > a/x && mv a/x b/x && ln b/x a/y && : > b/x";
	for abi in 2..=newest {
		let guard = PipeGuard::for_abi(Some(abi));
		let spec = tree.spec(&format!("{work} && ! printf x 2>/dev/null > \"$1/visible/pipe\""));
		assert_works(&format!("ABI {abi}"), &run(&spec, guard));
		assert!(!received(&mut reader), "ABI {abi}");
	}
}

/// A launch that claims the guard and cannot have it does not start.
#[test]
fn live_bubblewrap_a_guard_that_fails_starts_nothing() {
	if !available() {
		return;
	}
	let tree = Tree::new();
	let spec = tree.spec("touch started");
	let (_, prepared) = prepare(&spec, PipeGuard::for_abi(Some(3)));
	let command = prepared.command().expect("command");
	let arguments = command.get_args().map(OsString::from).collect::<Vec<_>>();
	let at = arguments
		.iter()
		.position(|argument| argument == "--write-view")
		.expect("the policy is handed over");
	let launch = |arguments: &[OsString]| {
		Command::new(command.get_program())
			.args(arguments)
			.current_dir(tree.path("work"))
			.output()
			.expect("launch")
	};
	let mut altered = arguments.clone();
	altered[at + 2].push("x");
	let mut too_old = arguments.clone();
	too_old[at + 1] = "1".into();
	let mut cut = arguments.clone();
	cut.truncate(at + 2);
	for broken in [altered, too_old, cut] {
		let output = launch(&broken);
		assert!(!output.status.success(), "{output:?}");
		assert!(!tree.path("work/started").exists(), "{output:?}");
	}
	// On a kernel without Landlock this is the failure itself.
	let output = launch(&arguments);
	let works = PipeGuard::detect().blocks();
	assert_eq!(output.status.success(), works, "{output:?}");
	assert_eq!(tree.path("work/started").exists(), works, "{output:?}");
}

/// The shell opens redirections before the sandbox exists, outside its mounts.
#[test]
fn live_bubblewrap_inherited_files_open_again_by_name() {
	if !available() {
		return;
	}
	let guard = PipeGuard::detect();
	let tree = Tree::new();
	fs::write(tree.path("visible/in"), "input\n").expect("input");
	let script = "cat /dev/stdin; echo out >> /dev/stdout; echo err >> /dev/stderr; echo both | \
	              tee -a /dev/stderr; cat <<-END\n\there\n\tEND\n\techo x 2>/dev/null >> \
	              /dev/stdin; :";
	let append = |name: &str| {
		OpenOptions::new()
			.create(true)
			.append(true)
			.open(tree.path(name))
			.expect("output")
	};
	let output = prepare(&tree.spec(script), guard)
		.1
		.command()
		.expect("command")
		.stdin(File::open(tree.path("visible/in")).expect("input"))
		.stdout(append("visible/out"))
		.stderr(append("visible/err"))
		.status()
		.expect("launch");
	let read = |name: &str| fs::read_to_string(tree.path(name)).expect("written");
	assert_eq!(read("visible/err"), "err\nboth\n");
	assert_eq!(read("visible/out"), "input\nout\nboth\nhere\n");
	assert!(output.success());
	// What came in for reading does not become writable by its name.
	if guard.blocks() {
		assert_eq!(read("visible/in"), "input\n");
	}
}

/// A terminal of the host as standard streams, as in an interactive session.
#[test]
fn live_bubblewrap_an_inherited_terminal_works_by_name() {
	if !available() {
		return;
	}
	let tree = Tree::new();
	let script = "test -t 0 && test -t 1 && echo by-name > /dev/stdout && echo by-error > \
	              /dev/stderr && stty -a > /dev/null && head -n 1 /dev/stdin";
	let command = prepare(&tree.spec(script), PipeGuard::detect())
		.1
		.command()
		.expect("command");
	let mut driver = Command::new("python3");
	driver
		.args(["-c", TERMINAL])
		.arg(command.get_program())
		.args(command.get_args())
		.current_dir(tree.path("work"));
	let output = driver.output().expect("python3");
	assert_works("terminal", &output);
	let seen = String::from_utf8_lossy(&output.stdout);
	for part in ["by-name", "by-error", "typed-line"] {
		assert!(seen.contains(part), "{part}: {seen}");
	}
}

/// Runs its arguments on a new terminal, types a line, and ends as they do.
const TERMINAL: &str = r#"
import os, pty, sys
pid, terminal = pty.fork()
if pid == 0:
    os.execv(sys.argv[1], sys.argv[1:])
os.write(terminal, b"typed-line\n")
seen = b""
while True:
    try:
        part = os.read(terminal, 4096)
    except OSError:
        break
    if not part:
        break
    seen += part
os.write(1, seen)
sys.exit(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]))
"#;

/// Job control on a terminal that the command makes itself.
const JOBS: &str = r#"
import os, pty, signal, sys
pid, terminal = pty.fork()
if pid == 0:
    os.environ["PS1"] = "next> "
    os.execvp("bash", ["bash", "--norc", "--noprofile", "--noediting", "-i"])
seen = b""
def late(*_):
    sys.exit(f"nothing more after {seen}")
signal.signal(signal.SIGALRM, late)
signal.alarm(20)
def say(text, until):
    global seen
    os.write(terminal, text)
    while until not in seen:
        seen += os.read(terminal, 4096)
    seen = seen.split(until, 1)[1]
say(b"stty -echo; echo up-$((1+1))\n", b"up-2")
say(b"echo tty-$((2+2)) > /dev/tty\n", b"tty-4")
say(b"sh -c 'echo run-$((3+3)); exec cat'\n", b"run-6")
say(b"\x03", b"next> ")  # what is typed with it would be thrown away
say(b"echo rc-$?-\n", b"rc-130-")
say(b"sh -c 'echo run-$((4+4)); exec cat'\n", b"run-8")
say(b"\x1a", b"Stopped")
say(b"fg\n", b"cat")
say(b"front-line\n", b"front-line")  # `cat` answers, so it is in front again
say(b"\x03", b"next> ")
say(b"echo rc-$?-\n", b"rc-130-")
say(b"cat & kill $!; wait $!; echo gone-$((5+5))\n", b"gone-10")
os.write(terminal, b"exit 0\n")
assert os.waitpid(pid, 0)[1] == 0
"#;

const PYTHON: &str = r#"
import ctypes, multiprocessing as mp, os, select, sqlite3, struct, subprocess, sys
from multiprocessing import shared_memory
def square(value):
    return value * value
def add(lock, total):
    with lock:
        total.value += 1
if __name__ == "__main__":
    for method in ("fork", "spawn"):
        context = mp.get_context(method)
        pool = context.Pool(3)
        assert pool.map(square, range(5)) == [0, 1, 4, 9, 16]
        pool.close(); pool.join()  # `terminate` needs a signal, which the filter refuses
        lock, total = context.Lock(), context.Value("i", 0)
        workers = [context.Process(target=add, args=(lock, total)) for _ in range(4)]
        [worker.start() for worker in workers]
        [worker.join() for worker in workers]
        assert total.value == 4
    memory = shared_memory.SharedMemory(create=True, size=64)
    memory.buf[0] = 7
    memory.close(); memory.unlink()
    base = sqlite3.connect("base.db")
    assert base.execute("pragma journal_mode=wal").fetchone() == ("wal",)
    base.execute("create table t (x)"); base.commit()
    other = sqlite3.connect("base.db")
    other.execute("insert into t values (1)"); other.commit()
    assert base.execute("select count(*) from t").fetchone() == (1,)
    assert os.path.exists("base.db-wal") and os.path.exists("base.db-shm")
    libc = ctypes.CDLL(None, use_errno=True)
    watch = libc.inotify_init1(0)
    assert libc.inotify_add_watch(watch, b".", 0x100) >= 0
    open("seen", "w").close()
    assert select.select([watch], [], [], 30)[0] and b"seen" in os.read(watch, 4096)
    subprocess.run([sys.executable, "-m", "venv", "--without-pip", "venv"], check=True)
    subprocess.run(["venv/bin/python", "-c", "import sys; assert sys.prefix != sys.base_prefix"], check=True)
"#;

/// Ordinary work, each in a new folder, with the network as given: a signal to
/// another process needs it enabled.
const WORK: [(&str, NetworkMode, &str); 11] = [
	("shell", NetworkMode::Disabled, SHELL),
	("named pipes of its own", NetworkMode::Disabled, OWN_PIPES),
	("files", NetworkMode::Disabled, FILES),
	("python", NetworkMode::Disabled, "python3 python.py"),
	("job control", NetworkMode::Enabled, "python3 jobs.py"),
	("timeouts and signals", NetworkMode::Enabled, SIGNALS),
	("git", NetworkMode::Disabled, GIT),
	("compiler and make", NetworkMode::Disabled, MAKE),
	("cargo", NetworkMode::Disabled, CARGO),
	("node, where it is installed", NetworkMode::Disabled, NODE),
	("a user namespace, where the host allows one", NetworkMode::Disabled, NAMESPACE),
];

const SHELL: &str = r#"set -e
test "$(seq 1 1000 | sort -rn | head -n 1)" = 1000
echo x > /dev/null
echo y 2>&1 >/dev/null | wc -l
dd if=/dev/zero of=zeros bs=4096 count=2 2>/dev/null
if echo z 2>/dev/null > /dev/full; then exit 1; fi
test "$(cat <<END
here
END
)" = here
sh -c 'echo 700 > /proc/self/oom_score_adj; test "$(cat /proc/self/oom_score_adj)" = 700'
"#;

const OWN_PIPES: &str = r#"set -e
for at in . /dev/shm; do
	mkfifo $at/own
	echo hi > $at/own &
	test "$(cat $at/own)" = hi
	wait
	rm $at/own
done
"#;

const FILES: &str = r"set -e
mkdir a b
echo 1 > a/x
mv a/x b/y
ln b/y a/z
ln -s ../b/y a/l
mv b c
: > c/y
truncate -s 9 c/y
chmod 600 c/y
touch -d yesterday c/y
rm -r a c
";

const SIGNALS: &str = r"
timeout 0.1 sleep 60
test $? = 124 || exit 1
sleep 60 &
kill $!
wait $!
test $? = 143
";

const GIT: &str = r"set -e
export HOME=$PWD GIT_AUTHOR_NAME=a GIT_AUTHOR_EMAIL=a@b
export GIT_COMMITTER_NAME=a GIT_COMMITTER_EMAIL=a@b
git init -q -b main r
cd r
echo 1 > f; git add f; git commit -qm 1
git checkout -qb x
echo 2 > g; git add g; git commit -qm 2
git checkout -q main
git merge -q --no-ff -m m x
echo 3 > f; git stash -q; git stash pop -q
git worktree add -q ../w x
git gc -q
git fsck
git clone -q . ../c
git -C ../c log --oneline
";

const MAKE: &str = r#"set -e
for n in 1 2 3 4 5 6; do echo "int f$n(void) { return $n; }" > f$n.c; done
echo 'int f1(void); int main(void) { return f1() - 1; }' > main.c
printf 'main: main.o f1.o f2.o f3.o f4.o f5.o f6.o\n\tcc -pipe -o $@ $^\n' > Makefile
printf '%%.o: %%.c\n\tcc -c -o $@ $<\n' >> Makefile
make -j4
./main
ld -r -o all.o f1.o f2.o
cc -shared -fPIC -o lib.so f3.c
"#;

const CARGO: &str = r#"set -e
export CARGO_HOME=$PWD/home CARGO_TARGET_DIR=$PWD/target CARGO_INCREMENTAL=1
mkdir -p p/src m/src
cat > m/Cargo.toml <<END
[package]
name = "m"
version = "0.1.0"
edition = "2021"
[lib]
proc-macro = true
END
cat > m/src/lib.rs <<END
#[proc_macro]
pub fn two(_: proc_macro::TokenStream) -> proc_macro::TokenStream { "2".parse().unwrap() }
END
cat > p/Cargo.toml <<END
[package]
name = "p"
version = "0.1.0"
edition = "2021"
[dependencies]
m = { path = "../m" }
[workspace]
END
cat > p/src/main.rs <<END
fn main() { assert_eq!(m::two!(), 2); println!("one"); }
END
cd p
test "$(cargo run -q --offline)" = one
echo 'fn main() { println!("two"); }' > src/main.rs
test "$(cargo run -q --offline)" = two
ls $CARGO_TARGET_DIR/debug/incremental
cargo test -q --offline
"#;

const NODE: &str = r#"
command -v node >/dev/null || exit 0
node -e "const c = require('child_process');
c.execFileSync('/bin/echo', ['x']);
c.spawn('/bin/cat', {stdio: ['pipe', 'inherit', 'inherit']}).stdin.end('y')"
"#;

const NAMESPACE: &str = r#"
unshare -U true 2>/dev/null || exit 0
test "$(unshare -Ur id -u)" = 0
"#;

#[test]
fn live_bubblewrap_ordinary_work_goes_on() {
	if !available() {
		return;
	}
	let toolchain = Path::new(env!("CARGO")).parent().expect("toolchain");
	let path = std::env::var("PATH").expect("PATH");
	let path = format!("{}:{path}", toolchain.display());
	let mut failed = Vec::new();
	for (name, network, script) in WORK {
		for guard in [PipeGuard::Absent, PipeGuard::detect()] {
			let tree = Tree::new();
			fs::write(tree.path("work/python.py"), PYTHON).expect("program");
			fs::write(tree.path("work/jobs.py"), JOBS).expect("program");
			let mut spec = tree.spec(script);
			spec.set_network(network);
			spec.env_set("PATH", &path);
			if network == NetworkMode::Enabled {
				spec.tolerate_missing(Capability::IpcRestrict);
			}
			let output = run(&spec, guard);
			if !output.status.success() {
				failed.push(format!(
					"{name} with {guard:?}: {}\n{}",
					output.status,
					String::from_utf8_lossy(&output.stderr)
				));
			}
		}
	}
	assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// What Chromium's zygote does before it runs a renderer: new user, PID and
/// network namespaces, its identity mapped, a helper that shares its file
/// system view and puts it in an empty directory, and no capabilities left.
const BROWSER: &str = r#"
import ctypes, os, platform, signal, sys
libc = ctypes.CDLL(None, use_errno=True)
CLONE, CAPSET = (56, 126) if platform.machine() == "x86_64" else (220, 91)
USER, PID, NET, FS = 0x10000000, 0x20000000, 0x40000000, 0x200
uid, gid = os.getuid(), os.getgid()
def clone(flags):
    made = libc.syscall(CLONE, ctypes.c_ulong(flags | signal.SIGCHLD), None, None, None, None)
    if made < 0:
        sys.exit(f"clone {flags:x}: {os.strerror(ctypes.get_errno())}")
    return made
def ended(pid):
    return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
def renderer():
    for name, text in (("setgroups", "deny"), ("uid_map", f"{uid} {uid} 1"), ("gid_map", f"{gid} {gid} 1")):
        with open(f"/proc/self/{name}", "w") as file:
            file.write(text)
    assert os.getpid() == 1 and os.getuid() == uid
    ours, theirs = os.pipe()
    shared = os.memfd_create("shared")
    # The directory of a process that has ended is empty.
    helper = clone(FS)
    if helper == 0:
        os.chroot("/proc/self/fdinfo"); os.chdir("/"); os._exit(0)
    assert ended(helper) == 0
    assert libc.syscall(CAPSET, (ctypes.c_uint32 * 2)(0x20080522, 0), (ctypes.c_uint32 * 6)()) == 0
    for attempt in (lambda: os.chroot("/"), lambda: open("/etc/passwd"), lambda: os.listdir("/proc")):
        try:
            attempt()
        except OSError:
            continue
        raise AssertionError("the renderer still reaches the file system")
    child = os.fork()
    if child == 0:
        os.write(theirs, b"page"); os.ftruncate(shared, 4096); os._exit(0)
    assert os.read(ours, 4) == b"page" and ended(child) == 0 and os.fstat(shared).st_size == 4096
zygote = clone(USER | PID | NET)
if zygote == 0:
    try:
        renderer()
    except BaseException as error:
        os.write(2, repr(error).encode()); os._exit(1)
    os._exit(0)
assert ended(zygote) == 0
"#;

#[test]
fn live_bubblewrap_the_namespaces_of_a_browser_work_under_the_guard() {
	if !available() {
		return;
	}
	let tree = Tree::new();
	fs::write(tree.path("work/browser.py"), BROWSER).expect("program");
	for network in [NetworkMode::Disabled, NetworkMode::Enabled] {
		let mut spec = tree.spec("python3 browser.py");
		spec.set_network(network);
		spec.tolerate_missing(Capability::IpcRestrict);
		let without = run(&spec, PipeGuard::Absent);
		if String::from_utf8_lossy(&without.stderr).starts_with("clone 70000000") {
			// This host allows no nested user namespace at all.
			assert!(std::env::var_os("OMP_REQUIRE_LIVE_LANDLOCK").is_none(), "{without:?}");
			return;
		}
		assert_works("without the guard", &without);
		assert_works("with the guard", &run(&spec, PipeGuard::detect()));
	}
}

/// The price of the guard: a Landlock domain refuses every mount, also in a
/// user namespace of the program's own. The plan names it.
#[test]
fn live_bubblewrap_a_nested_sandbox_cannot_mount_under_the_guard() {
	if !available() {
		return;
	}
	let tree = Tree::new();
	let spec = tree.spec("bwrap --unshare-user --ro-bind / / /bin/true");
	let without = run(&spec, PipeGuard::Absent);
	if !without.status.success() {
		// This host allows no nested user namespace at all.
		assert!(std::env::var_os("OMP_REQUIRE_LIVE_LANDLOCK").is_none(), "{without:?}");
		return;
	}
	let guard = PipeGuard::detect();
	let output = run(&spec, guard);
	assert_eq!(output.status.success(), !guard.blocks(), "{output:?}");
	let named = prepare(&spec, guard)
		.0
		.caveats()
		.iter()
		.any(|caveat| caveat.message.as_str().contains("cannot mount"));
	assert_eq!(named, guard.blocks());
}

#[test]
#[ignore = "a measurement: run it alone, with --run-ignored only --no-capture"]
fn measure_the_cost_of_each_command() {
	const ROUNDS: usize = 300;

	let tree = Tree::new();
	let spec = tree.spec("exit 0");
	let guards = [PipeGuard::Absent, PipeGuard::detect()];
	let prepared = guards.map(|guard| prepare(&spec, guard).1);
	let mut taken = [Vec::new(), Vec::new()];
	// In turn, so that a change of the machine's load reaches both alike.
	for _ in 0..ROUNDS {
		for (sandbox, taken) in prepared.iter().zip(&mut taken) {
			let mut command = sandbox.command().expect("command");
			let start = Instant::now();
			assert!(command.status().expect("launch").success());
			taken.push(start.elapsed());
		}
	}
	for (guard, mut taken) in guards.into_iter().zip(taken) {
		taken.sort();
		println!("{guard:?}: median {:?}, p95 {:?}", taken[ROUNDS / 2], taken[ROUNDS * 95 / 100]);
	}
}
