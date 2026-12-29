//! A differential property: a script does the same behind a launcher as without
//! one.
//!
//! Each case is a small script from the grammar below. It runs twice, each time
//! in a fresh copy of the same directory: once plainly, and once behind the
//! launcher, where the shell seals descriptors and, on Linux, replaces a file
//! opened for reading by a copy. The run without a launcher says what is right.
//! One test has a launcher that only wraps, the other a sandbox of the system.
//!
//! The comparison ignores nothing but the path of the temporary directory. What
//! differs on purpose, or is not the same in two runs of one script, is left
//! out of the grammar instead:
//!
//! - Directories, terminals and devices as descriptors: a command behind a
//!   launcher is refused them.
//! - Closing descriptors 0 to 2: the command then gets the stream of this test
//!   process, which can be a terminal.
//! - Writing an input file, or opening an output file for longer than one
//!   command: the copy keeps the contents of the moment it was opened.
//! - Descriptors that a caller of the shell opened: those are copied for each
//!   launch, and the copies do not share an offset. So standard input is
//!   `/dev/null`.
//! - Files above 1 GiB: they are refused, not copied.
//! - Programs that are missing or named without their path, and `exec -a`: the
//!   launcher reports a missing program itself and cannot pass on `argv[0]`,
//!   which programs put in their messages.
//! - `/dev/fd/N` in a program's arguments where the script did not open `N`:
//!   without a launcher the host's own descriptors are not sealed off.
//! - `wc -c`: for a file it may seek by the block size of the file system
//!   instead of reading, and a copy can have another block size.
//! - Background jobs and process substitutions that nothing waits for, and two
//!   that run at the same time: what each leaves of a shared file, and whose
//!   output comes first, is a matter of timing. So the shell waits for a job
//!   before it goes on, and what a substitution writes is read to its end,
//!   which comes when the substitution is over.
//! - Coprocesses: the shell can only wait for one, which is a job like any
//!   other, or talk to it line by line, which programs that read ahead undo.

use std::{
	borrow::Cow,
	collections::BTreeMap,
	env,
	ffi::{OsStr, OsString},
	fs,
	io::{Read as _, Seek as _, Write as _},
	path::Path,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
		mpsc,
	},
	thread,
	time::Duration,
};

use proptest::{
	prelude::*,
	test_runner::{Config, RngSeed, TestError, TestRunner},
};

use super::EnvWrapper;
use crate::{
	Shell, SourceInfo, SpawnObserver, SpawnWrapper, builtins, openfiles, openfiles::OpenFiles,
};

/// Cases of a run that does not set `PROPTEST_CASES`.
const DEFAULT_CASES: u32 = 64;
/// The same behind a real sandbox.
const SANDBOX_CASES: u32 = 24;
/// Every script ends by construction, so one that takes this long hangs.
const TIME_LIMIT: Duration = Duration::from_secs(20);
/// The same behind a real sandbox, where each program starts slowly.
const SANDBOX_TIME_LIMIT: Duration = Duration::from_secs(60);
/// nextest stops a test after four minutes; a failure must be reported before.
const SHRINK_TIME_MS: u32 = 90_000;
/// One byte more than the shell copies into memory (`COPY_LIMIT`).
const LARGE: u64 = (64 << 20) + 1;
/// What the file `rw`, the only one opened with `<>`, holds at first.
const READ_WRITE: &str = "alpha\nbeta\ngamma\ndelta\n";

/// A command that reads standard input, or descriptor 7 where it is `numbered`.
#[derive(Clone, Copy, Debug)]
struct Reader {
	command:     &'static str,
	/// For a builtin, the command that shows what it read.
	then:        &'static str,
	numbered:    bool,
	/// Reads more than it uses and seeks back, which works on a file only. What
	/// it leaves in a pipe is unspecified, so it never reads a pipe that another
	/// command goes on reading.
	reads_ahead: bool,
}

const fn program(command: &'static str) -> Reader {
	Reader { command, then: "", numbered: false, reads_ahead: false }
}

const fn reads_ahead(command: &'static str) -> Reader {
	Reader { reads_ahead: true, ..program(command) }
}

const fn builtin(command: &'static str, then: &'static str) -> Reader {
	Reader { then, ..program(command) }
}

const fn numbered(reader: Reader) -> Reader {
	Reader { numbered: true, ..reader }
}

const SHOW_READ: &str = "echo \"read $? [$a]\"";
const SHOW_MAPPED: &str = "echo \"mapped $? [${m[*]}]\"";
/// Reads one line and not a byte more, from a pipe too.
const READ_LINE: Reader = builtin("read -r a", SHOW_READ);

const READERS: &[Reader] = &[
	READ_LINE,
	reads_ahead("/usr/bin/head -n 1"),
	program("/bin/cat"),
	reads_ahead("/usr/bin/head -n 2"),
	reads_ahead("/usr/bin/head -c 3"),
	program("/usr/bin/wc"),
	program("/usr/bin/wc -l"),
	program("/usr/bin/cksum"),
	program("/usr/bin/tail -n 2"),
	program("/bin/sh -c 'read -r l; printf \"sh [%s]\\n\" \"$l\"'"),
	numbered(program("/bin/cat /dev/fd/7")),
	numbered(reads_ahead(
		"/bin/sh -c 'read -r l <&7; printf \"sh [%s]\\n\" \"$l\"; /usr/bin/head -n 1 <&7'",
	)),
	builtin("read -r -n 3 a", SHOW_READ),
	builtin("read -r -d '' a", SHOW_READ),
	numbered(builtin("read -r -u 7 a", SHOW_READ)),
	builtin("mapfile -n 1 m", SHOW_MAPPED),
	builtin("mapfile -t m", SHOW_MAPPED),
	numbered(builtin("mapfile -n 2 -u 7 m", SHOW_MAPPED)),
];

