//! A run that ended by itself has delivered every byte its programs wrote, in
//! order, however fast it is read. Without an output store the frames are the
//! only copy of the output, so most tests here run without one.

use super::*;

/// Bounds each run. Only a failing test reaches it.
const LIMIT: Duration = Duration::from_secs(60);

/// More tiny writes than the queue and the live frames of a run can hold.
const LINES: usize = 3000;

/// Writes one line at a time and rests after each, so the host reads each line
/// by itself.
fn lines() -> String {
	format!(
		"/usr/bin/perl -e '$| = 1; for (1..{LINES}) {{ print \"line $_\\n\"; select(undef, undef, \
		 undef, 0.0001); }}'; echo ended"
	)
}

fn all_lines() -> String {
	(1..=LINES)
		.map(|line| format!("line {line}\n"))
		.chain(["ended\n".to_owned()])
		.collect()
}

async fn start(pty: bool, script: &str, request: v1::OutputRequest) -> (ExecHost, ExecRun) {
	let host = ExecHost::new();
	let opened = host
		.open_session(OpenSessionRequest {
			pty: pty.then(|| PtySpec { rows: 24, columns: 80, ..Default::default() }),
			..OpenSessionRequest::default()
		})
		.await
		.expect("session opens");
	let request = ExecRequest {
		session: opened.session,
		source: Some(v1::Script { text: script.to_owned(), ..Default::default() }),
		output_request: request as i32,
		..Default::default()
	};
	let (_, run) = host.exec(request, None).await.expect("the script starts");
	(host, run)
}

/// Reads the run to its end, resting `rest` after each event, and returns its
/// output and what the host said about it.
async fn read(run: &ExecRun, rest: Duration) -> (String, v1::OutputProjection) {
	let mut output = Vec::new();
	let status = time::timeout(LIMIT, async {
		loop {
			match run.next_event().await {
				Some(ExecEvent::Output(frame)) => output.extend_from_slice(&frame.data),
				Some(ExecEvent::Exit(event)) => break event.status.expect("exit status"),
				Some(ExecEvent::Started { .. }) => {},
				None => panic!("the events end before the exit"),
			}
			if !rest.is_zero() {
				time::sleep(rest).await;
			}
		}
	})
	.await
	.expect("the run ends");
	assert_eq!(status.outcome, ExecOutcome::Exited as i32);
	let output = String::from_utf8(output)
		.expect("UTF-8")
		.replace("\r\n", "\n");
	(output, status.projection.expect("projection"))
}

/// Waits for something that happens while nobody reads the run.
async fn until(what: &str, done: impl Fn() -> bool) {
	time::timeout(LIMIT, async {
		while !done() {
			time::sleep(Duration::from_millis(5)).await;
		}
	})
	.await
	.unwrap_or_else(|_| panic!("{what}"));
}

/// Writes for ever, and its process ID to `pid` before that.
fn endless(root: &Path) -> String {
	format!("/bin/sh -c 'echo $$ >{}/pid; exec /usr/bin/yes'", root.display())
}

fn lives(root: &Path) -> bool {
	let pid = fs::read_to_string(root.join("pid")).expect("pid");
	signal::kill(Pid::from_raw(pid.trim().parse().expect("a number")), None).is_ok()
}

