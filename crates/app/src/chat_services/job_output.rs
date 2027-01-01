//! Feed task behind the `/hub` job-output inspector (ADR 0066 D4): folds one
//! named process's tail into a shared `OutputWindow` until the feed is
//! cancelled or the process reaches a terminal state.

use std::sync::Arc;

use omp_chat::overlays::{
	job_output::{JobOutputState, OutputWindow},
	services::{JobOutputFeed, JobOutputTarget, ServiceError},
};
use omp_env::{ClientError, EnvClient, OutputTailEvent, TailOutput, frame};
use parking_lot::Mutex;

/// History read before live output (ADR 0066 D3 uses 8 KiB for S1).
const HISTORY_BYTES: u64 = 8 * 1024;

/// Starts the feed task on `runtime`; the returned feed holds the shared
/// window.
pub fn start(
	runtime: &tokio::runtime::Handle,
	env: EnvClient,
	target: JobOutputTarget,
) -> JobOutputFeed {
	let window = Arc::new(Mutex::new(OutputWindow::new()));
	let (cancel, cancelled) = flume::bounded::<()>(1);
	runtime.spawn(run(env, target, Arc::clone(&window), cancelled));
	JobOutputFeed { window, cancel }
}

async fn run(
	env: EnvClient,
	target: JobOutputTarget,
	window: Arc<Mutex<OutputWindow>>,
	cancelled: flume::Receiver<()>,
) {
	let request = TailOutput {
		name:          target.name,
		generation:    target.generation,
		history_bytes: HISTORY_BYTES,
	};
	let opened = tokio::select! {
		biased;
		_ = cancelled.recv_async() => return,
		opened = env.tail_output(request) => opened,
	};
	let mut tail = match opened {
		Ok(tail) => tail,
		Err(error) => {
			record_open_error(&window, error);
			return;
		},
	};
	loop {
		tokio::select! {
			biased;
			_ = cancelled.recv_async() => break,
			event = tail.next_event() => match event {
				Ok(Some(OutputTailEvent::History { offset, data, aligned_at_start })) => {
					window.lock().history(offset, &data, aligned_at_start);
				},
				Ok(Some(OutputTailEvent::Output { offset, data })) => {
					window.lock().push(offset, &data);
				},
				Ok(Some(OutputTailEvent::State(state))) => {
					let (next, terminal) = process_state(&state);
					window.lock().set_state(next);
					if terminal {
						break;
					}
				},
				Ok(None) => break,
				Err(error) => {
					window.lock().fail(ServiceError::failed(error));
					break;
				},
			},
		}
	}
}

/// A missing process or a stale generation means the target is gone. Attachment
/// lookup reports a stale generation as PreconditionFailed; other errors render
/// once.
fn record_open_error(window: &Mutex<OutputWindow>, error: ClientError) {
	let mut window = window.lock();
	match error {
		ClientError::Protocol(protocol)
			if protocol.code == frame::ProtocolErrorCode::NotFound as i32
				|| protocol.code == frame::ProtocolErrorCode::PreconditionFailed as i32 =>
		{
			window.set_state(JobOutputState::Gone);
		},
		other => window.fail(ServiceError::failed(other)),
	}
}