/// Those that take one line of a file, whatever its size.
const LINE_READERS: &[Reader] = &[
	READ_LINE,
	reads_ahead("/usr/bin/head -n 1"),
	program("/bin/sh -c 'read -r l; printf \"sh [%s]\\n\" \"$l\"'"),
	builtin("mapfile -n 1 m", SHOW_MAPPED),
];

/// Later stages of a pipeline. Each reads its input to the end, so that the
/// stage before it is never stopped halfway by a closed pipe: how much that one
/// had read of a shared file would be a matter of timing. This excludes `head`,
/// and commands that do not read at all. None writes to standard error or opens
/// a file, which would race with the first stage.
const FILTERS: &[&str] = &[
	"/bin/cat",
	"/usr/bin/wc",
	"/usr/bin/wc -l",
	"/usr/bin/cksum",
	"/usr/bin/tail -n 2",
	"{ read -r b; echo \"first [$b]\"; /bin/cat; }",
	"(mapfile -n 1 n; echo \"first [${n[0]}]\"; /usr/bin/wc)",
	"while read -r b; do echo \"piped [$b]\"; done",
	"while read -r b; do /bin/echo piped; done",
	"/bin/sh -c 'read -r l; printf \"sh [%s]\\n\" \"$l\"; exec /bin/cat'",
	"echo \"got $(read -r b; echo \"[$b]\"; /bin/cat)\"",
	"{ s=$(read -r b; echo \"[$b]\"); echo \"got $s\"; /bin/cat; }",
	"while s=$(read -r b && echo \"[$b]\"); do echo \"got $s\"; done",
];

/// Commands that do not read.
const PRINTERS: &[&str] = &[
	"echo word",
	"/bin/echo word",
	"printf '%s\\n' one two",
	"echo \"seen [$a]\"",
	"/bin/echo \"seen [$a]\"",
	"/bin/sh -c 'echo out; echo err >&2; exit 3'",
	"/bin/cat missing",
];

/// Descriptors 3 and 4 read the inputs, often through one shared offset; 5
/// writes an output file, and 6 reads and writes `rw`. Descriptor 9 is never
/// opened.
const PROLOGUES: &[&str] = &[
	"exec 3<in1 4<&3 5>out1 6<>rw",
	"exec 3<in1 4<in2 5>>out2 6<>rw",
	"exec 3<in1 4</dev/fd/3 5>out2 6<>rw",
	"exec 3<in1 4<&3",
	":",
];

const EXEC_INPUTS: &[&str] = &[
	"exec 4<&3",
	"exec 3<&4",
	"exec 4</dev/fd/3",
	"exec 3<in1",
	"exec 4<in2",
	"exec 3<in2 4<&3",
	"exec 6<>rw",
	"exec 3<&-",
	"exec 4<&-",
];

const EXEC_OUTPUTS: &[&str] = &["exec 5>out1", "exec 5>>out1", "exec 5>>out2", "exec 5>&-"];

/// Never `rw`: a command that copies its input there could feed itself forever.
const SINKS: &[&str] = &["", " >out1", " >>out1", " >>out2", " >&5", " >&2"];
/// Those of a pipeline. Descriptor 5 may be closed: then the last stage does
/// not start, and the closed pipe stops the first one halfway (see
/// [`FILTERS`]).
const PIPELINE_SINKS: &[&str] = &["", " >out1", " >>out1", " >>out2", " >&2"];
/// The sink that only a command that does not read may have.
const READ_WRITE_SINK: &str = " >&6";
const ERROR_SINKS: &[&str] = &["", " 2>&1", " 2>err", " 2>>err"];

const MISSING: &str = "<missing";
/// Open descriptors, which a loop's condition may read again and again. A path
/// there would open the file anew for each round, and the loop would not end.
const DESCRIPTORS: &[&str] = &["<&3", "<&4", "<&6", "<&9"];

