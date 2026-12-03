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
	let mut tail = match env.tail_output(request).await {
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

/// An attach rejected as not found means the process or its generation is gone;
/// any other failure is shown once in the inspector.
fn record_open_error(window: &Mutex<OutputWindow>, error: ClientError) {
	let mut window = window.lock();
	match error {
		ClientError::Protocol(protocol)
			if protocol.code == frame::ProtocolErrorCode::NotFound as i32 =>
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
	use super::*;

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
