//! Scoped egress through the live relay, against a broker and a server that the
//! test owns.
//!
//! The broker stands in for the one in `omp-envd`: it listens on a Unix socket
//! and answers HTTP `CONNECT` for one host name. The private network, the relay
//! and the system call filters are the real ones. The test skips on a host that
//! refuses the relay's loopback step, except in a run that sets
//! `OMP_REQUIRE_LIVE_RELAY`, where it fails.

#![cfg(target_os = "linux")]

use std::{
	env,
	io::{self, Read as _, Write as _},
	net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
	os::unix::net::{UnixListener, UnixStream},
	process::{Command, exit},
	thread,
	time::Duration,
};

use omp_sandbox::{Backend, Capability, NetworkMode, Runner, SandboxSpec};

/// Makes this image try every way out, print one line for each and exit.
const PROBE_ARG: &str = "--relay-probe";
const GREETING: &str = "greetings from the server";
/// The port that the relay takes in the private network.
const RELAY_PORT: u16 = 18443;

// The Bubblewrap helper and the sandboxed command are this image again.
#[used]
#[unsafe(link_section = ".init_array")]
static CHILD_ENTRY: extern "C" fn() = {
	extern "C" fn entry() {
		let args: Vec<String> = env::args().skip(1).collect();
		match args.first().map(String::as_str) {
			Some(omp_sandbox::HIDDEN_CHILD_ARG) => match omp_sandbox::run_child_entry() {
				Ok(()) => exit(0),
				Err(error) => {
					eprintln!("sandbox child: {}", omp_sandbox::ErrorChain(&error));
					exit(1);
				},
			},
			Some(PROBE_ARG) => {
				probe(&args[1], &args[2]);
				exit(0);
			},
			_ => {},
		}
	}
	entry
};

fn probe(server_port: &str, broker: &str) {
	let server_port: u16 = server_port.parse().expect("port");
	let report = |name: &str, result: io::Result<String>| match result {
		Ok(text) => println!("{name}: {text}"),
		Err(error) => println!("{name}: error {:?}", error.raw_os_error()),
	};
	for host in ["allowed.test", "denied.test"] {
		report(host, through_relay(host, server_port));
	}
	// 192.0.2.0/24 is reserved for documentation: no host has such an address.
	for (name, address) in
		[("direct", (Ipv4Addr::LOCALHOST, server_port)), ("beyond", (Ipv4Addr::new(192, 0, 2, 1), 9))]
	{
		let connected =
			TcpStream::connect_timeout(&SocketAddr::from(address), Duration::from_secs(3));
		report(name, connected.map(|_| "connected".to_owned()));
	}
	report("broker socket", UnixStream::connect(broker).map(|_| "connected".to_owned()));
	report("listen", TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map(|_| "listening".to_owned()));
}

/// Asks for `host` over the relay and returns the last line of the answer.
fn through_relay(host: &str, port: u16) -> io::Result<String> {
	let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, RELAY_PORT))?;
	stream.set_read_timeout(Some(Duration::from_secs(10)))?;
	write!(stream, "CONNECT {host}:{port} HTTP/1.1\r\n\r\n")?;
	let mut answer = String::new();
	stream.read_to_string(&mut answer)?;
	Ok(answer.lines().last().unwrap_or_default().to_owned())
}

/// Answers one request: `allowed.test` gets the server, every other host a
/// refusal.
fn broker_answer(mut client: UnixStream, server: SocketAddr) -> io::Result<()> {
	client.set_read_timeout(Some(Duration::from_secs(10)))?;
	let mut request = Vec::new();
	let mut byte = [0];
	while !request.ends_with(b"\r\n\r\n") {
		client.read_exact(&mut byte)?;
		request.push(byte[0]);
	}
	if !request.starts_with(b"CONNECT allowed.test:") {
		return client.write_all(b"HTTP/1.1 403 Forbidden\r\n");
	}
	let mut server = TcpStream::connect(server)?;
	client.write_all(b"HTTP/1.1 200 OK\r\n\r\n")?;
	io::copy(&mut server, &mut client).map(drop)
}

#[test]
fn live_scoped_egress_reaches_the_allowed_host_through_the_relay_only() {
	if let Err(error) = omp_sandbox::scoped_relay_loopback() {
		assert!(
			env::var_os("OMP_REQUIRE_LIVE_RELAY").is_none(),
			"OMP_REQUIRE_LIVE_RELAY is set but: {}",
			omp_sandbox::ErrorChain(&error)
		);
		eprintln!("skipped: {}", omp_sandbox::ErrorChain(&error));
		return;
	}
	let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("server");
	let address = server.local_addr().expect("server address");
	thread::spawn(move || {
		for client in server.incoming() {
			let _ = client.and_then(|mut client| client.write_all(GREETING.as_bytes()));
		}
	});
	let directory = tempfile::tempdir().expect("broker directory");
	let socket = directory.path().join("broker.sock");
	let broker = UnixListener::bind(&socket).expect("broker");
	thread::spawn(move || {
		for client in broker.incoming() {
			let _ = client.and_then(|client| broker_answer(client, address));
		}
	});

	let image = env::current_exe().expect("test image");
	let port = address.port().to_string();
	let control = Command::new(&image)
		.args([PROBE_ARG, &port])
		.arg(&socket)
		.output()
		.expect("probe without a sandbox");
	let control = String::from_utf8_lossy(&control.stdout).into_owned();
	for reached in ["direct: connected", "broker socket: connected", "listen: listening"] {
		assert!(control.lines().any(|line| line == reached), "{reached:?} is not in {control}");
	}

	let mut spec = SandboxSpec::new(&image);
	spec.args([PROBE_ARG, &port]).arg(&socket);
	spec.set_network(NetworkMode::Outbound);
	spec
		.set_proxy_endpoint(RELAY_PORT, Some(&socket))
		.expect("proxy endpoint");
	spec.tolerate_missing(Capability::IpcRestrict);
	let runner = Runner::for_backend(Backend::Bubblewrap);
	let plan = runner.compile(&spec).expect("Bubblewrap plan");
	let prepared = runner.prepare(plan, &spec).expect("prepared Bubblewrap");
	let output = prepared
		.command()
		.expect("command")
		.output()
		.expect("launch the probe");
	assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
	let refused = libc::EPERM;
	assert_eq!(
		String::from_utf8_lossy(&output.stdout),
		format!(
			"allowed.test: {GREETING}\ndenied.test: HTTP/1.1 403 Forbidden\ndirect: error \
			 Some({})\nbeyond: error Some({})\nbroker socket: error Some({refused})\nlisten: error \
			 Some({refused})\n",
			libc::ECONNREFUSED,
			libc::ENETUNREACH,
		)
	);
}