/// Where a command reads from.
#[derive(Clone, Debug)]
enum Source {
	/// The standard input of the place it is in.
	Inherited,
	Redirect(&'static str),
	Document(Vec<String>),
	Word(String),
}

/// Where a command writes to.
#[derive(Clone, Copy, Debug)]
struct Output {
	sink:         &'static str,
	errors:       &'static str,
	/// `2>&1 >out` and `>out 2>&1` differ.
	errors_first: bool,
}

#[derive(Clone, Copy, Debug)]
enum Shape {
	Group,
	Subshell,
	Function,
	/// A background job that the shell waits for.
	Job,
}

/// How the first stage of a pipeline passes on what it writes.
#[derive(Clone, Copy, Debug)]
enum Joint {
	/// `first | filter`
	Pipe,
	/// `filter < <(first)`
	Input,
	/// `first > >(filter)`, with a pipe behind it whose reader waits until the
	/// filter is over.
	Output,
}

#[derive(Clone, Debug)]
enum First {
	Command(Reader, Source),
	Group(Vec<Statement>),
}

#[derive(Clone, Debug)]
enum LoopInput {
	/// `while read -r a <&3; do …; done`
	Condition(&'static str),
	/// `while read -r a; do …; done <in1`
	Loop(Source),
}

#[derive(Clone, Debug)]
enum Statement {
	Read {
		reader: Reader,
		source: Source,
		exec:   bool,
		output: Output,
	},
	Print {
		command: &'static str,
		output:  Output,
	},
	ExecInput(&'static str),
	ExecOutput(&'static str),
	/// Reads an output file back, in one command, at the top level only: there
	/// no open group or loop can write the file it reads.
	ReadBack(&'static str),
	Block {
		shape:  Shape,
		body:   Vec<Self>,
		source: Source,
		/// Opens `in2` as descriptor 3 for the block only.
		shadow: bool,
		output: Output,
	},
	Loop {
		input:  LoopInput,
		body:   Vec<Self>,
		output: Output,
	},
	Pipeline {
		first:   First,
		joint:   Joint,
		filters: Vec<&'static str>,
		sink:    &'static str,
	},
	Substitution {
		readers: Vec<(Reader, Source)>,
		output:  Output,
	},
}

/// What the surroundings of a statement forbid.
#[derive(Clone, Copy, Default)]
struct Place {
	/// Standard input is a pipe.
	piped:  bool,
	/// In a loop, which must end: no loop in it, which would only take time, no
	/// `exec` that opens the file it reads anew, no write that makes `rw`
	/// longer.
	looped: bool,
	/// In the first stage of a pipeline: what it writes goes to the pipe, errors
	/// too, because the last stage writes elsewhere at the same time.
	staged: bool,
}

impl Place {
	/// The place in a body that reads `source`.
	const fn reading(self, source: &Source) -> Self {
		let piped = match source {
			Source::Inherited => self.piped,
			Source::Redirect(_) => false,
			Source::Document(_) | Source::Word(_) => true,
		};
		Self { piped, ..self }
	}
}

impl Output {
	fn sink(self, place: Place) -> &'static str {
		if place.staged || (place.looped && self.sink == READ_WRITE_SINK) {
			""
		} else {
			self.sink
		}
	}

	const fn errors(self, place: Place) -> &'static str {
		if place.staged { "" } else { self.errors }
	}

	fn redirections(self, place: Place) -> String {
		let (sink, errors) = (self.sink(place), self.errors(place));
		if self.errors_first {
			std::format!("{errors}{sink}")
		} else {
			std::format!("{sink}{errors}")
		}
	}
}

/// The text of a script while it is put together.
#[derive(Default)]
struct Script {
	text:      String,
	/// Here-documents that start after the current line.
	documents: Vec<String>,
	functions: usize,
}

impl Script {
	fn line(&mut self, line: &str) {
		self.text.push_str(line);
		self.text.push('\n');
		for document in self.documents.drain(..) {
			self.text.push_str(&document);
		}
	}

	/// The redirection that opens `source` as descriptor `fd`, or as standard
	/// input when `fd` is empty.
	fn input(&mut self, source: &Source, fd: &str, place: Place) -> String {
		match source {
			Source::Inherited if fd.is_empty() => String::new(),
			Source::Inherited => std::format!(" {fd}<&0"),
			// The message names the temporary directory. In a pipeline a later
			// stage could compute a checksum of it, which no comparison undoes.
			Source::Redirect(MISSING) if place.staged => std::format!(" {fd}<&9"),
			Source::Redirect(redirect) => std::format!(" {fd}{redirect}"),
			Source::Document(lines) => {
				let mut document = String::new();
				for line in lines {
					document.push_str(line);
					document.push('\n');
				}
				document.push_str("EOF\n");
				self.documents.push(document);
				std::format!(" {fd}<<EOF")
			},
			Source::Word(word) => std::format!(" {fd}<<<'{word}'"),
		}
	}

	/// A command that reads `source`, and what it is followed by.
	fn read(&mut self, reader: Reader, source: &Source, place: Place) -> (String, &'static str) {
		let shared_pipe = place.piped && matches!(source, Source::Inherited);
		let reader = if reader.reads_ahead && shared_pipe {
			READ_LINE
		} else {
			reader
		};
		let input = self.input(source, if reader.numbered { "7" } else { "" }, place);
		(std::format!("{}{input}", reader.command), reader.then)
	}

	fn body(&mut self, statements: &[Statement], place: Place) {
		for statement in statements {
			self.statement(statement, place);
		}
	}

