//! Parent-side dial broker for sandboxed extension hosts (ADR 0075).
//!
//! A host whose sandbox cannot grant the Environment DATA socket by path
//! receives one end of a socketpair as an inherited descriptor. For each
//! [`DIAL_REQUEST`] byte on it, the broker connects to the one endpoint fixed
//! at spawn and returns that connected stream as `SCM_RIGHTS`. The host never
//! names a path, supplies no address, and gains no authority a path grant would
//! not have given it: it reaches only its own listener, exactly as the path
//! transport allowed.

use std::{io, os::fd::AsFd, path::PathBuf};

use omp_env::fd_pass::{DIAL_CONNECTED, DIAL_REFUSED, DIAL_REQUEST, send_byte};
use tokio::{
	io::{AsyncReadExt, Interest},
	net::UnixStream,
	task::JoinHandle,
};

/// Owns the task that answers one extension host's dial requests.
///
/// Dropping it stops the task, so a killed or restarted host leaves no broker
/// behind; a new spawn makes a new pair.
#[derive(Debug)]
pub struct DialBroker {
	task: JoinHandle<()>,
}

impl DialBroker {
	/// Starts serving `requests`, the parent end of the dial socketpair, for the
	/// extension DATA listener at `endpoint`.
	pub fn spawn(requests: UnixStream, endpoint: PathBuf) -> Self {
		Self { task: tokio::spawn(serve(requests, endpoint)) }
	}
}

impl Drop for DialBroker {
	fn drop(&mut self) {
		self.task.abort();
	}
}

/// Answers requests one at a time until the host closes its end or sends
/// anything other than [`DIAL_REQUEST`].
async fn serve(mut requests: UnixStream, endpoint: PathBuf) {
	loop {
		match requests.read_u8().await {
			Ok(DIAL_REQUEST) => {},
			Ok(byte) => {
				tracing::warn!(byte, "extension host sent an unknown dial request; closing the broker");
				return;
			},
			Err(error) => {
				if error.kind() != io::ErrorKind::UnexpectedEof {
					tracing::debug!(%error, "extension dial request channel failed");
				}
				return;
			},
		}
		if let Err(error) = answer(&requests, &endpoint).await {
			tracing::debug!(%error, "extension dial reply failed; closing the broker");
			return;
		}
	}
}

/// Connects once and replies with the stream, or with a refusal.
async fn answer(requests: &UnixStream, endpoint: &std::path::Path) -> io::Result<()> {
	match UnixStream::connect(endpoint).await {
		Ok(stream) => {
			// The connection stays non-blocking: the host registers it with its own
			// reactor. The parent keeps no copy once the reply is sent.
			let stream = stream.into_std()?;
			requests
				.async_io(Interest::WRITABLE, || {
					send_byte(requests.as_fd(), DIAL_CONNECTED, Some(stream.as_fd()))
				})
				.await
		},
		Err(error) => {
			tracing::debug!(%error, "extension dial refused: DATA listener unreachable");
			requests
				.async_io(Interest::WRITABLE, || send_byte(requests.as_fd(), DIAL_REFUSED, None))
				.await
		},
	}
}

#[cfg(test)]
mod tests {
	use std::{
		io::{Read, Write},
		os::fd::AsFd,
	};

	use omp_env::fd_pass::recv_byte;
	use tokio::{io::AsyncWriteExt, net::UnixListener};

	use super::*;

	/// Plays the host: asks for one connection and returns the reply.
	async fn dial(host: &mut UnixStream) -> io::Result<(u8, Option<std::os::fd::OwnedFd>)> {
		host.write_u8(DIAL_REQUEST).await?;
		host
			.async_io(Interest::READABLE, || recv_byte(host.as_fd()))
			.await
	}

	#[tokio::test]
	async fn a_request_returns_a_connection_to_the_fixed_endpoint() {
		let root = tempfile::tempdir().expect("temporary root");
		let endpoint = root.path().join("data.sock");
		let listener = UnixListener::bind(&endpoint).expect("DATA listener");
		let (parent, mut host) = UnixStream::pair().expect("dial pair");
		let _broker = DialBroker::spawn(parent, endpoint);

		let (status, descriptor) = dial(&mut host).await.expect("reply");
		assert_eq!(status, DIAL_CONNECTED);
		let mut client = std::os::unix::net::UnixStream::from(descriptor.expect("descriptor"));
		client.write_all(b"hello").expect("write to the listener");
		let (server, _) = listener.accept().await.expect("accepted connection");
		let mut server = server.into_std().expect("std stream");
		server.set_nonblocking(false).expect("blocking read");
		let mut bytes = [0_u8; 5];
		server.read_exact(&mut bytes).expect("read");
		assert_eq!(&bytes, b"hello");
	}

	#[tokio::test]
	async fn each_request_makes_a_new_connection_so_redial_works() {
		let root = tempfile::tempdir().expect("temporary root");
		let endpoint = root.path().join("data.sock");
		let listener = UnixListener::bind(&endpoint).expect("DATA listener");
		let (parent, mut host) = UnixStream::pair().expect("dial pair");
		let _broker = DialBroker::spawn(parent, endpoint);

		for _ in 0..2 {
			let (status, descriptor) = dial(&mut host).await.expect("reply");
			assert_eq!(status, DIAL_CONNECTED);
			assert!(descriptor.is_some());
			listener
				.accept()
				.await
				.expect("one accepted connection per request");
		}
	}

	#[tokio::test]
	async fn an_unreachable_listener_is_refused_without_a_descriptor() {
		let root = tempfile::tempdir().expect("temporary root");
		let (parent, mut host) = UnixStream::pair().expect("dial pair");
		let _broker = DialBroker::spawn(parent, root.path().join("missing.sock"));

		let (status, descriptor) = dial(&mut host).await.expect("reply");
		assert_eq!(status, DIAL_REFUSED);
		assert!(descriptor.is_none());
		// A refusal does not end the broker: a later request is answered too.
		let (status, _) = dial(&mut host).await.expect("second reply");
		assert_eq!(status, DIAL_REFUSED);
	}

	#[tokio::test]
	async fn anything_but_the_request_byte_closes_the_broker() {
		let root = tempfile::tempdir().expect("temporary root");
		let endpoint = root.path().join("data.sock");
		let _listener = UnixListener::bind(&endpoint).expect("DATA listener");
		let (parent, mut host) = UnixStream::pair().expect("dial pair");
		let _broker = DialBroker::spawn(parent, endpoint);

		host.write_u8(DIAL_REQUEST ^ 0xff).await.expect("write");
		let error = host
			.async_io(Interest::READABLE, || recv_byte(host.as_fd()))
			.await
			.expect_err("the broker must close without a reply");
		assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
	}
}
