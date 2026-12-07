//! One-byte replies that carry an open descriptor over a Unix stream socket.
//!
//! A sandboxed extension host on Linux may not name the Environment DATA socket
//! by path. It writes [`DIAL_REQUEST`] on an inherited descriptor and the
//! parent answers with one status byte and, on success, a freshly connected
//! stream attached as `SCM_RIGHTS` (ADR 0075). The child never receives a path.

use std::{
	io, mem,
	os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
	ptr,
};

use nix::libc;

/// Byte the host writes to ask for one new DATA connection.
pub const DIAL_REQUEST: u8 = 0x44;
/// Status byte: a connected descriptor is attached to this reply.
pub const DIAL_CONNECTED: u8 = 0;
/// Status byte: the parent could not connect; no descriptor is attached.
pub const DIAL_REFUSED: u8 = 1;

/// Upper bound for the control buffer: one `SCM_RIGHTS` header and four
/// descriptors, in 8-byte units so the buffer is aligned for `cmsghdr`.
const CONTROL_WORDS: usize = 8;

#[cfg(any(target_os = "linux", target_os = "android"))]
const SEND_FLAGS: libc::c_int = libc::MSG_NOSIGNAL;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const SEND_FLAGS: libc::c_int = 0;

#[cfg(any(target_os = "linux", target_os = "android"))]
const RECV_FLAGS: libc::c_int = libc::MSG_CMSG_CLOEXEC;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const RECV_FLAGS: libc::c_int = 0;

/// Sends one byte, with `descriptor` attached when it is `Some`.
///
/// # Errors
/// Returns the operating-system error from `sendmsg`; a would-block result is
/// returned as-is so a caller on a non-blocking socket can wait and retry.
pub fn send_byte(
	socket: BorrowedFd<'_>,
	byte: u8,
	descriptor: Option<BorrowedFd<'_>>,
) -> io::Result<()> {
	let mut payload = byte;
	let mut iov = libc::iovec { iov_base: (&raw mut payload).cast(), iov_len: 1 };
	let mut control = [0_u64; CONTROL_WORDS];
	// SAFETY: an all-zero `msghdr` is a valid empty message.
	let mut message: libc::msghdr = unsafe { mem::zeroed() };
	message.msg_iov = &raw mut iov;
	message.msg_iovlen = 1;
	if let Some(descriptor) = descriptor {
		// SAFETY: `CMSG_SPACE` is a pure size computation.
		let space = unsafe { libc::CMSG_SPACE(mem::size_of::<RawFd>() as libc::c_uint) };
		debug_assert!(space as usize <= mem::size_of_val(&control));
		message.msg_control = control.as_mut_ptr().cast();
		message.msg_controllen = space as _;
		// SAFETY: `msg_control` points at `control`, which is aligned for
		// `cmsghdr` and at least `CMSG_SPACE(4)` bytes long, so the first header
		// and the `RawFd` payload slot inside it are valid for writes.
		unsafe {
			let header = libc::CMSG_FIRSTHDR(&raw const message);
			(*header).cmsg_level = libc::SOL_SOCKET;
			(*header).cmsg_type = libc::SCM_RIGHTS;
			(*header).cmsg_len = libc::CMSG_LEN(mem::size_of::<RawFd>() as libc::c_uint) as _;
			ptr::write_unaligned(libc::CMSG_DATA(header).cast::<RawFd>(), descriptor.as_raw_fd());
		}
	}
	loop {
		// SAFETY: `message` and everything it points at (`iov`, `payload`,
		// `control`) live until this call returns.
		let sent = unsafe { libc::sendmsg(socket.as_raw_fd(), &raw const message, SEND_FLAGS) };
		match sent {
			1 => return Ok(()),
			-1 => {
				let error = io::Error::last_os_error();
				if error.kind() != io::ErrorKind::Interrupted {
					return Err(error);
				}
			},
			_ => return Err(io::Error::from(io::ErrorKind::WriteZero)),
		}
	}
}