	fn statement(&mut self, statement: &Statement, place: Place) {
		match statement {
			Statement::Read { reader, source, exec, output } => {
				let (command, then) = self.read(*reader, source, place);
				if !then.is_empty() {
					let (sink, errors) = (output.sink(place), output.errors(place));
					self.line(&std::format!("{command}{errors}; {then}{sink}"));
				} else if *exec {
					let redirections = output.redirections(place);
					self.line(&std::format!("(exec {command}{redirections})"));
				} else {
					let redirections = output.redirections(place);
					self.line(&std::format!("{command}{redirections}"));
				}
			},
			Statement::Print { command, output } => {
				let redirections = output.redirections(place);
				self.line(&std::format!("{command}{redirections}"));
			},
			Statement::ExecInput(_) if place.looped => self.line(":"),
			Statement::ExecOutput(_) if place.looped || place.staged => self.line(":"),
			Statement::ExecInput(command)
			| Statement::ExecOutput(command)
			| Statement::ReadBack(command) => self.line(command),
			Statement::Block { shape, body, source, shadow, output } => {
				let inside = place.reading(source);
				let mut redirections = self.input(source, "", place);
				let documents = std::mem::take(&mut self.documents);
				if *shadow {
					redirections.push_str(" 3<in2");
				}
				redirections.push_str(&output.redirections(place));
				match shape {
					Shape::Group => {
						self.line("{");
						self.body(body, inside);
						self.documents = documents;
						self.line(&std::format!("}}{redirections}"));
					},
					Shape::Subshell => {
						self.line("(");
						self.body(body, inside);
						self.documents = documents;
						self.line(&std::format!("){redirections}"));
					},
					Shape::Job => {
						// Without a redirection its standard input is `/dev/null`.
						let piped = inside.piped && !matches!(source, Source::Inherited);
						self.line("{");
						self.body(body, Place { piped, ..inside });
						self.documents = documents;
						self.line(&std::format!("}}{redirections} &"));
						self.line("wait");
					},
					Shape::Function => {
						self.functions += 1;
						let name = std::format!("f{}", self.functions);
						self.line(&std::format!("{name}() {{"));
						self.body(body, inside);
						self.line("}");
						self.documents = documents;
						self.line(&std::format!("{name}{redirections}"));
					},
				}
			},
			Statement::Loop { input, body, output } => {
				let redirect;
				let (condition, source) = match input {
					LoopInput::Condition(descriptor) => {
						redirect = Source::Redirect(descriptor);
						(Some(*descriptor), &redirect)
					},
					LoopInput::Loop(source) => (None, source),
				};
				if place.looped {
					let (command, then) = self.read(READ_LINE, source, place);
					self.line(&std::format!("{command}; {then}"));
					return;
				}
				let redirections = output.redirections(place);
				let (inside, tail) = if let Some(descriptor) = condition {
					self.line(&std::format!("while read -r a {descriptor}; do"));
					(place, redirections)
				} else {
					self.line("while read -r a; do");
					let input = self.input(source, "", place);
					(place.reading(source), std::format!("{input}{redirections}"))
				};
				let documents = std::mem::take(&mut self.documents);
				self.line("echo \"item [$a]\"");
				self.body(body, Place { looped: true, ..inside });
				self.documents = documents;
				self.line(&std::format!("done{tail}"));
			},
			Statement::Pipeline { first, joint, filters, sink } => {
				let (next, others) = filters.split_first().expect("a filter");
				let (head, mut tail) = match joint {
					Joint::Pipe => (String::new(), std::format!(" 2>&1 | {next}")),
					// The group makes the filter read the substitution in its expansions
					// too.
					Joint::Input => (std::format!("{{ {next}; }} < <("), String::from(" 2>&1)")),
					Joint::Output => {
						(String::from("{ "), std::format!(" > >({next}) 2>&1; }} | /bin/cat"))
					},
				};
				for filter in others {
					tail.push_str(" | ");
					tail.push_str(filter);
				}
				if !place.staged {
					tail.push_str(sink);
				}
				let staged = Place { staged: true, ..place };
				match first {
					First::Command(reader, source) => {
						// A here-document would have to start inside the substitution.
						let source = match (joint, source) {
							(Joint::Input, Source::Document(lines)) => Source::Word(lines.join(" ")),
							(_, source) => source.clone(),
						};
						let (command, _) = self.read(*reader, &source, staged);
						self.line(&std::format!("{head}{command}{tail}"));
					},
					First::Group(body) => {
						self.line(&std::format!("{head}{{"));
						self.body(body, staged);
						self.line(&std::format!("}}{tail}"));
					},
				}
			},
			Statement::Substitution { readers, output } => {
				let mut commands = Vec::new();
				for (reader, source) in readers {
					// A here-document would have to start inside the substitution.
					let source = match source {
						Source::Document(lines) => Source::Word(lines.join(" ")),
						source => source.clone(),
					};
					let (command, then) = self.read(*reader, &source, place);
					commands.push(command);
					if !then.is_empty() {
						commands.push(then.to_owned());
					}
				}
				let commands = commands.join("; ");
				let redirections = output.redirections(place);
				self.line(&std::format!("s=$({commands}); echo \"got $? [$s]\"{redirections}"));
			},
		}
	}
}

/// Shows the status of each statement and, at the end, what is left to read
/// through each descriptor, so that a wrong offset is always seen. The first
/// line starts a program in every script, so that no case is without one.
fn render(prologue: &str, statements: &[Statement]) -> String {
	let mut script = Script::default();
	script.line("/bin/echo start");
	script.line(prologue);
	for statement in statements {
		script.statement(statement, Place::default());
		script.line("echo \"status $?\"");
	}
	for descriptor in ["<&3", "<&4", "<&6"] {
		script.line(&std::format!("/bin/cat {descriptor}"));
	}
	script.text
}

#[derive(Clone, Debug)]
struct Input {
	contents: String,
	/// The size the file is extended to with a hole.
	size:     Option<u64>,
}

#[derive(Clone, Debug)]
struct Case {
	script: String,
	/// The files `in1` and `in2`.
	inputs: [Input; 2],
}

fn word() -> impl Strategy<Value = String> {
	"[a-z]{1,6}"
}

fn input() -> impl Strategy<Value = Input> {
	let line = prop_oneof![
		8 => "[a-z \\\\]{0,8}",
		1 => "[a-z]{0,3}\\x00[a-z]{0,3}",
		// Around the sizes of the buffers that programs read into.
		1 => ("[a-z]", 1000..9000_usize).prop_map(|(letter, count)| letter.repeat(count)),
	];
	(prop::collection::vec(line, 0..7), any::<bool>()).prop_map(|(lines, ends_line)| {
		let mut contents = lines.join("\n");
		if ends_line && !lines.is_empty() {
			contents.push('\n');
		}
		Input { contents, size: None }
	})
}

fn source() -> impl Strategy<Value = Source> {
	prop_oneof![
		3 => Just(Source::Inherited),
		6 => prop::sample::select(vec!["<&3", "<&4"]).prop_map(Source::Redirect),
		3 => prop::sample::select(vec!["<in1", "<in2", "<>rw", "<&6"]).prop_map(Source::Redirect),
		1 => prop::sample::select(vec!["<&9", MISSING]).prop_map(Source::Redirect),
		1 => prop::collection::vec(word(), 0..4).prop_map(Source::Document),
		1 => word().prop_map(Source::Word),
	]
}

fn output() -> impl Strategy<Value = Output> {
	(
		prop_oneof![2 => Just(""), 1 => prop::sample::select(SINKS)],
		prop_oneof![3 => Just(""), 1 => prop::sample::select(ERROR_SINKS)],
		any::<bool>(),
	)
		.prop_map(|(sink, errors, errors_first)| Output { sink, errors, errors_first })
}

fn reader() -> impl Strategy<Value = Reader> {
	prop::sample::select(READERS)
}

fn joint() -> impl Strategy<Value = Joint> {
	prop_oneof![2 => Just(Joint::Pipe), 1 => Just(Joint::Input), 1 => Just(Joint::Output)]
}

fn filters() -> impl Strategy<Value = Vec<&'static str>> {
	prop::collection::vec(prop::sample::select(FILTERS), 1..3)
}

fn simple_statement() -> impl Strategy<Value = Statement> {
	prop_oneof![
		8 => (reader(), source(), prop::bool::weighted(0.2), output()).prop_map(
			|(reader, source, exec, output)| Statement::Read { reader, source, exec, output }
		),
		1 => (prop::sample::select(PRINTERS), output())
			.prop_map(|(command, output)| Statement::Print { command, output }),
		1 => (prop::sample::select(PRINTERS), output()).prop_map(|(command, output)| {
			Statement::Print { command, output: Output { sink: READ_WRITE_SINK, ..output } }
		}),
		2 => prop::sample::select(EXEC_INPUTS).prop_map(Statement::ExecInput),
		1 => prop::sample::select(EXEC_OUTPUTS).prop_map(Statement::ExecOutput),
		2 => (prop::collection::vec((reader(), source()), 1..3), output())
			.prop_map(|(readers, output)| Statement::Substitution { readers, output }),
		2 => (reader(), source(), joint(), filters(), prop::sample::select(PIPELINE_SINKS))
			.prop_map(|(reader, source, joint, filters, sink)| Statement::Pipeline {
				first: First::Command(reader, source),
				joint,
				filters,
				sink,
			}),
	]
}

fn statement() -> impl Strategy<Value = Statement> {
	simple_statement().prop_recursive(2, 10, 3, |inner| {
		let body = prop::collection::vec(inner, 1..4).boxed();
		let shape =
			prop::sample::select(vec![Shape::Group, Shape::Subshell, Shape::Function, Shape::Job]);
		let loop_input = prop_oneof![
			prop::sample::select(DESCRIPTORS).prop_map(LoopInput::Condition),
			source().prop_map(LoopInput::Loop),
		];
		prop_oneof![
			4 => (shape, body.clone(), source(), prop::bool::weighted(0.2), output()).prop_map(
				|(shape, body, source, shadow, output)| Statement::Block {
					shape,
					body,
					source,
					shadow,
					output,
				}
			),
			3 => (loop_input, body.clone(), output())
				.prop_map(|(input, body, output)| Statement::Loop { input, body, output }),
			2 => (body, joint(), filters(), prop::sample::select(PIPELINE_SINKS)).prop_map(
				|(body, joint, filters, sink)| Statement::Pipeline {
					first: First::Group(body),
					joint,
					filters,
					sink,
				}),
		]
	})
}

fn small_case() -> impl Strategy<Value = Case> {
	let read_back = prop::sample::select(vec!["/bin/cat <out1", "/bin/cat <out2"]);
	let statement = prop_oneof![
		9 => statement(),
		1 => read_back.prop_map(Statement::ReadBack),
	];
	(prop::sample::select(PROLOGUES), prop::collection::vec(statement, 1..6), input(), input())
		.prop_map(|(prologue, statements, first, second)| Case {
			script: render(prologue, &statements),
			inputs: [first, second],
		})
}

/// A file that is copied to disk, not into memory. After its lines comes a
/// hole, so only a few statements that take a line each may read it before one
/// command takes the rest: a builtin would read the hole byte by byte.
fn large_case() -> impl Strategy<Value = Case> {
	let descriptor = prop::sample::select(vec!["<&3", "<&4"])
		.prop_map(Source::Redirect)
		.boxed();
	let reader = prop::sample::select(LINE_READERS);
	let statement = prop_oneof![
		3 => (reader.clone(), descriptor.clone(), any::<bool>(), output()).prop_map(
			|(reader, source, exec, output)| Statement::Read { reader, source, exec, output }
		),
		1 => (reader, descriptor, output()).prop_map(|(reader, source, output)| {
			Statement::Substitution { readers: vec![(reader, source)], output }
		}),
	];
	let prologue = prop::sample::select(vec!["exec 3<in1 4<&3", "exec 3<in1 4</dev/fd/3"]);
	(prologue, prop::collection::vec(statement, 1..6)).prop_map(|(prologue, mut statements)| {
		statements.push(Statement::Pipeline {
			first:   First::Command(program("/bin/cat"), Source::Redirect("<&3")),
			joint:   Joint::Pipe,
			filters: vec!["/usr/bin/cksum"],
			sink:    "",
		});
		Case {
			script: render(prologue, &statements),
			inputs: [
				Input {
					contents: "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n".to_owned(),
					size:     Some(LARGE),
				},
				Input { contents: String::new(), size: None },
			],
		}
	})
}

fn case() -> impl Strategy<Value = Case> {
	prop_oneof![40 => small_case(), 1 => large_case()]
}

/// All that a run leaves behind.
#[derive(PartialEq)]
struct Outcome {
	status:   Result<u8, String>,
	/// The streams `stdout` and `stderr`, and every file by its name.
	files:    BTreeMap<String, Vec<u8>>,
	/// How many programs the shell started.
	started:  usize,
	/// How many of them the launcher's wrapper recorded.
	launched: usize,
}

/// Counts the programs a shell starts, whatever starts them.
#[derive(Default)]
struct Started(AtomicUsize);

impl SpawnObserver for Started {
	fn on_spawn(&self, _pid: i32, _pgid: Option<i32>) {
		self.0.fetch_add(1, Ordering::Relaxed);
	}
}

/// What stands in front of each program that a run starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launcher {
	/// Nothing.
	None,
	/// `/usr/bin/env`, which only wraps.
	Env,
	/// A sandbox of the system with the fixed policy of [`Launched::sandbox`].
	Sandbox,
}

impl Launcher {
	/// Every script ends by construction, so one that takes longer hangs.
	const fn time_limit(self) -> Duration {
		match self {
			Self::None | Self::Env => TIME_LIMIT,
			Self::Sandbox => SANDBOX_TIME_LIMIT,
		}
	}
}

/// Puts a launcher before each program and records what it starts.
struct Launched {
	program:   &'static str,
	arguments: Vec<OsString>,
	record:    EnvWrapper,
}

impl Launched {
	fn by_env() -> Self {
		Self { program: "/usr/bin/env", arguments: Vec::new(), record: EnvWrapper::default() }
	}

