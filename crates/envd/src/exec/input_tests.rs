//! A caller knows a run before its session starts it. What the caller writes in
//! between arrives.

use super::*;

/// Bounds each run. Only a failing test reaches it.
const LIMIT: Duration = Duration::from_secs(60);

/// What `/bin/cat` prints when all of `input`, and then its end, was sent
/// before the session started the run.
async fn echoed(pty: bool, input: &[u8]) -> String {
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
		source: Some(v1::Script { text: "/bin/cat".to_owned(), ..Default::default() }),
		..Default::default()
	};
	host.start_next_run_after_its_input();
	let (started, run) = host.exec(request, None).await.expect("a run");
	let data = host.stdin(&started.exec, Some(input));
	let end = host.stdin(&started.exec, None);
	let mut output = Vec::new();
	let status = time::timeout(LIMIT, async {
		loop {
			match run.next_event().await.expect("events up to the exit") {
				ExecEvent::Output(frame) => output.extend_from_slice(&frame.data),
				ExecEvent::Exit(event) => break event.status.expect("exit status"),
				ExecEvent::Started { .. } => {},
			}
		}
	})
	.await
	.unwrap_or_else(|_| panic!("the program sees the end: {data:?}, {end:?}"));
	data.expect("the input is taken");
	end.expect("the end is taken");
	assert_eq!(status.outcome, ExecOutcome::Exited as i32);
	assert_eq!(status.exit_code, Some(0));
	String::from_utf8(output).expect("UTF-8")
}

#[tokio::test]
async fn input_sent_before_a_run_starts_arrives_through_a_pipe() {
	assert_eq!(echoed(false, b"hello\nworld").await, "hello\nworld");
}

#[tokio::test]
async fn input_sent_before_a_run_starts_arrives_through_a_terminal() {
	// On a terminal, the program sees the end as Ctrl-D.
	let output = echoed(true, b"hello\n\x04").await;
	assert_eq!(output.matches("hello").count(), 2, "echoed and printed: {output:?}");
}