/// A command does not wait for its reader, and what nobody reads takes little
/// memory. The end says how much is not shown, and the store has every byte.
#[tokio::test]
async fn a_stopped_reader_neither_stalls_a_command_nor_loses_its_output() {
	for pty in [false, true] {
		let root = tempfile::tempdir().expect("root");
		let store = BlobStore::open(root.path().join("artifacts")).expect("store");
		let (script, expected) = service();
		let done = root.path().join("done");
		let script = format!("{script}; echo >{}", done.display());
		let (host, run) = start(pty, "true", v1::OutputRequest::Bounded).await;
		read(&run, Duration::ZERO).await;
		let host = host.with_output_store(store.clone());
		let session = host
			.inner
			.sessions
			.lock()
			.keys()
			.next()
			.expect("session")
			.clone();
		let request = ExecRequest {
			session,
			source: Some(v1::Script { text: script, ..Default::default() }),
			..Default::default()
		};
		let (_, run) = host.exec(request, None).await.expect("the script starts");
		until("the command waits for its reader", || done.exists()).await;
		{
			let output = run.events.output.lock();
			assert!(run.events.queue.len() <= OUTPUT_EVENT_CAPACITY, "pty: {pty}");
			assert!(output.held_bytes <= LIVE_OUTPUT_BYTES, "pty: {pty}");
		}
		let mut shown = Vec::new();
		let status = loop {
			match time::timeout(LIMIT, run.next_event())
				.await
				.expect("in time")
			{
				Some(ExecEvent::Output(frame)) => shown.extend_from_slice(&frame.data),
				Some(ExecEvent::Exit(event)) => break event.status.expect("exit status"),
				Some(ExecEvent::Started { .. }) => {},
				None => panic!("the events end before the exit"),
			}
		};
		let expected = if pty {
			expected.replace('\n', "\r\n")
		} else {
			expected
		};
		assert_eq!(shown.len(), LIVE_OUTPUT_BYTES, "pty: {pty}");
		assert!(expected.as_bytes().starts_with(&shown), "pty: {pty}");
		let spill = status.spilled_output.expect("the output is stored");
		let hash: [u8; 32] = spill.hash.as_ref().try_into().expect("SHA-256 digest");
		let stored = store
			.get(&omp_journal::blob::BlobRef { hash: Hash32::new(hash), size: spill.size })
			.expect("stored output");
		assert!(stored.as_ref() == expected.as_bytes(), "pty: {pty}: {} bytes", stored.len());
		let [note] = status.diags.as_slice() else {
			panic!("one note: {:?}", status.diags);
		};
		let omitted = note.omitted.as_ref().expect("how much is left out");
		assert_eq!(omitted.count, (expected.len() - shown.len()) as u64, "pty: {pty}");
		assert_eq!(omitted.unit, v1::ToolDiagUnit::Bytes as i32, "pty: {pty}");
	}
}

#[tokio::test]
async fn a_cancel_ends_a_command_that_nobody_reads() {
	for pty in [false, true] {
		let root = tempfile::tempdir().expect("root");
		let (_host, run) = start(pty, &endless(root.path()), v1::OutputRequest::Bounded).await;
		until("the output passes the limit", || run.events.output.lock().spilled).await;
		assert!(lives(root.path()), "pty: {pty}");
		run.cancel();
		until("the program goes on", || !lives(root.path())).await;
		let mut shown = Vec::new();
		let status = loop {
			match time::timeout(LIMIT, run.next_event())
				.await
				.expect("in time")
			{
				Some(ExecEvent::Output(frame)) => shown.extend_from_slice(&frame.data),
				Some(ExecEvent::Exit(event)) => break event.status.expect("exit status"),
				Some(ExecEvent::Started { .. }) => {},
				None => panic!("the events end before the exit"),
			}
		};
		assert_eq!(status.outcome, ExecOutcome::Cancelled as i32, "pty: {pty}");
		let line: &[u8] = if pty { b"y\r\n" } else { b"y\n" };
		assert_eq!(shown.len(), LIVE_OUTPUT_BYTES, "pty: {pty}");
		if pty && cfg!(target_os = "macos") {
			// The kernel repeats the carriage return of a line that did not fit
			// into the full buffer of the terminal: `y\r\r\n`.
			shown.dedup_by(|next, last| *next == b'\r' && *last == b'\r');
		}
		assert!(
			shown
				.chunks(line.len())
				.all(|shown| line.starts_with(shown)),
			"pty: {pty}"
		);
		assert_eq!(status.diags.len(), 1, "the output that is not shown is mentioned");
	}
}

/// The client is gone, so its run is dropped with output that waits.
#[tokio::test]
async fn a_dropped_run_with_unread_output_ends_and_frees_its_session() {
	let root = tempfile::tempdir().expect("root");
	let (host, run) = start(false, &endless(root.path()), v1::OutputRequest::Bounded).await;
	until("the output passes the limit", || run.events.output.lock().spilled).await;
	drop(run);
	until("the program goes on", || !lives(root.path())).await;
	let session = host
		.inner
		.sessions
		.lock()
		.keys()
		.next()
		.expect("session")
		.clone();
	let request = ExecRequest {
		session,
		source: Some(v1::Script { text: lines(), ..Default::default() }),
		..Default::default()
	};
	let (_, run) = time::timeout(LIMIT, host.exec(request, None))
		.await
		.expect("the session is free")
		.expect("the script starts");
	assert_eq!(read(&run, Duration::ZERO).await.0, all_lines());
}