	/// Lets a program read the system, write in `dir` only, and use no network.
	/// This crate does not depend on omp-sandbox, so this is not the policy that
	/// omp runs commands under; the launchers are the same.
	#[cfg(target_os = "linux")]
	fn sandbox(dir: &Path) -> Self {
		let mut arguments: Vec<OsString> =
			["--die-with-parent", "--unshare-all", "--ro-bind", "/", "/", "--dev", "/dev"]
				.into_iter()
				.chain(["--proc", "/proc", "--bind"])
				.map(OsString::from)
				.collect();
		arguments.extend([dir.into(), dir.into(), "--".into()]);
		Self { program: "/usr/bin/bwrap", arguments, record: EnvWrapper::default() }
	}

	/// As on Linux, with the sandbox of macOS.
	#[cfg(not(target_os = "linux"))]
	fn sandbox(dir: &Path) -> Self {
		let policy = std::format!(
			"(version 1)(allow default)(deny network*)(deny file-write*)(allow file-write* (subpath \
			 \"{}\") (literal \"/dev/null\"))",
			dir.display()
		);
		Self {
			program:   "/usr/bin/sandbox-exec",
			arguments: vec!["-p".into(), policy.into()],
			record:    EnvWrapper::default(),
		}
	}
}

impl SpawnWrapper for Launched {
	fn launcher(&self) -> Option<(&OsStr, &[OsString])> {
		Some((OsStr::new(self.program), &self.arguments))
	}