/// Maps a process state event to the window's state, and whether that state
/// ends the feed (ADR 0066 D4).
pub fn process_state(event: &frame::ProcessStateEvent) -> (JobOutputState, bool) {
	let Some(process) = event.process.as_ref() else {
		return (JobOutputState::Starting, false);
	};
	let state = process.state;
	if state == frame::ProcessState::Ready as i32 || state == frame::ProcessState::Running as i32 {
		(JobOutputState::Running, false)
	} else if state == frame::ProcessState::Exited as i32 {
		let code = process.status.as_ref().and_then(|status| status.exit_code);
		(JobOutputState::Exited { code }, true)
	} else if state == frame::ProcessState::Stopped as i32 {
		(JobOutputState::Stopped, true)
	} else if state == frame::ProcessState::Failed as i32 {
		(JobOutputState::Failed, true)
	} else {
		(JobOutputState::Starting, false)
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use bytes::Bytes;
	use frame::{client_frame, server_frame};
	use tokio::{task::JoinHandle, time::timeout};

	use super::*;

	const RECEIVE_TIMEOUT: Duration = Duration::from_secs(2);

	fn spawn_feed(env: &EnvClient) -> (JobOutputFeed, JoinHandle<()>) {
		let window = Arc::new(Mutex::new(OutputWindow::new()));
		let (cancel, cancelled) = flume::bounded(1);
		let task = tokio::spawn(run(
			env.clone(),
			JobOutputTarget { name: "job".into(), generation: 3 },
			Arc::clone(&window),
			cancelled,
		));
		(JobOutputFeed { window, cancel }, task)
	}

	async fn receive(requests: &flume::Receiver<frame::ClientFrame>) -> frame::ClientFrame {
		timeout(RECEIVE_TIMEOUT, requests.recv_async())
			.await
			.expect("feed request timeout")
			.expect("feed request")
	}

	fn respond(
		responses: &flume::Sender<frame::ServerFrame>,
		request_id: u64,
		body: server_frame::Body,
	) {
		responses
			.send(frame::ServerFrame { request_id, body: Some(body), ..Default::default() })
			.expect("open response channel");
	}

	async fn expect_attach(
		requests: &flume::Receiver<frame::ClientFrame>,
		after_sequence: u64,
		max_bytes: u64,
	) -> u64 {
		let request = receive(requests).await;
		assert_ne!(request.request_id, 0);
		let Some(client_frame::Body::AttachOutput(attach)) = request.body else {
			panic!("expected AttachOutput, got {request:?}");
		};
		assert_eq!(attach.name, "job");
		assert_eq!(attach.generation, 3);
		assert_eq!(attach.after_sequence, after_sequence);
		assert_eq!(attach.max_bytes, max_bytes);
		request.request_id
	}

	fn attached(end: u64) -> server_frame::Body {
		server_frame::Body::OutputAttached(frame::OutputAttached {
			name: "job".into(),
			generation: 3,
			log_end_offset: end,
			..Default::default()
		})
	}

	fn output(log_offset: u64, data: &'static [u8]) -> server_frame::Body {
		server_frame::Body::ProcessOutput(frame::ProcessOutput {
			name: "job".into(),
			generation: 3,
			log_offset,
			data: Bytes::from_static(data),
			..Default::default()
		})
	}

	async fn expect_cancel(requests: &flume::Receiver<frame::ClientFrame>, id: u64) {
		let request = receive(requests).await;
		assert_eq!(request.request_id, 0, "cancel is a control frame");
		assert!(
			matches!(
				request.body.as_ref(),
				Some(client_frame::Body::Cancel(cancel))
					if cancel.target == Some(frame::cancel_request::Target::TargetRequestId(id))
			),
			"expected cancel for {id}, got {request:?}"
		);
	}

	async fn establish_tail(
		requests: &flume::Receiver<frame::ClientFrame>,
		responses: &flume::Sender<frame::ServerFrame>,
	) -> u64 {
		let live = expect_attach(requests, u64::MAX, 1).await;
		respond(responses, live, attached(6));
		let history = expect_attach(requests, 0, 6).await;
		respond(responses, history, output(0, b"hello "));
		respond(
			responses,
			history,
			server_frame::Body::ProcessState(event(frame::ProcessState::Running, None)),
		);
		expect_cancel(requests, history).await;
		live
	}

	async fn finish(task: JoinHandle<()>) {
		timeout(RECEIVE_TIMEOUT, task)
			.await
			.expect("feed task must stop")
			.expect("feed task must not panic");
	}

	#[tokio::test]
	async fn feed_task_folds_history_then_live_into_the_window() {
		let (env, transport) = EnvClient::in_process(8);
		let (requests, responses) = transport.into_parts();
		let (feed, task) = spawn_feed(&env);
		let live = establish_tail(&requests, &responses).await;
		respond(&responses, live, output(6, b"\x1b[31mworld\x1b[0m\n"));
		respond(
			&responses,
			live,
			server_frame::Body::ProcessState(event(frame::ProcessState::Exited, Some(3))),
		);
		finish(task).await;
		expect_cancel(&requests, live).await;
		let window = feed.window.lock();
		assert_eq!(window.line(), Some("hello world"));
		assert_eq!(window.state(), JobOutputState::Exited { code: Some(3) });
		assert!(!window.skipped());
		assert!(window.error().is_none());
		assert!(window.revision() > 0);
	}

	async fn assert_feed_cancels(send_cancel: bool) {
		let (env, transport) = EnvClient::in_process(8);
		let (requests, responses) = transport.into_parts();
		let (feed, task) = spawn_feed(&env);
		let live = establish_tail(&requests, &responses).await;
		// The folded history proves establishment completed before cancellation.
		timeout(RECEIVE_TIMEOUT, async {
			while feed.window.lock().line() != Some("hello") {
				tokio::task::yield_now().await;
			}
		})
		.await
		.expect("history must reach the window");
		let JobOutputFeed { window, cancel } = feed;
		if send_cancel {
			cancel.send(()).expect("feed still listening");
		} else {
			drop(cancel);
		}
		finish(task).await;
		expect_cancel(&requests, live).await;
		assert_eq!(Arc::strong_count(&window), 1, "feed released its window");
		let window = window.lock();
		assert_eq!(window.line(), Some("hello"));
		assert!(window.error().is_none(), "cancellation is not a feed error");
	}

	#[tokio::test]
	async fn feed_task_stops_and_drops_the_tail_when_cancel_is_dropped() {
		assert_feed_cancels(false).await;
	}

	#[tokio::test]
	async fn feed_task_stops_and_drops_the_tail_when_cancel_is_sent() {
		assert_feed_cancels(true).await;
	}

	#[tokio::test]
	async fn feed_task_cancels_during_live_tail_establishment() {
		let (env, transport) = EnvClient::in_process(8);
		let (requests, _responses) = transport.into_parts();
		let (feed, task) = spawn_feed(&env);
		let live = expect_attach(&requests, u64::MAX, 1).await;
		// No OutputAttached response: tail_output is still pending.
		feed.cancel.send(()).expect("cancel pending live attach");
		finish(task).await;
		expect_cancel(&requests, live).await;
		assert!(feed.window.lock().error().is_none());
		assert_eq!(Arc::strong_count(&feed.window), 1);
	}

	#[tokio::test]
	async fn feed_task_cancels_during_history_tail_establishment() {
		let (env, transport) = EnvClient::in_process(8);
		let (requests, responses) = transport.into_parts();
		let (feed, task) = spawn_feed(&env);
		let live = expect_attach(&requests, u64::MAX, 1).await;
		respond(&responses, live, attached(6));
		let history = expect_attach(&requests, 0, 6).await;
		// No history state frame: tail_output cannot have returned yet.
		drop(feed.cancel);
		finish(task).await;
		let mut cancelled = Vec::new();
		for _ in 0..2 {
			let request = receive(&requests).await;
			assert_eq!(request.request_id, 0);
			let Some(client_frame::Body::Cancel(cancel)) = request.body else {
				panic!("expected cancel, got {request:?}");
			};
			let Some(frame::cancel_request::Target::TargetRequestId(id)) = cancel.target else {
				panic!("expected request-scoped cancel");
			};
			cancelled.push(id);
		}
		cancelled.sort_unstable();
		let mut expected = [live, history];
		expected.sort_unstable();
		assert_eq!(cancelled, expected);
		assert!(feed.window.lock().error().is_none());
		assert_eq!(Arc::strong_count(&feed.window), 1);
	}

	#[tokio::test]
	async fn feed_task_maps_process_states() {
		let mut unknown = event(frame::ProcessState::Unspecified, None);
		unknown.process.as_mut().expect("process").state = i32::MAX;
		for (state, expected, terminal) in [
			(event(frame::ProcessState::Starting, None), JobOutputState::Starting, false),
			(event(frame::ProcessState::Ready, None), JobOutputState::Running, false),
			(event(frame::ProcessState::Running, None), JobOutputState::Running, false),
			(
				event(frame::ProcessState::Exited, Some(7)),
				JobOutputState::Exited { code: Some(7) },
				true,
			),
			(event(frame::ProcessState::Exited, None), JobOutputState::Exited { code: None }, true),
			(event(frame::ProcessState::Stopped, None), JobOutputState::Stopped, true),
			(event(frame::ProcessState::Failed, None), JobOutputState::Failed, true),
			(frame::ProcessStateEvent::default(), JobOutputState::Starting, false),
			(unknown, JobOutputState::Starting, false),
		] {
			let (env, transport) = EnvClient::in_process(8);
			let (requests, responses) = transport.into_parts();
			let (feed, task) = spawn_feed(&env);
			let live = expect_attach(&requests, u64::MAX, 1).await;
			respond(&responses, live, attached(0));
			respond(&responses, live, server_frame::Body::ProcessState(state));
			if !terminal {
				// A later error ends a nonterminal feed without overwriting its state.
				respond(
					&responses,
					live,
					server_frame::Body::Error(frame::ProtocolError {
						code: frame::ProtocolErrorCode::NotFound as i32,
						message: "live stream failed".into(),
						..Default::default()
					}),
				);
			}
			finish(task).await;
			if terminal {
				expect_cancel(&requests, live).await;
			}
			let window = feed.window.lock();
			assert_eq!(window.state(), expected);
			assert_eq!(window.error().is_some(), !terminal);
		}
	}

	#[tokio::test]
	async fn feed_task_maps_not_found_to_gone_and_other_open_errors_to_failed() {
		for code in [
			frame::ProtocolErrorCode::NotFound,
			frame::ProtocolErrorCode::PreconditionFailed,
			frame::ProtocolErrorCode::Unsupported,
		] {
			let (env, transport) = EnvClient::in_process(8);
			let (requests, responses) = transport.into_parts();
			let (feed, task) = spawn_feed(&env);
			let live = expect_attach(&requests, u64::MAX, 1).await;
			respond(
				&responses,
				live,
				server_frame::Body::Error(frame::ProtocolError {
					code: code as i32,
					message: "attach rejected".into(),
					..Default::default()
				}),
			);
			finish(task).await;
			let window = feed.window.lock();
			if matches!(
				code,
				frame::ProtocolErrorCode::NotFound | frame::ProtocolErrorCode::PreconditionFailed
			) {
				assert_eq!(window.state(), JobOutputState::Gone);
				assert!(window.error().is_none());
			} else {
				assert_eq!(window.state(), JobOutputState::Starting);
				assert!(matches!(window.error(), Some(ServiceError::Failed(message))
					if message.contains("attach rejected")));
			}
		}
	}

	fn event(state: frame::ProcessState, exit_code: Option<i32>) -> frame::ProcessStateEvent {
		frame::ProcessStateEvent {
			process: Some(frame::ProcessInfo {
				state: state as i32,
				status: Some(frame::ExecStatusMsg { exit_code, ..frame::ExecStatusMsg::default() }),
				..frame::ProcessInfo::default()
			}),
			..frame::ProcessStateEvent::default()
		}
	}

	#[test]
	fn exited_state_carries_its_exit_code_and_ends_the_feed() {
		assert_eq!(
			process_state(&event(frame::ProcessState::Exited, Some(3))),
			(JobOutputState::Exited { code: Some(3) }, true)
		);
	}

	#[test]
	fn running_and_ready_states_keep_the_feed_open() {
		assert_eq!(
			process_state(&event(frame::ProcessState::Running, None)),
			(JobOutputState::Running, false)
		);
		assert_eq!(
			process_state(&event(frame::ProcessState::Ready, None)),
			(JobOutputState::Running, false)
		);
	}

	#[test]
	fn stopped_and_failed_states_end_the_feed() {
		assert_eq!(
			process_state(&event(frame::ProcessState::Stopped, None)),
			(JobOutputState::Stopped, true)
		);
		assert_eq!(
			process_state(&event(frame::ProcessState::Failed, None)),
			(JobOutputState::Failed, true)
		);
	}

	#[test]
	fn a_state_without_a_process_is_not_terminal() {
		assert_eq!(
			process_state(&frame::ProcessStateEvent::default()),
			(JobOutputState::Starting, false)
		);
	}
}