/// Somebody attached to a named process and stopped reading. The process goes
/// on, its log is whole, and the events that wait are bounded.
#[tokio::test]
async fn a_stopped_viewer_costs_a_named_process_nothing() {
	const BYTES: usize = 6 << 20;
	let root = tempfile::tempdir().expect("workspace");
	let host = ExecHost::new();
	let script = format!(
		"/bin/sh -c 'echo ready; read go'; /usr/bin/perl -e 'print \"x\" x {BYTES}'; echo; {}",
		lines()
	);
	let process = |text| StartProcess {
		name: "service".to_owned(),
		spec: Some(ProcessSpec {
			source: Some(v1::Script { text, ..Default::default() }),
			cwd_uri: Url::from_directory_path(root.path())
				.expect("root URI")
				.to_string(),
			..Default::default()
		}),
		..Default::default()
	};
	let started = host
		.start_process(process(script), None)
		.await
		.expect("the process starts");
	let running = host.inner.processes.lock()["service"].clone();
	let ready = "ready\n".len() as u64;
	until("the process asks nothing", || running.log.lock().end_offset() == ready).await;
	let viewer = host
		.attach_output(
			&AttachOutput {
				name: "service".to_owned(),
				generation: started.generation,
				..Default::default()
			},
			ProcessViewer::Host,
		)
		.expect("a viewer");
	host
		.send_process_input("service", started.generation, Some(b"go\n"), ProcessViewer::Host)
		.expect("the process goes on");
	let end = log_of(&host, "service", ready + BYTES as u64 + 1).await;
	assert_eq!(end, all_lines());
	let mut waiting = 0;
	let mut last = None;
	while let Ok(event) = viewer.events.try_recv() {
		if let ProcessEvent::Output(output) = &event {
			waiting += output.data.len();
		}
		last = Some(event);
	}
	assert!(waiting <= process_log::MAX_LOG_READ_BYTES as usize, "{waiting} bytes wait");
	assert!(waiting > LIVE_OUTPUT_BYTES, "{waiting} bytes wait");
	let Some(ProcessEvent::State(state)) = last else {
		panic!("the viewer learns that the process ended");
	};
	assert!(process_state_is_terminal(state.state));
	assert_eq!(state.log_end_offset, ready + (BYTES + 1 + all_lines().len()) as u64);
}

/// A viewer that reads again is told that it missed something.
#[test]
fn a_viewer_that_was_behind_is_told() {
	let (events, queue) = flume::unbounded();
	let mut viewer = Subscriber::new(events);
	let output = |sequence| {
		let data = Bytes::from(vec![b'x'; process_log::MAX_LOG_READ_BYTES as usize / 2]);
		ProcessEvent::Output(ProcessOutput { data, sequence, ..Default::default() })
	};
	let next = || match queue.try_recv() {
		Ok(ProcessEvent::Output(output)) => Some((output.sequence, output.truncated)),
		_ => None,
	};
	for sequence in 1..=3 {
		assert!(viewer.send(output(sequence)));
	}
	assert_eq!(next(), Some((1, false)));
	assert_eq!(next(), None, "the second did not fit any more");
	assert!(viewer.send(output(4)));
	assert_eq!(next(), Some((4, true)));
	assert!(viewer.send(output(5)));
	assert_eq!(next(), Some((5, false)));
	drop(queue);
	assert!(!viewer.send(output(6)));
}

#[tokio::test]
async fn many_small_writes_arrive_whole() {
	for pty in [false, true] {
		for rest in [0, 1, 5] {
			let (_host, run) = start(pty, &lines(), v1::OutputRequest::Bounded).await;
			let (output, projection) = read(&run, Duration::from_millis(rest)).await;
			assert_eq!(output, all_lines(), "pty: {pty}, rest: {rest} ms");
			assert!(!projection.omitted, "pty: {pty}, rest: {rest} ms");
		}
	}
}