	fn env_allowed(&self, key: &str) -> bool {
		self.record.env_allowed(key)
	}

	fn observe_launch<'p>(
		&self,
		program: &dyn Fn() -> Option<Cow<'p, Path>>,
		args: &mut dyn Iterator<Item = &OsStr>,
	) {
		self.record.observe_launch(program, args);
	}
}

/// Runs the case in a new directory, under a protected root shell as envd does.
fn run(case: &Case, launcher: Launcher) -> crate::TestResult<Outcome> {
	let dir = tempfile::tempdir()?;
	// A sandbox compares real paths, and macOS has a link in this one.
	let root = dir.path().canonicalize()?;
	for (name, input) in ["in1", "in2"].into_iter().zip(&case.inputs) {
		let mut file = fs::File::create(dir.path().join(name))?;
		file.write_all(input.contents.as_bytes())?;
		if let Some(size) = input.size {
			file.set_len(size)?;
		}
	}
	fs::write(dir.path().join("rw"), READ_WRITE)?;
	let mut stdout = tempfile::tempfile()?;
	let mut stderr = tempfile::tempfile()?;
	let started = Arc::new(Started::default());
	let wrapper = match launcher {
		Launcher::None => None,
		Launcher::Env => Some(Arc::new(Launched::by_env())),
		Launcher::Sandbox => Some(Arc::new(Launched::sandbox(&root))),
	};

	let runtime = tokio::runtime::Builder::new_multi_thread()
		.worker_threads(2)
		.enable_all()
		.build()?;
	let result = runtime.block_on(async {
		let mut shell: Shell = Shell::builder()
			.builtins(builtins::default_builtins())
			.build()
			.await?;
		shell.set_working_dir(&root)?;
		// A script that does not parse would fail the same way in both runs.
		shell.parse_string(case.script.as_str())?;
		let mut params = shell.default_exec_params();
		params.set_protect_host_process(true);
		params.set_fd(OpenFiles::STDIN_FD, openfiles::null()?);
		params.set_fd(OpenFiles::STDOUT_FD, stdout.try_clone()?.into());
		params.set_fd(OpenFiles::STDERR_FD, stderr.try_clone()?.into());
		params.set_spawn_observer(started.clone());
		if let Some(wrapper) = wrapper.clone() {
			params.set_spawn_wrapper(wrapper);
		}
		let source = SourceInfo::from("(wrapped property test)");
		let result = shell
			.run_string(case.script.as_str(), &source, &params)
			.await;
		Ok::<_, Box<dyn std::error::Error>>(result)
	});
	runtime.shutdown_background();
	let status = match result? {
		Ok(result) => Ok(u8::from(result.exit_code)),
		Err(error) => {
			let message = without_directory(error.to_string().into_bytes(), &root);
			Err(String::from_utf8_lossy(&message).into_owned())
		},
	};

	let mut files = BTreeMap::new();
	for (name, stream) in [("stdout", &mut stdout), ("stderr", &mut stderr)] {
		let mut contents = Vec::new();
		stream.rewind()?;
		stream.read_to_end(&mut contents)?;
		files.insert(name.to_owned(), without_directory(contents, &root));
	}
	for entry in fs::read_dir(dir.path())? {
		let entry = entry?;
		let contents = without_directory(fs::read(entry.path())?, &root);
		files.insert(entry.file_name().to_string_lossy().into_owned(), contents);
	}
	let started = started.0.load(Ordering::Relaxed);
	let launched = wrapper.map_or(0, |wrapper| wrapper.record.observed.lock().len());
	Ok(Outcome { status, files, started, launched })
}