/// Receives one byte and the descriptor attached to it, if any.
///
/// Every attached descriptor is closed except the first, which is returned with
/// close-on-exec set.
///
/// # Errors
/// Returns the operating-system error from `recvmsg`, `UnexpectedEof` when the
/// peer closed, and `InvalidData` when the control data was truncated or was
/// not `SCM_RIGHTS`.
pub fn recv_byte(socket: BorrowedFd<'_>) -> io::Result<(u8, Option<OwnedFd>)> {
	let mut payload = 0_u8;
	let mut iov = libc::iovec { iov_base: (&raw mut payload).cast(), iov_len: 1 };
	let mut control = [0_u64; CONTROL_WORDS];
	// SAFETY: an all-zero `msghdr` is a valid empty message.
	let mut message: libc::msghdr = unsafe { mem::zeroed() };
	message.msg_iov = &raw mut iov;
	message.msg_iovlen = 1;
	message.msg_control = control.as_mut_ptr().cast();
	message.msg_controllen = mem::size_of_val(&control) as _;
	loop {
		// SAFETY: `message` and everything it points at live until this call
		// returns, and `control` is aligned for `cmsghdr`.
		let received = unsafe { libc::recvmsg(socket.as_raw_fd(), &raw mut message, RECV_FLAGS) };
		if received == -1 {
			let error = io::Error::last_os_error();
			if error.kind() == io::ErrorKind::Interrupted {
				continue;
			}
			return Err(error);
		}
		if received == 0 {
			return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
		}
		break;
	}
	let mut first: Option<OwnedFd> = None;
	// SAFETY: the kernel filled `message` and `control`; the header pointers
	// returned by the `CMSG_*` helpers stay inside `control`, and each `RawFd`
	// is read unaligned from its payload and wrapped exactly once.
	let rights = unsafe {
		let mut rights = true;
		let mut header = libc::CMSG_FIRSTHDR(&raw const message);
		while !header.is_null() {
			if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
				let data = libc::CMSG_DATA(header).cast::<RawFd>();
				let length = (*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
				for index in 0..length / mem::size_of::<RawFd>() {
					let owned = OwnedFd::from_raw_fd(ptr::read_unaligned(data.add(index)));
					if first.is_none() {
						first = Some(owned);
					}
				}
			} else {
				rights = false;
			}
			header = libc::CMSG_NXTHDR(&raw const message, header);
		}
		rights
	};
	if message.msg_flags & libc::MSG_CTRUNC != 0 || !rights {
		return Err(io::Error::new(
			io::ErrorKind::InvalidData,
			"descriptor reply carried truncated or unexpected control data",
		));
	}
	#[cfg(not(any(target_os = "linux", target_os = "android")))]
	if let Some(descriptor) = &first {
		// SAFETY: `descriptor` is open and owned here.
		if unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
			return Err(io::Error::last_os_error());
		}
	}
	Ok((payload, first))
}

#[cfg(test)]
mod tests {
	use std::{
		io::{Read, Write},
		os::{fd::AsFd, unix::net::UnixStream},
	};

	use super::*;

	#[test]
	fn a_connected_descriptor_arrives_usable_and_close_on_exec() {
		let (parent, child) = UnixStream::pair().expect("dial pair");
		let (served, peer) = UnixStream::pair().expect("data pair");

		send_byte(parent.as_fd(), DIAL_CONNECTED, Some(served.as_fd())).expect("send");
		drop(served);
		let (status, descriptor) = recv_byte(child.as_fd()).expect("receive");

		assert_eq!(status, DIAL_CONNECTED);
		let mut received = UnixStream::from(descriptor.expect("attached descriptor"));
		received
			.write_all(b"ping")
			.expect("write through the received descriptor");
		let mut peer = peer;
		let mut bytes = [0_u8; 4];
		peer.read_exact(&mut bytes).expect("peer read");
		assert_eq!(&bytes, b"ping");
		// SAFETY: `received` owns an open descriptor.
		let flags = unsafe { libc::fcntl(received.as_raw_fd(), libc::F_GETFD) };
		assert!(
			flags != -1 && flags & libc::FD_CLOEXEC != 0,
			"received descriptor must be close-on-exec"
		);
	}

	#[test]
	fn a_refusal_carries_no_descriptor() {
		let (parent, child) = UnixStream::pair().expect("dial pair");
		send_byte(parent.as_fd(), DIAL_REFUSED, None).expect("send");
		let (status, descriptor) = recv_byte(child.as_fd()).expect("receive");
		assert_eq!(status, DIAL_REFUSED);
		assert!(descriptor.is_none());
	}

	#[test]
	fn a_closed_peer_is_an_unexpected_eof() {
		let (parent, child) = UnixStream::pair().expect("dial pair");
		drop(parent);
		let error = recv_byte(child.as_fd()).expect_err("closed peer");
		assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
	}
}