/// Some MB, read slowly, by a caller that asked for all of it.
#[tokio::test]
async fn a_large_output_arrives_with_its_end() {
	const BYTES: usize = 3 << 20;
	let script = format!("/usr/bin/perl -e 'print \"x\" x {BYTES}'; echo; echo ended");
	for pty in [false, true] {
		let (_host, run) = start(pty, &script, v1::OutputRequest::Complete).await;
		let (output, projection) = read(&run, Duration::from_micros(100)).await;
		assert_eq!(output.len(), BYTES + "\nended\n".len(), "pty: {pty}");
		assert!(output.ends_with("x\nended\n"), "pty: {pty}");
		assert!(!projection.omitted, "pty: {pty}");
	}
}

/// Output after many small writes is not kept until the run ends: a program
/// that asks something waits for the answer.
#[tokio::test]
async fn a_question_after_many_small_writes_is_seen_at_once() {
	let script =
		format!("{}; /bin/sh -c 'printf \"name? \"; read name; echo \"hello $name\"'", lines());
	let (host, run) = start(false, &script, v1::OutputRequest::Bounded).await;
	let mut output = Vec::new();
	time::timeout(LIMIT, async {
		while !output.ends_with(b"name? ") {
			match run.next_event().await {
				Some(ExecEvent::Output(frame)) => output.extend_from_slice(&frame.data),
				Some(ExecEvent::Started { .. }) => {},
				_ => panic!("the run ends before the answer"),
			}
		}
	})
	.await
	.expect("the question is seen");
	host
		.stdin(run.id(), Some(b"omp\n"))
		.expect("the answer is sent");
	let (rest, _) = read(&run, Duration::ZERO).await;
	output.extend_from_slice(rest.as_bytes());
	assert_eq!(String::from_utf8_lossy(&output), format!("{}name? hello omp\n", all_lines()));
}

/// More than a caller of a run is shown, in many small writes, with an end.
fn service() -> (String, String) {
	let long = 2 * LIVE_OUTPUT_BYTES;
	(
		format!("/usr/bin/perl -e 'print \"x\" x {long}'; echo; {}", lines()),
		format!("{}\n{}", "x".repeat(long), all_lines()),
	)
}

/// The log of a named process after `offset`, once the process has ended.
async fn log_of(host: &ExecHost, name: &str, offset: u64) -> String {
	let process = host.inner.processes.lock()[name].clone();
	time::timeout(LIMIT, async {
		while !process_state_is_terminal(process.stream.lock().info.state) {
			time::sleep(Duration::from_millis(5)).await;
		}
	})
	.await
	.expect("the process ends");
	let (log, _) = process
		.log
		.lock()
		.read_after(offset, process_log::MAX_LOG_READ_BYTES)
		.expect("log");
	String::from_utf8(log).expect("UTF-8")
}

#[tokio::test]
async fn the_log_of_a_named_process_has_all_its_output() {
	let root = tempfile::tempdir().expect("workspace");
	let host = ExecHost::new();
	let (script, expected) = service();
	host
		.start_process(
			StartProcess {
				name: "service".to_owned(),
				spec: Some(ProcessSpec {
					source: Some(v1::Script { text: script, ..Default::default() }),
					cwd_uri: Url::from_directory_path(root.path())
						.expect("root URI")
						.to_string(),
					..Default::default()
				}),
				..Default::default()
			},
			None,
		)
		.await
		.expect("the process starts");
	let log = log_of(&host, "service", 0).await;
	assert_eq!(log.len(), expected.len());
	assert!(log == expected, "the log ends with {:?}", &log[log.len() - 40..]);
}

#[tokio::test]
async fn a_run_that_became_a_named_process_logs_all_its_output() {
	let (script, expected) = service();
	let script = format!("/bin/sh -c 'printf before; read go'; {script}");
	let (host, run) = start(false, &script, v1::OutputRequest::Bounded).await;
	loop {
		match run.next_event().await {
			Some(ExecEvent::Output(_)) => break,
			Some(ExecEvent::Started { .. }) => {},
			_ => panic!("the run ends before it is detached"),
		}
	}
	host
		.detach_exec(run.id(), "detached", None)
		.expect("the run is detached");
	host
		.stdin(run.id(), Some(b"go\n"))
		.expect("the run goes on");
	drop(run);
	let log = log_of(&host, "detached", 0).await;
	assert_eq!(log.len(), expected.len());
	assert!(log == expected, "the log ends with {:?}", &log[log.len() - 40..]);
}