/// Replaces the path of the temporary directory, the one thing that differs
/// between two runs, which messages of the shell contain.
fn without_directory(contents: Vec<u8>, dir: &Path) -> Vec<u8> {
	if contents.len() as u64 >= LARGE {
		return contents;
	}
	let dir = dir.to_string_lossy();
	String::from_utf8_lossy(&contents)
		.replace(dir.as_ref(), "<dir>")
		.into_bytes()
}

/// `contents` from shortly before the first byte that `other` has not.
fn excerpt(contents: &[u8], other: &[u8]) -> String {
	let same = contents
		.iter()
		.zip(other)
		.take_while(|(left, right)| left == right)
		.count();
	let start = same.saturating_sub(200);
	let end = contents.len().min(same + 200);
	std::format!(
		"{:?} ({} bytes, shown from {start})",
		String::from_utf8_lossy(&contents[start..end]),
		contents.len()
	)
}

fn check(case: &Case, launcher: Launcher) -> Result<(), TestCaseError> {
	let runs = [Launcher::None, launcher].map(|launcher| {
		let (sender, receiver) = mpsc::channel();
		let case = case.clone();
		// A thread of its own can be left behind when it hangs.
		thread::spawn(move || {
			let _ = sender.send(run(&case, launcher).map_err(|error| error.to_string()));
		});
		receiver
	});
	let mut outcomes = Vec::new();
	for (receiver, name) in runs
		.into_iter()
		.zip(["without a launcher", "behind a launcher"])
	{
		let outcome = receiver
			.recv_timeout(launcher.time_limit())
			.map_err(|error| TestCaseError::fail(std::format!("the run {name} did not end: {error}")))?
			.map_err(|error| TestCaseError::fail(std::format!("the run {name} failed: {error}")))?;
		outcomes.push(outcome);
	}
	let (expected, actual) = (&outcomes[0], &outcomes[1]);
	// Without this the property would hold when both runs are the same.
	prop_assert!(expected.started > 0, "the script started no program");
	prop_assert_eq!(expected.launched, 0, "programs started by the wrapper without a launcher");
	prop_assert_eq!(
		actual.launched,
		actual.started,
		"programs started by the wrapper behind a launcher, and all of them"
	);
	prop_assert_eq!(&actual.status, &expected.status, "exit status behind a launcher");
	prop_assert_eq!(
		actual.files.keys().collect::<Vec<_>>(),
		expected.files.keys().collect::<Vec<_>>(),
		"files behind a launcher"
	);
	for (name, expected) in &expected.files {
		let actual = &actual.files[name];
		prop_assert!(
			actual == expected,
			"{} differs\nwithout a launcher: {}\nbehind a launcher:  {}",
			name,
			excerpt(expected, actual),
			excerpt(actual, expected)
		);
	}
	Ok(())
}

