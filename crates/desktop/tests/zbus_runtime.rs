//! zbus must run on tokio here, never on its own `async-io` executor.
//!
//! The atspi crates compile zbus's `async-io` feature in and Cargo cannot turn
//! it off (`scripts/check-async-executors.py`). zbus then chooses at run time:
//! a connection built inside a tokio runtime uses tokio, one built outside
//! starts a driver thread of its own. `linux/ax.rs` builds its connection
//! inside a current-thread tokio runtime; this test does the same and lists the
//! threads.
#![cfg(target_os = "linux")]

use std::{fs, os::unix::net::UnixStream};

use atspi::zbus::{self, Connection, Guid, connection::Builder};

/// Threads that only zbus's `async-io` backend creates. Linux cuts a thread
/// name at 15 bytes.
fn async_io_threads() -> Vec<String> {
	fs::read_dir("/proc/self/task")
		.expect("list threads")
		.filter_map(|task| fs::read_to_string(task.ok()?.path().join("comm")).ok())
		.map(|name| name.trim().to_owned())
		.filter(|name| name == "async-io" || name.starts_with("zbus::"))
		.collect()
}

async fn pair(server: Builder<'_>, client: Builder<'_>) -> zbus::Result<(Connection, Connection)> {
	let server = server.server(Guid::generate())?.p2p().build();
	futures::try_join!(server, client.p2p().build())
}

// One test, so that the control cannot run before or beside the case it checks:
// its threads stay alive in this process.
#[test]
fn a_connection_built_inside_tokio_starts_no_async_io_thread() {
	let runtime = tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()
		.expect("runtime");
	let connections = runtime.block_on(async {
		let (a, b) = UnixStream::pair().expect("socket pair");
		for socket in [&a, &b] {
			socket.set_nonblocking(true).expect("nonblocking");
		}
		let a = tokio::net::UnixStream::from_std(a).expect("tokio socket");
		let b = tokio::net::UnixStream::from_std(b).expect("tokio socket");
		pair(Builder::unix_stream(a), Builder::unix_stream(b))
			.await
			.expect("p2p connection")
	});
	assert_eq!(async_io_threads(), Vec::<String>::new());

	// Control: the same connection outside tokio does start them, so the
	// assertion above can fail.
	let (a, b) = UnixStream::pair().expect("socket pair");
	let control = futures::executor::block_on(pair(
		Builder::async_io_unix_stream(a),
		Builder::async_io_unix_stream(b),
	))
	.expect("p2p connection");
	assert!(!async_io_threads().is_empty(), "the detector sees no async-io thread");
	drop((connections, control));
}
