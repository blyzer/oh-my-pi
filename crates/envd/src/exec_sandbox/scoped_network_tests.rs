//! The default network mode end to end: the real broker, the real relay and a
//! real sandboxed command, with a server that the test owns.
//!
//! Skips on a host that refuses the relay's loopback step, except in a run that
//! sets `OMP_REQUIRE_LIVE_RELAY`, where it fails.

use std::{
	env,
	io::{Read as _, Write as _},
	net::{Ipv4Addr, TcpListener, TcpStream},
	thread,
};

use omp_core::Str;
use omp_proto::env::v1::ExecOutcome;

use super::{ExecSandboxMode, SandboxSettings, tests::run_in_session};

const GREETING: &str = "greetings from the server";

/// Fetches from the allowed server, from the same server on a port and under a
/// name that no rule allows, and then without the proxy.
const PROBE: &str = r#"
import socket, sys, urllib.request
allowed, other = map(int, sys.argv[1:])
def fetch(url):
    try:
        return urllib.request.urlopen(url, timeout=10).read().decode()
    except Exception as error:
        return "refused %s" % getattr(error, "code", error)
def direct(port):
    try:
        socket.create_connection(("127.0.0.1", port), 5)
        return "connected"
    except OSError as error:
        return "errno %s" % error.errno
print("allowed:", fetch("http://localhost:%d/" % allowed))
print("port:", fetch("http://localhost:%d/" % other))
print("name:", fetch("http://denied.invalid:%d/" % allowed))
print("direct:", direct(allowed))
"#;

/// Answers every request with [`GREETING`] and returns the port.
fn server() -> u16 {
	let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("server");
	let port = listener.local_addr().expect("address").port();
	thread::spawn(move || {
		for mut client in listener.incoming().flatten() {
			// The whole head: closing over unread bytes would reset the connection.
			let mut head = Vec::new();
			let mut byte = [0];
			while !head.ends_with(b"\r\n\r\n") && client.read(&mut byte).is_ok_and(|read| read == 1) {
				head.push(byte[0]);
			}
			let _ = write!(
				client,
				"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{GREETING}",
				GREETING.len()
			);
		}
	});
	port
}

#[tokio::test]
async fn live_scoped_network_reaches_the_allowed_host_and_nothing_else() {
	if let Err(error) = omp_sandbox::scoped_relay_loopback() {
		assert!(
			env::var_os("OMP_REQUIRE_LIVE_RELAY").is_none(),
			"OMP_REQUIRE_LIVE_RELAY is set but: {error}"
		);
		return;
	}
	let (allowed, other) = (server(), server());
	for port in [allowed, other] {
		TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("the host reaches the server");
	}
	let root = tempfile::tempdir().expect("workspace");
	let workspace = root.path().canonicalize().expect("canonical workspace");
	std::fs::write(workspace.join("probe.py"), PROBE).expect("probe");
	let host = crate::exec::ExecHost::new();
	host.configure_sandbox(
		&SandboxSettings {
			mode: ExecSandboxMode::WorkspaceWrite,
			allow_domains: vec![Str::new_static("localhost")],
			allow_ports: vec![allowed],
			allow_localhost: true,
			..SandboxSettings::default()
		},
		&workspace,
	);
	let script = format!("python3 probe.py {allowed} {other}");
	let (outcome, output) = run_in_session(&host, &workspace, &script).await;
	assert_eq!(outcome, ExecOutcome::Exited as i32, "{output}");
	for line in [
		format!("allowed: {GREETING}"),
		"port: refused 403".to_owned(),
		"name: refused 403".to_owned(),
		format!("direct: errno {}", libc::ECONNREFUSED),
	] {
		assert!(output.lines().any(|printed| printed.trim_end() == line), "no {line:?} in: {output}");
	}
}