/// Runs `cases` cases, unless `PROPTEST_CASES` says otherwise, of the property
/// behind `launcher`. `name` is the test, for the command that replays it.
///
/// A failure prints the smallest script found and that command, and adds the
/// case to `proptest-regressions`, which is to be committed. For a run of more
/// than four minutes use `cargo test`, since nextest stops the test then.
fn scripts_do_the_same_behind(launcher: Launcher, cases: u32, name: &str) {
	let mut config =
		Config { source_file: Some(file!()), max_shrink_time: SHRINK_TIME_MS, ..Config::default() };
	if env::var_os("PROPTEST_CASES").is_none() {
		config.cases = cases;
	}
	let seed = match config.rng_seed {
		RngSeed::Fixed(seed) => seed,
		RngSeed::Random => rand::random(),
	};
	config.rng_seed = RngSeed::Fixed(seed);
	let cases = config.cases;

	let Err(error) = TestRunner::new(config).run(&case(), |case| check(&case, launcher)) else {
		return;
	};
	let module = module_path!()
		.split_once("::")
		.map_or(module_path!(), |(_, module)| module);
	let replay = std::format!(
		"PROPTEST_RNG_SEED={seed} PROPTEST_CASES={cases} cargo test -p omp-shell --lib -- --exact \
		 {module}::{name}"
	);
	match error {
		TestError::Fail(reason, case) => panic!(
			"{reason}\n--- script\n{}--- in1: {:?}\n--- in2: {:?}\n--- seed {seed}, replay \
			 with\n{replay}",
			case.script, case.inputs[0], case.inputs[1]
		),
		TestError::Abort(reason) => panic!("no verdict: {reason}\nreplay with\n{replay}"),
	}
}

/// A script leaves the same output, status and files behind a launcher as
/// without one.
#[test]
fn wrapped_scripts_do_what_they_do_without_a_launcher() {
	scripts_do_the_same_behind(
		Launcher::Env,
		DEFAULT_CASES,
		"wrapped_scripts_do_what_they_do_without_a_launcher",
	);
}

/// Whether the tests behind a real sandbox can run. On Linux they skip where
/// Bubblewrap does not work, unless `OMP_REQUIRE_LIVE_BUBBLEWRAP` is set. The
/// sandbox of macOS is always there.
fn sandbox_available() -> bool {
	let dir = tempfile::tempdir().expect("temporary directory");
	let sandbox = Launched::sandbox(&dir.path().canonicalize().expect("real path"));
	let probe = std::process::Command::new(sandbox.program)
		.args(&sandbox.arguments)
		.args(["/bin/sh", "-c", "exit 0"])
		.output();
	if probe.as_ref().is_ok_and(|output| output.status.success()) {
		return true;
	}
	assert!(
		cfg!(target_os = "linux") && env::var_os("OMP_REQUIRE_LIVE_BUBBLEWRAP").is_none(),
		"{} does not work: {probe:?}",
		sandbox.program
	);
	eprintln!("skipped: {} does not work: {probe:?}", sandbox.program);
	false
}

/// The same property behind a sandbox that the system enforces, Bubblewrap or
/// the one of macOS. It has fewer cases, because every start takes longer.
#[test]
fn live_bubblewrap_scripts_do_what_they_do_without_a_sandbox() {
	if sandbox_available() {
		scripts_do_the_same_behind(
			Launcher::Sandbox,
			SANDBOX_CASES,
			"live_bubblewrap_scripts_do_what_they_do_without_a_sandbox",
		);
	}
}

/// The sandbox of that property is a real one: it refuses a write next to the
/// directory of the script and a connection to a listener of this test, both of
/// which succeed without it.
#[test]
fn live_bubblewrap_sandbox_confines_the_programs_of_a_script() -> crate::TestResult<()> {
	if !sandbox_available() {
		return Ok(());
	}
	let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
	let port = listener.local_addr()?.port();
	for (launcher, confined) in [(Launcher::None, false), (Launcher::Sandbox, true)] {
		let outside = tempfile::tempdir()?;
		let file = outside.path().join("file");
		let script = std::format!(
			"/bin/sh -c 'echo in >inside'; echo \"inside $?\"
			/bin/sh -c 'echo out >{}' || echo no write
			/bin/bash -c ': </dev/tcp/127.0.0.1/{port}' || echo no connection",
			file.display()
		);
		let empty = || Input { contents: String::new(), size: None };
		let outcome = run(&Case { script, inputs: [empty(), empty()] }, launcher)?;
		let stdout = String::from_utf8_lossy(&outcome.files["stdout"]).into_owned();
		let expected = if confined {
			"inside 0\nno write\nno connection\n"
		} else {
			"inside 0\n"
		};
		let stderr = String::from_utf8_lossy(&outcome.files["stderr"]);
		assert_eq!(stdout, expected, "{launcher:?}: {stderr}");
		assert_eq!(outcome.files["inside"], b"in\n", "{launcher:?}");
		assert_eq!(file.exists(), !confined, "{launcher:?}");
	}
	Ok(())
}
