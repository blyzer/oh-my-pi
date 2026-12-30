//! Session-owned, policy-enforcing forward proxy for scoped sandbox networking.

#[cfg(unix)]
use std::os::{
	fd::{AsFd as _, AsRawFd as _, BorrowedFd},
	unix::net::{UnixListener, UnixStream},
};
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::{
	io::{self, BufRead, BufReader, Read, Write},
	net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicUsize, Ordering},
	},
	thread::{self, JoinHandle},
	time::{Duration, Instant},
};

use omp_core::{FastHashMap, Str, Ulid, encoding::base64};
use omp_sandbox::{AcceptBackoff, AcceptFailure};
use parking_lot::{Mutex, RwLock};
use smallvec::SmallVec;
#[cfg(target_os = "linux")]
use tempfile::TempDir;
use url::Url;

use crate::exec_settings::SandboxSettings;

const MAX_CONNECTIONS: usize = 32;
const MAX_LINGERING_REJECTIONS: usize = MAX_CONNECTIONS;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_HEADER_COUNT: usize = 128;
const MAX_TLS_CLIENT_HELLO_BYTES: usize = 64 * 1024;
const MAX_TLS_RECORD_BYTES: usize = 16 * 1024;
const MAX_ATTEMPTS: usize = 64;
const DENIAL_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_DENIAL_DRAIN_BYTES: usize = 1024 * 1024;

/// Why the egress broker refused one connection. Only the sandbox's own policy
/// ([`Self::Policy`] and [`Self::DenyListed`]) is answered with the policy
/// denial (`403` and `X-Omp-Policy-Blocked`); a fail-closed cause is answered
/// `502` with `X-Omp-Broker-Refused: <cause>`, so a client that prints the
/// broker's response headers never shows the policy marker for a refusal the
/// sandbox's policy did not make.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, strum::IntoStaticStr, thiserror::Error)]
#[strum(serialize_all = "kebab-case")]
pub(crate) enum BrokerRefusal {
	/// The port or the allowlist refused the host. The only cause the user can
	/// amend: an approval admits the endpoint for one rerun, or for the rest of
	/// the session.
	#[error("the scoped network policy does not allow the host")]
	Policy,
	/// An explicit `sv_sandbox_deny_domains` rule refused the host. It beats
	/// every approval, once or for the session, so it is never amendable and
	/// never prompts: only the user's configuration can lift it.
	#[error("an sv_sandbox_deny_domains rule denies the host")]
	DenyListed,
	/// The host was allowed, but its name did not resolve to any address.
	#[error("the allowed host did not resolve")]
	Unresolved,
	/// The host is, or resolves to, an address scoped networking never
	/// reaches: loopback without the localhost grant, or a private, link-local
	/// or otherwise non-public address. Approving it could not help.
	#[error("the host is or resolves to an address scoped networking never reaches")]
	NonRoutable,
	/// The host was allowed and resolved, but every connection to it failed.
	#[error("every connection to the allowed host failed")]
	Upstream,
}

impl BrokerRefusal {
	/// Fails closed: the user cannot amend the refusal for a rerun.
	const fn fails_closed(self) -> bool {
		!matches!(self, Self::Policy)
	}
}

/// The broker's refusal recorded for one execution attempt.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct BrokerDenial {
	/// Requested host, lowercased with trailing dots trimmed. The sandboxed
	/// client chose it, so it is untrusted text.
	pub(crate) host:  Str,
	/// Requested TCP port.
	pub(crate) port:  u16,
	/// Why the broker refused it.
	pub(crate) cause: BrokerRefusal,
}

/// The network endpoints one approval binding approved for the rest of its
/// session, derived from its journaled session-scoped `sandbox_amendment`
/// decisions. Clones share one set.
///
/// A binding is one relay connection on the project daemon, or the in-process
/// route a composition binds; its grants never reach a command another binding
/// issued. The set is a cache, never the authority: it is cleared when its
/// connection closes, when the route is rebound, when the conversation is
/// rewound and when the session switches to another one, and refills from the
/// journal through the approval desk's session replay, one refused attempt per
/// endpoint.
///
/// Keyed by the host as the broker records it (lowercase, trailing dots
/// trimmed), so a lookup with that spelling allocates nothing.
#[derive(Clone, Default)]
pub struct EgressGrants(Arc<RwLock<FastHashMap<Str, SmallVec<u16, 2>>>>);

impl EgressGrants {
	/// Approves `host:port` for the rest of the binding's session. The host is
	/// normalized as the broker normalizes requests.
	pub fn insert(&self, host: &str, port: u16) {
		let host = normalize_host(host);
		let mut grants = self.0.write();
		match grants.get_mut(host.as_str()) {
			Some(ports) if ports.contains(&port) => {},
			Some(ports) => ports.push(port),
			None => {
				let mut ports = SmallVec::new();
				ports.push(port);
				grants.insert(Str::from(host), ports);
			},
		}
	}

	/// Whether `host:port` was approved for the session. `host` is spelled as
	/// the broker records it: lowercase, trailing dots trimmed.
	pub fn covers(&self, host: &str, port: u16) -> bool {
		self
			.0
			.read()
			.get(host)
			.is_some_and(|ports| ports.contains(&port))
	}

	/// Drops every grant: its connection closed, its route was rebound, or the
	/// conversation that journaled it was rewound or switched to another
	/// session.
	pub fn clear(&self) {
		self.0.write().clear();
	}
}

/// One live attempt capability: the refusal it recorded so far, and the
/// session grants of the approval binding whose command it runs.
struct Attempt {
	refusal: Option<BrokerDenial>,
	grants:  Option<EgressGrants>,
}

/// Live attempt capabilities by token.
type Attempts = Arc<Mutex<FastHashMap<Str, Attempt>>>;

/// A session-owned scoped egress broker. It exposes a loopback listener on
/// macOS and an owned Unix socket on Linux, so an untrusted command can reach
/// it only through its platform-specific sandbox relay.
pub(crate) struct ScopedProxy {
	port:      u16,
	#[cfg(target_os = "linux")]
	socket:    PathBuf,
	attempts:  Attempts,
	/// Stops and joins the listener thread when the broker drops. Declared
	/// before `_temp`, so on Linux the thread ends before its socket's
	/// directory is removed.
	_listener: ListenerThread,
	#[cfg(target_os = "linux")]
	_temp:     TempDir,
}

impl ScopedProxy {
	/// Starts a broker whose base policy is immutable for this execution
	/// session. The session grants an attempt carries are live: an endpoint
	/// approved for the session passes every attempt of that binding at once,
	/// with no new broker and no recompiled sandbox profile.
	pub(crate) fn start(settings: &SandboxSettings) -> io::Result<Self> {
		Self::start_with_amendment(settings, None)
	}

	/// Starts a fresh one-shot broker that additionally allows one exact
	/// approved endpoint without broadening its base policy.
	pub(crate) fn start_with_amendment(
		settings: &SandboxSettings,
		amendment: Option<(&Str, u16)>,
	) -> io::Result<Self> {
		let attempts = Arc::new(Mutex::new(FastHashMap::default()));
		let policy = ProxyPolicy::from_settings(settings, amendment, Arc::clone(&attempts));
		let live = Arc::new(AtomicUsize::new(0));

		#[cfg(target_os = "linux")]
		{
			let temp = tempfile::Builder::new()
				.prefix("omp-scoped-proxy-")
				.tempdir()?;
			let socket = temp.path().join("broker.sock");
			let listener = UnixListener::bind(&socket)?;
			use std::os::unix::fs::PermissionsExt as _;
			std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
			// A port is scoped to Bubblewrap's private network namespace. Reserving one
			// on the host selects a nonzero port without granting host reachability.
			let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
				.local_addr()?
				.port();
			let listener = spawn_listener("omp-scoped-proxy", listener, policy, live)?;
			return Ok(Self { port, socket, attempts, _listener: listener, _temp: temp });
		}

		#[cfg(not(target_os = "linux"))]
		{
			let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
			let port = listener.local_addr()?.port();
			let listener = spawn_listener("omp-scoped-proxy", listener, policy, live)?;
			Ok(Self { port, attempts, _listener: listener })
		}
	}

	/// Registers a unique execution attempt capability and returns its opaque
	/// token. `grants` are the session grants of the approval binding whose
	/// command the attempt runs, if any; the broker consults them live.
	pub(crate) fn begin_attempt(&self, grants: Option<EgressGrants>) -> Str {
		let token = Str::from(Ulid::generate().to_string());
		let mut attempts = self.attempts.lock();
		if attempts.len() >= MAX_ATTEMPTS
			&& let Some(expired) = attempts.keys().next().cloned()
		{
			attempts.remove(&expired);
		}
		attempts.insert(token.clone(), Attempt { refusal: None, grants });
		token
	}

	/// Consumes this capability's refusal and invalidates it.
	pub(crate) fn finish_attempt(&self, token: &Str) -> Option<BrokerDenial> {
		self
			.attempts
			.lock()
			.remove(token)
			.and_then(|attempt| attempt.refusal)
	}

	/// Returns an HTTP proxy URL carrying this attempt capability.
	pub(crate) fn http_url(&self, token: &Str) -> String {
		format!("http://omp:{token}@127.0.0.1:{}", self.port)
	}

	/// Returns a SOCKS5 proxy URL carrying this attempt capability.
	pub(crate) fn socks_url(&self, token: &Str) -> String {
		format!("socks5h://omp:{token}@127.0.0.1:{}", self.port)
	}

	/// Returns the loopback TCP port a sandboxed command must proxy through.
	pub(crate) const fn port(&self) -> u16 {
		self.port
	}

	/// Returns the owned Unix broker endpoint used by the Linux namespace relay.
	#[cfg(target_os = "linux")]
	pub(crate) fn socket(&self) -> &Path {
		&self.socket
	}
}

trait ClientStream: Read + Write + Send + 'static + Sized {
	fn duplicate(&self) -> io::Result<Self>;
	fn set_idle_timeout(&self) -> io::Result<()>;
	fn close(&self) -> io::Result<()>;
	fn shutdown_write(&self) -> io::Result<()>;
	fn set_blocking(&self) -> io::Result<()>;
	fn set_drain_timeout(&self, timeout: Duration) -> io::Result<()>;
}

impl ClientStream for TcpStream {
	fn duplicate(&self) -> io::Result<Self> {
		self.try_clone()
	}

	fn set_idle_timeout(&self) -> io::Result<()> {
		self.set_read_timeout(Some(IDLE_TIMEOUT))?;
		self.set_write_timeout(Some(IDLE_TIMEOUT))
	}

	fn close(&self) -> io::Result<()> {
		self.shutdown(std::net::Shutdown::Both)
	}

	fn shutdown_write(&self) -> io::Result<()> {
		self.shutdown(std::net::Shutdown::Write)
	}

	fn set_blocking(&self) -> io::Result<()> {
		self.set_nonblocking(false)
	}

	fn set_drain_timeout(&self, timeout: Duration) -> io::Result<()> {
		self.set_read_timeout(Some(timeout))
	}
}

#[cfg(unix)]
impl ClientStream for UnixStream {
	fn duplicate(&self) -> io::Result<Self> {
		self.try_clone()
	}

	fn set_idle_timeout(&self) -> io::Result<()> {
		self.set_read_timeout(Some(IDLE_TIMEOUT))?;
		self.set_write_timeout(Some(IDLE_TIMEOUT))
	}

	fn close(&self) -> io::Result<()> {
		self.shutdown(std::net::Shutdown::Both)
	}

	fn shutdown_write(&self) -> io::Result<()> {
		self.shutdown(std::net::Shutdown::Write)
	}

	fn set_blocking(&self) -> io::Result<()> {
		self.set_nonblocking(false)
	}

	fn set_drain_timeout(&self, timeout: Duration) -> io::Result<()> {
		self.set_read_timeout(Some(timeout))
	}
}

trait BrokerListener: Send + 'static {
	type Stream: ClientStream;
	fn accept(&self) -> io::Result<Self::Stream>;
	/// Makes `accept` report `WouldBlock` instead of waiting. The listener
	/// thread waits in `poll` first, and a connection its peer abandons
	/// between that wait and `accept` must not leave the thread blocked where
	/// its stop signal cannot reach it.
	#[cfg(unix)]
	fn make_nonblocking(&self) -> io::Result<()>;
	/// The descriptor `poll` watches for a pending connection.
	#[cfg(unix)]
	fn descriptor(&self) -> BorrowedFd<'_>;
	/// The address one connection to which wakes a blocked `accept`.
	#[cfg(not(unix))]
	fn address(&self) -> io::Result<SocketAddr>;
}

impl BrokerListener for TcpListener {
	type Stream = TcpStream;

	fn accept(&self) -> io::Result<Self::Stream> {
		TcpListener::accept(self).map(|(stream, _)| stream)
	}

	#[cfg(unix)]
	fn make_nonblocking(&self) -> io::Result<()> {
		self.set_nonblocking(true)
	}

	#[cfg(unix)]
	fn descriptor(&self) -> BorrowedFd<'_> {
		self.as_fd()
	}

	#[cfg(not(unix))]
	fn address(&self) -> io::Result<SocketAddr> {
		self.local_addr()
	}
}

#[cfg(unix)]
impl BrokerListener for UnixListener {
	type Stream = UnixStream;

	fn accept(&self) -> io::Result<Self::Stream> {
		UnixListener::accept(self).map(|(stream, _)| stream)
	}

	fn make_nonblocking(&self) -> io::Result<()> {
		self.set_nonblocking(true)
	}

	fn descriptor(&self) -> BorrowedFd<'_> {
		self.as_fd()
	}
}

/// A running broker listener thread and the means to stop it. Dropping it
/// raises the shutdown flag, wakes the thread and joins it.
struct ListenerThread {
	/// Raised before the thread is woken. Client workers read it too.
	shutdown: Arc<AtomicBool>,
	/// The owner's end of a socket pair made with the thread. Closing it ends
	/// the thread's `poll`, so stopping needs no new descriptor and cannot
	/// fail, even while the process has no descriptor left.
	#[cfg(unix)]
	wake:     Option<UnixStream>,
	/// The listener's address: one connection to it wakes the blocked
	/// `accept`.
	#[cfg(not(unix))]
	address:  SocketAddr,
	thread:   Option<JoinHandle<()>>,
}

impl Drop for ListenerThread {
	fn drop(&mut self) {
		self.shutdown.store(true, Ordering::Release);
		#[cfg(unix)]
		let woke = {
			drop(self.wake.take());
			true
		};
		// Should the wake connection fail, joining could wait forever, so the
		// thread is detached instead and exits if a connection ever reaches it.
		#[cfg(not(unix))]
		let woke = TcpStream::connect(self.address).is_ok();
		if let Some(thread) = self.thread.take()
			&& woke
		{
			let _ = thread.join();
		}
	}
}

/// The listener thread's side of [`ListenerThread`]: its shutdown flag and,
/// on Unix, the end of the wake pair that turns readable once the owner's end
/// closes.
struct StopSignal {
	shutdown: Arc<AtomicBool>,
	#[cfg(unix)]
	woken:    UnixStream,
}

impl StopSignal {
	fn raised(&self) -> bool {
		self.shutdown.load(Ordering::Acquire)
	}

	/// Blocks until `listener` may have a pending connection. `Ok(false)`
	/// means the owner stopped the thread.
	#[cfg(unix)]
	fn wait<L: BrokerListener>(&self, listener: &L) -> io::Result<bool> {
		let mut descriptors = [poll_in(self.woken.as_fd()), poll_in(listener.descriptor())];
		// SAFETY: both entries are initialized and name descriptors that `self`
		// and `listener` keep open for the whole call.
		if unsafe { libc::poll(descriptors.as_mut_ptr(), 2, -1) } < 0 {
			return Err(io::Error::last_os_error());
		}
		Ok(descriptors[0].revents == 0)
	}

	/// The listener's own blocking `accept` is the wait: the owner's wake
	/// connection ends it.
	#[cfg(not(unix))]
	fn wait<L: BrokerListener>(&self, _listener: &L) -> io::Result<bool> {
		Ok(!self.raised())
	}

	/// Waits out one exhausted-accept backoff. Returns whether the owner
	/// stopped the thread meanwhile; on Unix that ends the wait at once.
	#[cfg(unix)]
	fn pause(&self, delay: Duration) -> bool {
		let mut descriptor = poll_in(self.woken.as_fd());
		let timeout = i32::try_from(delay.as_millis()).unwrap_or(i32::MAX);
		// SAFETY: `descriptor` is initialized and names the wake socket `self`
		// keeps open for the whole call.
		let polled = unsafe { libc::poll(&raw mut descriptor, 1, timeout) };
		polled > 0 || self.raised()
	}

	/// Waits out one exhausted-accept backoff. Returns whether the owner
	/// stopped the thread meanwhile.
	#[cfg(not(unix))]
	fn pause(&self, delay: Duration) -> bool {
		thread::sleep(delay);
		self.raised()
	}
}

/// A `poll` entry waiting for `descriptor` to turn readable.
#[cfg(unix)]
fn poll_in(descriptor: BorrowedFd<'_>) -> libc::pollfd {
	libc::pollfd { fd: descriptor.as_raw_fd(), events: libc::POLLIN, revents: 0 }
}

/// Serves `listener` on its own thread until the returned handle drops.
///
/// On Unix the thread waits in `poll` on the listener and on a wake socket
/// pair made here, so an idle broker costs no wakeups and stopping it needs no
/// new descriptor. Elsewhere it blocks in `accept`, and stopping it connects
/// once to wake it.
fn spawn_listener<L>(
	name: &str,
	listener: L,
	policy: ProxyPolicy,
	live: Arc<AtomicUsize>,
) -> io::Result<ListenerThread>
where
	L: BrokerListener,
{
	let shutdown = Arc::new(AtomicBool::new(false));
	#[cfg(unix)]
	let (wake, woken) = UnixStream::pair()?;
	#[cfg(unix)]
	listener.make_nonblocking()?;
	#[cfg(not(unix))]
	let address = listener.address()?;
	let stop = StopSignal {
		shutdown: Arc::clone(&shutdown),
		#[cfg(unix)]
		woken,
	};
	let thread = thread::Builder::new()
		.name(name.into())
		.spawn(move || accept_until_stopped(&listener, &stop, &policy, &live))?;
	Ok(ListenerThread {
		shutdown,
		#[cfg(unix)]
		wake: Some(wake),
		#[cfg(not(unix))]
		address,
		thread: Some(thread),
	})
}

/// Accepts on `listener` until `stop` is raised or the listener itself fails.
///
/// A failure that belongs to one connection is skipped, and descriptor or
/// memory exhaustion backs off ([`AcceptFailure`]), so neither ends the broker
/// for the rest of its session.
fn accept_until_stopped<L>(
	listener: &L,
	stop: &StopSignal,
	policy: &ProxyPolicy,
	live: &Arc<AtomicUsize>,
) where
	L: BrokerListener,
{
	let rejecting = Arc::new(AtomicUsize::new(0));
	let mut backoff = AcceptBackoff::default();
	loop {
		let accepted = match stop.wait(listener) {
			Ok(false) => break,
			Ok(true) => listener.accept(),
			Err(error) => Err(error),
		};
		match accepted {
			Ok(_stream) if stop.raised() => break,
			Ok(stream) => {
				backoff.reset();
				admit(stream, policy, live, &rejecting, &stop.shutdown);
			},
			Err(error) => match AcceptFailure::of(&error) {
				AcceptFailure::Transient => {},
				AcceptFailure::Exhausted => {
					if stop.pause(backoff.next_delay()) {
						break;
					}
				},
				AcceptFailure::Fatal => {
					tracing::warn!(%error, "scoped egress broker stopped: its listener failed");
					break;
				},
			},
		}
	}
}

/// Hands one accepted connection to its own worker thread, or refuses it past
/// [`MAX_CONNECTIONS`].
fn admit<S: ClientStream>(
	stream: S,
	policy: &ProxyPolicy,
	live: &Arc<AtomicUsize>,
	rejecting: &Arc<AtomicUsize>,
	shutdown: &Arc<AtomicBool>,
) {
	// BSD accept() hands out sockets that inherit the nonblocking listener's
	// O_NONBLOCK; every path below reads with blocking calls bounded by socket
	// timeouts.
	if stream.set_blocking().is_err() {
		return;
	}
	if live.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
		live.fetch_sub(1, Ordering::AcqRel);
		reject_over_limit(stream, rejecting);
		return;
	}
	let policy = policy.clone();
	let worker_live = Arc::clone(live);
	let stop = Arc::clone(shutdown);
	if thread::Builder::new()
		.name("omp-scoped-proxy-client".into())
		.spawn(move || {
			let _ = serve(stream, &policy, &stop);
			worker_live.fetch_sub(1, Ordering::AcqRel);
		})
		.is_err()
	{
		live.fetch_sub(1, Ordering::AcqRel);
	}
}

/// Refuses a connection past [`MAX_CONNECTIONS`] without stalling `accept`: a
/// rejecter thread, capped separately from the workers, delivers the denial
/// with a clean close. Past that cap the denial is written inline and the
/// stream dropped, which may reset a client that is still sending.
fn reject_over_limit<S: ClientStream>(stream: S, rejecting: &Arc<AtomicUsize>) {
	if rejecting.fetch_add(1, Ordering::AcqRel) >= MAX_LINGERING_REJECTIONS {
		rejecting.fetch_sub(1, Ordering::AcqRel);
		let _ = http_deny(stream);
		return;
	}
	let worker_rejecting = Arc::clone(rejecting);
	if thread::Builder::new()
		.name("omp-scoped-proxy-reject".into())
		.spawn(move || {
			let _ = reject(stream);
			worker_rejecting.fetch_sub(1, Ordering::AcqRel);
		})
		.is_err()
	{
		rejecting.fetch_sub(1, Ordering::AcqRel);
	}
}

fn reject<S: ClientStream>(client: S) -> io::Result<()> {
	client.set_idle_timeout()?;
	let mut reader = BufReader::new(client.duplicate()?);
	http_reject(client, &mut reader, |client| http_deny(client))
}

#[derive(Clone)]
struct ProxyPolicy {
	allow:     Arc<[Str]>,
	deny:      Arc<[Str]>,
	ports:     Arc<[u16]>,
	localhost: bool,
	amendment: Option<(Str, u16)>,
	/// Endpoints that the user granted the session before it started.
	declared:  Arc<[(Str, u16)]>,
	attempts:  Attempts,
}

impl ProxyPolicy {
	fn from_settings(
		settings: &SandboxSettings,
		amendment: Option<(&Str, u16)>,
		attempts: Attempts,
	) -> Self {
		Self {
			allow: settings.allow_domains.clone().into(),
			deny: settings.deny_domains.clone().into(),
			ports: settings.allow_ports.clone().into(),
			localhost: settings.allow_localhost,
			amendment: amendment.map(|(host, port)| (host.clone(), port)),
			declared: settings.grant.network.clone().into(),
			attempts,
		}
	}

	fn attempt_is_active(&self, token: &Str) -> bool {
		self.attempts.lock().contains_key(token)
	}

	/// Records why the broker refused `host:port` for this attempt. The first
	/// policy refusal wins: a later refusal never replaces it, so the fact the
	/// user can amend survives any fail-closed refusal that follows. Among
	/// fail-closed refusals the first wins as well, and a policy refusal
	/// replaces one.
	fn record(&self, token: &Str, host: &str, port: u16, cause: BrokerRefusal) {
		let mut attempts = self.attempts.lock();
		let Some(attempt) = attempts.get_mut(token) else {
			return;
		};
		let replace = attempt
			.refusal
			.as_ref()
			.is_none_or(|recorded| recorded.cause.fails_closed() && !cause.fails_closed());
		if replace {
			attempt.refusal = Some(BrokerDenial { host: Str::from(host), port, cause });
		}
	}

	/// Judges `host:port` for this attempt and returns the addresses to
	/// connect to, or the refusal, which is recorded. An attempt that is no
	/// longer active is refused as [`BrokerRefusal::Policy`] without a record.
	///
	/// An explicit deny rule is judged before any approval: neither the
	/// one-shot amendment, a session grant nor an endpoint granted before the
	/// session admits a deny-listed host. Each of them admits its exact endpoint
	/// past the port list and the allowlist, and the routability checks still
	/// apply to it.
	fn authorize(
		&self,
		token: &Str,
		host: &str,
		port: u16,
	) -> Result<Vec<SocketAddr>, BrokerRefusal> {
		let host = normalize_host(host);
		let granted = {
			let attempts = self.attempts.lock();
			let Some(attempt) = attempts.get(token) else {
				return Err(BrokerRefusal::Policy);
			};
			attempt
				.grants
				.as_ref()
				.is_some_and(|grants| grants.covers(&host, port))
		};
		// Refused as non-routable before the allowlist: approving it could not
		// help, because the rerun would refuse the same address after
		// resolution, so no amendable fact is recorded.
		if refused_after_resolution(&host, self.localhost) {
			self.record(token, &host, port, BrokerRefusal::NonRoutable);
			return Err(BrokerRefusal::NonRoutable);
		}
		if host.is_empty() {
			self.record(token, &host, port, BrokerRefusal::Policy);
			return Err(BrokerRefusal::Policy);
		}
		if self
			.deny
			.iter()
			.any(|rule| domain_matches(rule.as_str(), &host))
		{
			self.record(token, &host, port, BrokerRefusal::DenyListed);
			return Err(BrokerRefusal::DenyListed);
		}
		let amended = self
			.amendment
			.as_ref()
			.is_some_and(|(allowed, allowed_port)| {
				*allowed_port == port && allowed.trim_end_matches('.').eq_ignore_ascii_case(&host)
			});
		let declared = self
			.declared
			.iter()
			.any(|(allowed, allowed_port)| *allowed_port == port && allowed.as_str() == host);
		if !amended
			&& !granted
			&& !declared
			&& (!self.ports.contains(&port)
				|| !self
					.allow
					.iter()
					.any(|rule| domain_matches(rule.as_str(), &host)))
		{
			self.record(token, &host, port, BrokerRefusal::Policy);
			return Err(BrokerRefusal::Policy);
		}
		// A resolver error carries nothing the refusal does not: the broker
		// answers every cause with a fixed response.
		let candidates = (host.as_str(), port)
			.to_socket_addrs()
			.map(|addresses| addresses.collect::<Vec<_>>())
			.unwrap_or_default();
		if let Some(refusal) = resolved_refusal(&candidates, self.localhost) {
			self.record(token, &host, port, refusal);
			return Err(refusal);
		}
		Ok(candidates)
	}

	/// Opens the upstream connection for an authorized request, recording an
	/// [`BrokerRefusal::Upstream`] refusal when no resolved address yields a
	/// usable connection.
	fn connect(&self, token: &Str, host: &str, port: u16) -> Result<TcpStream, BrokerRefusal> {
		for address in self.authorize(token, host, port)? {
			let connected = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).and_then(|stream| {
				stream.set_read_timeout(Some(IDLE_TIMEOUT))?;
				stream.set_write_timeout(Some(IDLE_TIMEOUT))?;
				Ok(stream)
			});
			if let Ok(stream) = connected {
				return Ok(stream);
			}
		}
		self.record(token, &normalize_host(host), port, BrokerRefusal::Upstream);
		Err(BrokerRefusal::Upstream)
	}
}

/// Judges the addresses an allowed name resolved to: none is
/// [`BrokerRefusal::Unresolved`], and a single address scoped networking never
/// reaches refuses the whole name as [`BrokerRefusal::NonRoutable`], so a name
/// cannot bring a private address in beside a public one.
fn resolved_refusal(candidates: &[SocketAddr], allow_localhost: bool) -> Option<BrokerRefusal> {
	if candidates.is_empty() {
		return Some(BrokerRefusal::Unresolved);
	}
	candidates
		.iter()
		.any(|address| !authorized_address(address.ip(), allow_localhost))
		.then_some(BrokerRefusal::NonRoutable)
}

fn policy_blocked() -> io::Error {
	io::Error::new(io::ErrorKind::PermissionDenied, "scoped proxy policy blocked request")
}

/// The spelling the broker judges and records: lowercase, trailing dots
/// trimmed.
fn normalize_host(host: &str) -> String {
	host.trim_end_matches('.').to_ascii_lowercase()
}

/// Whether `host` (lowercased, trailing dots trimmed) names only addresses
/// [`authorized_address`] refuses, so that no approval could ever admit it:
/// an IP literal (bracketed or bare) outside the routable space, or, without
/// the localhost grant, `localhost` and its RFC 6761 subdomains.
///
/// Only literals are judged here. A name that resolves to a private address
/// still records an amendable policy refusal and is refused after resolution
/// on the rerun: the broker never resolves a name it refuses, so a denied name
/// cannot become a DNS lookup.
fn refused_after_resolution(host: &str, allow_localhost: bool) -> bool {
	let literal = host
		.strip_prefix('[')
		.and_then(|inner| inner.strip_suffix(']'))
		.unwrap_or(host);
	match literal.parse::<IpAddr>() {
		Ok(ip) => !authorized_address(ip, allow_localhost),
		Err(_) => !allow_localhost && (host == "localhost" || host.ends_with(".localhost")),
	}
}

pub(crate) fn domain_matches(rule: &str, host: &str) -> bool {
	let rule = rule.trim().trim_end_matches('.');
	if let Some(suffix) = rule.strip_prefix("*.") {
		let suffix = suffix.to_ascii_lowercase();
		host.len() > suffix.len()
			&& host.ends_with(&suffix)
			&& host.as_bytes().get(host.len() - suffix.len() - 1) == Some(&b'.')
	} else {
		rule.eq_ignore_ascii_case(host)
	}
}

fn authorized_address(ip: IpAddr, allow_localhost: bool) -> bool {
	globally_routable(ip) || allow_localhost && ip.is_loopback()
}

fn globally_routable(ip: IpAddr) -> bool {
	match ip {
		IpAddr::V4(value) => {
			!(value.is_private()
				|| value.is_loopback()
				|| value.is_link_local()
				|| value.is_multicast()
				|| value.is_unspecified()
				|| value.is_broadcast()
				|| value.octets()[0] == 0
				|| matches!(
					value.octets(),
					[100, 64..=127, _, _]
						| [192, 0, 0, _]
						| [192, 0, 2, _]
						| [198, 18..=19, _, _]
						| [198, 51, 100, _]
						| [203, 0, 113, _]
						| [240..=255, _, _, _]
						| [168, 63, 129, 16]
				))
		},
		IpAddr::V6(value) => {
			if let Some(mapped) = value.to_ipv4_mapped() {
				return globally_routable(IpAddr::V4(mapped));
			}
			!(value.is_loopback()
				|| value.is_multicast()
				|| value.is_unspecified()
				|| value.is_unique_local()
				|| value.is_unicast_link_local())
		},
	}
}

fn serve<S: ClientStream>(
	mut client: S,
	policy: &ProxyPolicy,
	shutdown: &AtomicBool,
) -> io::Result<()> {
	client.set_idle_timeout()?;
	let mut first = [0_u8; 1];
	client.read_exact(&mut first)?;
	if shutdown.load(Ordering::Acquire) {
		return Ok(());
	}
	if first[0] == 5 {
		return socks(client, policy, shutdown);
	}
	let reader_stream = client.duplicate()?;
	let mut reader = BufReader::new(reader_stream);
	let mut request = Vec::with_capacity(512);
	request.push(first[0]);
	read_line(&mut reader, &mut request, MAX_HEADER_BYTES)?;
	http(client, &mut reader, request, policy, shutdown)
}

fn http<S: ClientStream>(
	mut client: S,
	reader: &mut BufReader<S>,
	request: Vec<u8>,
	policy: &ProxyPolicy,
	shutdown: &AtomicBool,
) -> io::Result<()> {
	let request = std::str::from_utf8(&request).map_err(invalid_data)?;
	let mut words = request.trim_end().split_ascii_whitespace();
	let method = words.next().ok_or_else(policy_blocked)?;
	let target = words.next().ok_or_else(policy_blocked)?;
	let version = words.next().ok_or_else(policy_blocked)?;
	if words.next().is_some() || !version.starts_with("HTTP/") {
		return http_reject(client, reader, |client| http_deny(client));
	}

	let (host, port, origin) = if method.eq_ignore_ascii_case("CONNECT") {
		let (host, port) = authority(target, 443).ok_or_else(policy_blocked)?;
		(host, port, None)
	} else {
		let url = Url::parse(target).map_err(invalid_data)?;
		let host = url.host_str().ok_or_else(policy_blocked)?;
		let port = url.port_or_known_default().ok_or_else(policy_blocked)?;
		let mut origin = url.path().to_owned();
		if origin.is_empty() {
			origin.push('/');
		}
		if let Some(query) = url.query() {
			origin.push('?');
			origin.push_str(query);
		}
		(host.to_owned(), port, Some(origin))
	};

	let mut headers = Vec::new();
	let mut connection_tokens = Vec::new();
	let mut content_length = None;
	let mut header_bytes = request.len();
	loop {
		let mut line = Vec::new();
		let remaining = MAX_HEADER_BYTES
			.checked_sub(header_bytes)
			.ok_or_else(policy_blocked)?;
		read_line(reader, &mut line, remaining)?;
		header_bytes += line.len();
		if line == b"\r\n" || line == b"\n" {
			break;
		}
		if headers.len() >= MAX_HEADER_COUNT {
			return http_reject(client, reader, |client| http_deny(client));
		}
		let line = std::str::from_utf8(&line).map_err(invalid_data)?;
		let Some((name, value)) = line.trim_end().split_once(':') else {
			return http_reject(client, reader, |client| http_deny(client));
		};
		if name.eq_ignore_ascii_case("Connection") {
			connection_tokens.extend(value.split(',').map(str::trim).map(str::to_ascii_lowercase));
		}
		if name.eq_ignore_ascii_case("Content-Length") {
			content_length = Some(value.trim().parse::<usize>().map_err(invalid_data)?);
		}
		if name.eq_ignore_ascii_case("Transfer-Encoding") {
			return http_reject(client, reader, |client| http_deny(client));
		}
		headers.push((name.to_owned(), value.trim().to_owned()));
	}
	let Some(token) = headers
		.iter()
		.find(|(name, _)| name.eq_ignore_ascii_case("Proxy-Authorization"))
		.and_then(|(_, value)| http_token(value))
		.filter(|token| policy.attempt_is_active(token))
	else {
		return http_reject(client, reader, |client| http_deny(client));
	};

	let mut upstream = match policy.connect(&token, &host, port) {
		Ok(stream) => stream,
		Err(BrokerRefusal::Policy | BrokerRefusal::DenyListed) => {
			return http_reject(client, reader, |client| http_policy_deny(client, &host, port));
		},
		Err(refusal) => {
			return http_reject(client, reader, |client| http_broker_refused(client, refusal));
		},
	};
	if origin.is_none() {
		client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
	} else {
		write!(upstream, "{method} {} {version}\r\n", origin.as_deref().unwrap_or_default())?;
		for (name, value) in headers {
			if !name.eq_ignore_ascii_case("Host") && !is_hop_header(&name, &connection_tokens) {
				write!(upstream, "{name}: {value}\r\n")?;
			}
		}
		if host.contains(':') {
			write!(upstream, "Host: [{host}]:{port}\r\n")?;
		} else {
			write!(upstream, "Host: {host}:{port}\r\n")?;
		}
		upstream.write_all(b"\r\n")?;
		if let Some(length) = content_length {
			copy_exact(reader, &mut upstream, length)?;
		}
	}
	if origin.is_none() && !shutdown.load(Ordering::Acquire) {
		gate_tls_tunnel(reader, &mut upstream, &host, port)?;
		forward_buffered(reader, &mut upstream)?;
		relay(client, upstream)?;
	} else if origin.is_some() && !shutdown.load(Ordering::Acquire) {
		relay(client, upstream)?;
	}
	Ok(())
}

/// Delivers a denial issued before the request was fully read. Closing a socket
/// with unread input resets the connection, which can discard the response
/// before the client reads it; half-closing and draining a bounded tail of the
/// request first makes the close a FIN.
fn http_reject<S: ClientStream>(
	mut client: S,
	reader: &mut BufReader<S>,
	deny: impl FnOnce(&mut S) -> io::Result<()>,
) -> io::Result<()> {
	deny(&mut client)?;
	client.shutdown_write()?;
	drain(&client, reader, MAX_DENIAL_DRAIN_BYTES, DENIAL_DRAIN_TIMEOUT);
	Ok(())
}

/// Discards client input until end of stream, `limit` bytes, or `timeout`,
/// whichever comes first; hostile input can never hold the worker longer.
fn drain<S: ClientStream>(client: &S, reader: &mut impl Read, mut limit: usize, timeout: Duration) {
	let deadline = Instant::now() + timeout;
	let mut buffer = [0_u8; 16 * 1024];
	while limit != 0 {
		let Some(wait) = deadline
			.checked_duration_since(Instant::now())
			.filter(|wait| !wait.is_zero())
		else {
			return;
		};
		if client.set_drain_timeout(wait).is_err() {
			return;
		}
		let chunk = limit.min(buffer.len());
		match reader.read(&mut buffer[..chunk]) {
			Ok(0) => return,
			Ok(read) => limit -= read,
			Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
			Err(_) => return,
		}
	}
}

fn authority(target: &str, default_port: u16) -> Option<(String, u16)> {
	if let Some(bracketed) = target.strip_prefix('[') {
		let (host, tail) = bracketed.split_once(']')?;
		let port = tail
			.strip_prefix(':')
			.map_or(Ok(default_port), str::parse)
			.ok()?;
		return Some((host.to_owned(), port));
	}
	match target.rsplit_once(':') {
		Some((host, port)) if !host.contains(':') => Some((host.to_owned(), port.parse().ok()?)),
		_ => Some((target.to_owned(), default_port)),
	}
}

fn http_token(value: &str) -> Option<Str> {
	let encoded = value.strip_prefix("Basic ")?.trim();
	let mut decoded = vec![0; base64::STD.decode_len(encoded.len())];
	let length = base64::STD
		.decode_mut(encoded.as_bytes(), &mut decoded)
		.ok()?;
	let credential = std::str::from_utf8(&decoded[..length]).ok()?;
	let token = credential.strip_prefix("omp:")?;
	(!token.is_empty()).then(|| Str::from(token))
}

fn is_hop_header(name: &str, connection_tokens: &[String]) -> bool {
	name.eq_ignore_ascii_case("Connection")
		|| name.eq_ignore_ascii_case("Keep-Alive")
		|| name.eq_ignore_ascii_case("Proxy-Authenticate")
		|| name.eq_ignore_ascii_case("Proxy-Authorization")
		|| name.eq_ignore_ascii_case("Proxy-Connection")
		|| name.eq_ignore_ascii_case("TE")
		|| name.eq_ignore_ascii_case("Trailer")
		|| name.eq_ignore_ascii_case("Transfer-Encoding")
		|| name.eq_ignore_ascii_case("Upgrade")
		|| connection_tokens
			.iter()
			.any(|token| name.eq_ignore_ascii_case(token))
}

fn socks<S: ClientStream>(
	mut client: S,
	policy: &ProxyPolicy,
	shutdown: &AtomicBool,
) -> io::Result<()> {
	let mut count = [0_u8; 1];
	client.read_exact(&mut count)?;
	let mut methods = vec![0; usize::from(count[0])];
	client.read_exact(&mut methods)?;
	if !methods.contains(&2) {
		return client.write_all(&[5, 255]);
	}
	client.write_all(&[5, 2])?;
	let mut auth_version = [0_u8; 2];
	client.read_exact(&mut auth_version)?;
	if auth_version[0] != 1 {
		return socks_deny(client);
	}
	let username_length = usize::from(auth_version[1]);
	let mut username = vec![0; username_length];
	client.read_exact(&mut username)?;
	let mut password_length = [0_u8; 1];
	client.read_exact(&mut password_length)?;
	let mut password = vec![0; usize::from(password_length[0])];
	client.read_exact(&mut password)?;
	let token = match (std::str::from_utf8(&username).ok(), std::str::from_utf8(&password).ok()) {
		(Some("omp"), Some(token)) if !token.is_empty() => Str::from(token),
		_ => return client.write_all(&[1, 1]),
	};
	if !policy.attempt_is_active(&token) {
		return client.write_all(&[1, 1]);
	}
	client.write_all(&[1, 0])?;
	let mut head = [0_u8; 4];
	client.read_exact(&mut head)?;
	if head[0] != 5 || head[1] != 1 || head[2] != 0 {
		return socks_deny(client);
	}
	let host = match head[3] {
		1 => {
			let mut bytes = [0_u8; 4];
			client.read_exact(&mut bytes)?;
			Ipv4Addr::from(bytes).to_string()
		},
		3 => {
			let mut length = [0_u8; 1];
			client.read_exact(&mut length)?;
			let mut bytes = vec![0; usize::from(length[0])];
			client.read_exact(&mut bytes)?;
			String::from_utf8(bytes).map_err(invalid_data)?
		},
		4 => {
			let mut bytes = [0_u8; 16];
			client.read_exact(&mut bytes)?;
			std::net::Ipv6Addr::from(bytes).to_string()
		},
		_ => return socks_deny(client),
	};
	let mut port = [0_u8; 2];
	client.read_exact(&mut port)?;
	let mut upstream = match policy.connect(&token, &host, u16::from_be_bytes(port)) {
		Ok(stream) => stream,
		Err(_) => return socks_deny(client),
	};
	client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])?;
	if !shutdown.load(Ordering::Acquire) {
		gate_tls_tunnel(&mut client, &mut upstream, &host, u16::from_be_bytes(port))?;
		relay(client, upstream)?;
	}
	Ok(())
}

fn relay<S: ClientStream>(mut client: S, mut upstream: TcpStream) -> io::Result<()> {
	let mut client_to_upstream = client.duplicate()?;
	let closer = client_to_upstream.duplicate()?;
	let mut upstream_copy = upstream.try_clone()?;
	let copied = thread::Builder::new()
		.name("omp-scoped-proxy-copy".into())
		.spawn(move || io::copy(&mut client_to_upstream, &mut upstream_copy));
	let down = io::copy(&mut upstream, &mut client);
	let _ = closer.close();
	if let Ok(copied) = copied {
		let _ = copied.join();
	}
	down.map(|_| ())
}
fn gate_tls_tunnel(
	client: &mut impl Read,
	upstream: &mut TcpStream,
	host: &str,
	port: u16,
) -> io::Result<()> {
	let mut first = [0_u8; 1];
	client.read_exact(&mut first)?;
	if first[0] != 22 {
		if port == 443 {
			return Err(policy_blocked());
		}
		if !(20..=23).contains(&first[0]) {
			return upstream.write_all(&first);
		}
		let mut prefix = [first[0], 0, 0, 0, 0];
		client.read_exact(&mut prefix[1..])?;
		let version = u16::from_be_bytes([prefix[1], prefix[2]]);
		if (0x0301..=0x0304).contains(&version) {
			return Err(policy_blocked());
		}
		return upstream.write_all(&prefix);
	}

	let mut records = Vec::with_capacity(1024);
	let mut handshake_bytes: usize = 0;
	let mut client_hello_bytes = None;
	let mut first_record = true;
	loop {
		let mut header = [0_u8; 5];
		if first_record {
			header[0] = 22;
			client.read_exact(&mut header[1..])?;
			first_record = false;
		} else {
			client.read_exact(&mut header)?;
		}
		let version = u16::from_be_bytes([header[1], header[2]]);
		let length = usize::from(u16::from_be_bytes([header[3], header[4]]));
		if header[0] != 22
			|| !(0x0301..=0x0304).contains(&version)
			|| length == 0
			|| length > MAX_TLS_RECORD_BYTES
			|| records
				.len()
				.saturating_add(header.len())
				.saturating_add(length)
				> MAX_TLS_CLIENT_HELLO_BYTES
		{
			return Err(policy_blocked());
		}
		records.extend_from_slice(&header);
		let start = records.len();
		records.resize(start + length, 0);
		client.read_exact(&mut records[start..])?;
		handshake_bytes = handshake_bytes
			.checked_add(length)
			.filter(|bytes| *bytes <= MAX_TLS_CLIENT_HELLO_BYTES)
			.ok_or_else(policy_blocked)?;

		if client_hello_bytes.is_none() && handshake_bytes >= 4 {
			let mut cursor = TlsCursor::new(&records, 4)?;
			if cursor.byte()? != 1 {
				return Err(policy_blocked());
			}
			let length = (usize::from(cursor.byte()?) << 16)
				| (usize::from(cursor.byte()?) << 8)
				| usize::from(cursor.byte()?);
			let length = length
				.checked_add(4)
				.filter(|bytes| *bytes <= MAX_TLS_CLIENT_HELLO_BYTES)
				.ok_or_else(policy_blocked)?;
			client_hello_bytes = Some(length);
		}
		if let Some(length) = client_hello_bytes.filter(|length| handshake_bytes >= *length) {
			validate_tls_client_hello(&records, length, host)?;
			return upstream.write_all(&records);
		}
	}
}

fn forward_buffered<S: ClientStream>(
	reader: &mut BufReader<S>,
	upstream: &mut TcpStream,
) -> io::Result<()> {
	let length = reader.buffer().len();
	if length != 0 {
		upstream.write_all(reader.buffer())?;
		reader.consume(length);
	}
	Ok(())
}

struct TlsCursor<'a> {
	records:        &'a [u8],
	record_offset:  usize,
	payload_offset: usize,
	payload_end:    usize,
	remaining:      usize,
}

impl<'a> TlsCursor<'a> {
	fn new(records: &'a [u8], remaining: usize) -> io::Result<Self> {
		let mut cursor =
			Self { records, record_offset: 0, payload_offset: 0, payload_end: 0, remaining };
		if remaining != 0 {
			cursor.next_record()?;
		}
		Ok(cursor)
	}

	fn byte(&mut self) -> io::Result<u8> {
		if self.remaining == 0 {
			return Err(policy_blocked());
		}
		if self.payload_offset == self.payload_end {
			self.next_record()?;
		}
		let byte = self.records[self.payload_offset];
		self.payload_offset += 1;
		self.remaining -= 1;
		Ok(byte)
	}

	fn u16(&mut self) -> io::Result<usize> {
		Ok((usize::from(self.byte()?) << 8) | usize::from(self.byte()?))
	}

	fn skip(&mut self, length: usize) -> io::Result<()> {
		if length > self.remaining {
			return Err(policy_blocked());
		}
		for _ in 0..length {
			let _ = self.byte()?;
		}
		Ok(())
	}

	fn remaining(&self) -> usize {
		self.remaining
	}

	fn next_record(&mut self) -> io::Result<()> {
		let header_end = self
			.record_offset
			.checked_add(5)
			.filter(|end| *end <= self.records.len())
			.ok_or_else(policy_blocked)?;
		let header = &self.records[self.record_offset..header_end];
		let version = u16::from_be_bytes([header[1], header[2]]);
		let length = usize::from(u16::from_be_bytes([header[3], header[4]]));
		let payload_end = header_end
			.checked_add(length)
			.filter(|end| *end <= self.records.len())
			.ok_or_else(policy_blocked)?;
		if header[0] != 22 || !(0x0301..=0x0304).contains(&version) || length == 0 {
			return Err(policy_blocked());
		}
		self.record_offset = payload_end;
		self.payload_offset = header_end;
		self.payload_end = payload_end;
		Ok(())
	}
}

fn validate_tls_client_hello(records: &[u8], length: usize, host: &str) -> io::Result<()> {
	let mut cursor = TlsCursor::new(records, length)?;
	if cursor.byte()? != 1 {
		return Err(policy_blocked());
	}
	let declared = (usize::from(cursor.byte()?) << 16)
		| (usize::from(cursor.byte()?) << 8)
		| usize::from(cursor.byte()?);
	if declared.checked_add(4) != Some(length) {
		return Err(policy_blocked());
	}
	let version = cursor.u16()?;
	if !(0x0301..=0x0303).contains(&version) {
		return Err(policy_blocked());
	}
	cursor.skip(32)?;
	let session_id = usize::from(cursor.byte()?);
	if session_id > 32 {
		return Err(policy_blocked());
	}
	cursor.skip(session_id)?;
	let cipher_suites = cursor.u16()?;
	if cipher_suites == 0 || cipher_suites % 2 != 0 {
		return Err(policy_blocked());
	}
	cursor.skip(cipher_suites)?;
	let compression = usize::from(cursor.byte()?);
	if compression == 0 {
		return Err(policy_blocked());
	}
	cursor.skip(compression)?;
	let extensions = cursor.u16()?;
	if extensions != cursor.remaining() {
		return Err(policy_blocked());
	}

	let mut has_sni = false;
	while cursor.remaining() != 0 {
		let kind = cursor.u16()?;
		let extension_length = cursor.u16()?;
		if extension_length > cursor.remaining() {
			return Err(policy_blocked());
		}
		if kind != 0 {
			cursor.skip(extension_length)?;
			continue;
		}
		if has_sni {
			return Err(policy_blocked());
		}
		has_sni = true;
		validate_server_name(&mut cursor, extension_length, host)?;
	}
	if has_sni {
		Ok(())
	} else {
		Err(policy_blocked())
	}
}

fn validate_server_name(cursor: &mut TlsCursor<'_>, length: usize, host: &str) -> io::Result<()> {
	if length < 5 || length > cursor.remaining() {
		return Err(policy_blocked());
	}
	let extension_end = cursor.remaining() - length;
	let list_length = cursor.u16()?;
	if list_length != cursor.remaining() - extension_end {
		return Err(policy_blocked());
	}
	if cursor.byte()? != 0 {
		return Err(policy_blocked());
	}
	let name_length = cursor.u16()?;
	if name_length == 0 || name_length > 253 || name_length != cursor.remaining() - extension_end {
		return Err(policy_blocked());
	}

	let expected = host.trim_end_matches('.').as_bytes();
	let mut matched = expected.len() == name_length;
	let mut label_length = 0;
	let mut previous_hyphen = false;
	let mut numeric_or_dot = true;
	for index in 0..name_length {
		let byte = cursor.byte()?;
		if !byte.is_ascii() {
			return Err(policy_blocked());
		}
		if byte == b'.' {
			if label_length == 0 || previous_hyphen {
				return Err(policy_blocked());
			}
			label_length = 0;
			previous_hyphen = false;
		} else if byte.is_ascii_alphanumeric() || byte == b'-' {
			label_length += 1;
			if label_length > 63 || label_length == 1 && byte == b'-' {
				return Err(policy_blocked());
			}
			previous_hyphen = byte == b'-';
		} else {
			return Err(policy_blocked());
		}
		numeric_or_dot &= byte.is_ascii_digit() || byte == b'.';
		matched &= expected
			.get(index)
			.is_some_and(|expected| byte.eq_ignore_ascii_case(expected));
	}
	if label_length == 0 || previous_hyphen || numeric_or_dot || !matched {
		return Err(policy_blocked());
	}
	Ok(())
}

fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>, limit: usize) -> io::Result<()> {
	loop {
		let available = reader.fill_buf()?;
		if available.is_empty() {
			return Err(policy_blocked());
		}
		let consumed = available
			.iter()
			.position(|byte| *byte == b'\n')
			.map_or(available.len(), |index| index + 1);
		if line.len().saturating_add(consumed) > limit {
			return Err(policy_blocked());
		}
		line.extend_from_slice(&available[..consumed]);
		reader.consume(consumed);
		if line.last() == Some(&b'\n') {
			return Ok(());
		}
	}
}

fn copy_exact(
	reader: &mut impl Read,
	writer: &mut impl Write,
	mut remaining: usize,
) -> io::Result<()> {
	let mut buffer = [0_u8; 16 * 1024];
	while remaining != 0 {
		let chunk = remaining.min(buffer.len());
		let read = reader.read(&mut buffer[..chunk])?;
		if read == 0 {
			return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated HTTP request body"));
		}
		writer.write_all(&buffer[..read])?;
		remaining -= read;
	}
	Ok(())
}

fn invalid_data<E>(_error: E) -> io::Error {
	io::Error::new(io::ErrorKind::InvalidData, "malformed proxy request")
}

fn http_deny(mut stream: impl Write) -> io::Result<()> {
	stream.write_all(
		b"HTTP/1.1 403 Forbidden\r\nX-Omp-Policy-Blocked: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
	)
}

fn http_policy_deny(mut stream: impl Write, host: &str, port: u16) -> io::Result<()> {
	write!(
		stream,
		"HTTP/1.1 403 Forbidden\r\nX-Omp-Policy-Blocked: {host}:{port}\r\nContent-Length: \
		 0\r\nConnection: close\r\n\r\n"
	)
}

/// Answers a fail-closed refusal: no policy marker, since the sandbox's
/// policy did not refuse the host, and the cause for whoever reads headers.
fn http_broker_refused(mut stream: impl Write, refusal: BrokerRefusal) -> io::Result<()> {
	let cause: &'static str = refusal.into();
	write!(
		stream,
		"HTTP/1.1 502 Bad Gateway\r\nX-Omp-Broker-Refused: {cause}\r\nContent-Length: \
		 0\r\nConnection: close\r\n\r\n"
	)
}

fn socks_deny(mut stream: impl Write) -> io::Result<()> {
	stream.write_all(&[5, 2, 0, 1, 0, 0, 0, 0, 0, 0])
}

#[cfg(test)]
mod tests {
	use super::*;

	fn test_token() -> Str {
		Str::new_static("test-token")
	}

	fn test_attempts() -> Attempts {
		granted_attempts(None)
	}

	/// One live test attempt carrying `grants`.
	fn granted_attempts(grants: Option<EgressGrants>) -> Attempts {
		let mut attempts = FastHashMap::default();
		attempts.insert(test_token(), Attempt { refusal: None, grants });
		Arc::new(Mutex::new(attempts))
	}

	fn refusal(host: &str, port: u16, cause: BrokerRefusal) -> Option<BrokerDenial> {
		Some(BrokerDenial { host: Str::from(host), port, cause })
	}

	fn recorded(policy: &ProxyPolicy) -> Option<BrokerDenial> {
		policy
			.attempts
			.lock()
			.get(&test_token())
			.and_then(|attempt| attempt.refusal.clone())
	}

	/// Clears the test attempt's recorded refusal, so the next judgment is
	/// recorded on its own.
	fn forget(policy: &ProxyPolicy) {
		if let Some(attempt) = policy.attempts.lock().get_mut(&test_token()) {
			attempt.refusal = None;
		}
	}

	fn socks_auth(client: &mut TcpStream) {
		client
			.write_all(&[
				1, 3, b'o', b'm', b'p', 10, b't', b'e', b's', b't', b'-', b't', b'o', b'k', b'e', b'n',
			])
			.expect("SOCKS credentials");
		let mut status = [0; 2];
		client
			.read_exact(&mut status)
			.expect("SOCKS credential status");
		assert_eq!(status, [1, 0]);
	}

	fn policy(port: u16) -> ProxyPolicy {
		ProxyPolicy {
			allow:     Arc::from([Str::from("127.0.0.1")]),
			deny:      Arc::from([]),
			ports:     Arc::from([port]),
			localhost: true,
			amendment: None,
			declared:  Arc::from([]),
			attempts:  test_attempts(),
		}
	}
	fn host_policy(host: &str, port: u16) -> ProxyPolicy {
		ProxyPolicy {
			allow:     Arc::from([Str::from(host)]),
			deny:      Arc::from([]),
			ports:     Arc::from([port]),
			localhost: true,
			amendment: None,
			declared:  Arc::from([]),
			attempts:  test_attempts(),
		}
	}

	fn client_hello(sni: Option<&str>) -> Vec<u8> {
		let mut extensions = Vec::new();
		if let Some(sni) = sni {
			let name = sni.as_bytes();
			let list_length = 3 + name.len();
			extensions.extend_from_slice(&0_u16.to_be_bytes());
			extensions.extend_from_slice(&(2 + list_length as u16).to_be_bytes());
			extensions.extend_from_slice(&(list_length as u16).to_be_bytes());
			extensions.push(0);
			extensions.extend_from_slice(&(name.len() as u16).to_be_bytes());
			extensions.extend_from_slice(name);
		}
		let mut body = Vec::new();
		body.extend_from_slice(&0x0303_u16.to_be_bytes());
		body.extend_from_slice(&[0; 32]);
		body.push(0);
		body.extend_from_slice(&2_u16.to_be_bytes());
		body.extend_from_slice(&0x1301_u16.to_be_bytes());
		body.extend_from_slice(&[1, 0]);
		body.extend_from_slice(&(extensions.len() as u16).to_be_bytes());
		body.extend_from_slice(&extensions);

		let mut handshake =
			vec![1, (body.len() >> 16) as u8, (body.len() >> 8) as u8, body.len() as u8];
		handshake.extend_from_slice(&body);
		let mut record = vec![22, 3, 3, (handshake.len() >> 8) as u8, handshake.len() as u8];
		record.extend_from_slice(&handshake);
		record
	}
	fn fragmented_client_hello(sni: &str) -> Vec<u8> {
		let hello = client_hello(Some(sni));
		let payload = &hello[5..];
		let split = 3;
		let mut records = vec![22, 3, 3, 0, split as u8];
		records.extend_from_slice(&payload[..split]);
		records.extend_from_slice(&[22, 3, 3, 0, (payload.len() - split) as u8]);
		records.extend_from_slice(&payload[split..]);
		records
	}

	fn assert_tunnel_rejected(payload: &[u8]) {
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("upstream");
		let address = listener.local_addr().expect("upstream address");
		let mut upstream = TcpStream::connect(address).expect("upstream connection");
		assert!(
			gate_tls_tunnel(&mut io::Cursor::new(payload), &mut upstream, "localhost", 443).is_err()
		);
		drop(upstream);
		let (mut peer, _) = listener.accept().expect("upstream peer");
		peer
			.set_read_timeout(Some(Duration::from_secs(1)))
			.expect("read timeout");
		assert_tunnel_closed(&mut peer);
	}

	fn assert_tunnel_closed(stream: &mut TcpStream) {
		let mut received = [0_u8; 1];
		match stream.read(&mut received) {
			Ok(0) => {},
			Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {},
			Ok(_) => panic!("tunnel forwarded a payload byte"),
			Err(error) => panic!("tunnel close: {error}"),
		}
	}

	fn serve_once(policy: ProxyPolicy) -> (TcpStream, thread::JoinHandle<()>) {
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("proxy listener");
		let address = listener.local_addr().expect("proxy address");
		let task = thread::spawn(move || {
			let (stream, _) = listener.accept().expect("proxy client");
			let _ = serve(stream, &policy, &AtomicBool::new(false));
		});
		(TcpStream::connect(address).expect("connect proxy"), task)
	}

	#[test]
	fn domain_rules_are_case_insensitive_and_wildcards_exclude_the_apex() {
		assert!(domain_matches("*.Example.test", "api.example.test"));
		assert!(!domain_matches("*.example.test", "example.test"));
		assert!(domain_matches("EXAMPLE.test", "example.test"));
	}

	#[test]
	fn deny_rules_and_ports_precede_resolution() {
		let policy = ProxyPolicy {
			allow:     Arc::from([Str::from("example.test"), Str::from("other.test")]),
			deny:      Arc::from([Str::from("example.test")]),
			ports:     Arc::from([443]),
			localhost: false,
			amendment: None,
			declared:  Arc::from([]),
			attempts:  test_attempts(),
		};
		assert_eq!(
			policy.authorize(&test_token(), "example.test", 443),
			Err(BrokerRefusal::DenyListed),
			"deny"
		);
		assert_eq!(
			policy.authorize(&test_token(), "other.test", 80),
			Err(BrokerRefusal::Policy),
			"port"
		);
	}

	/// An endpoint approved for the session passes a running broker at once,
	/// without a restart, and only for the attempts of the binding that holds
	/// the grant: the exact host (as the broker normalizes it) and port, never
	/// another port, and never after the grants are cleared.
	#[test]
	fn session_grants_admit_their_exact_endpoint_on_a_running_policy() {
		let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("upstream");
		let port = upstream.local_addr().expect("upstream address").port();
		let grants = EgressGrants::default();
		let policy = ProxyPolicy {
			ports: Arc::from([443]),
			attempts: granted_attempts(Some(grants.clone())),
			..closed_broker(true)
		};
		assert_eq!(
			policy.authorize(&test_token(), "localhost", port),
			Err(BrokerRefusal::Policy),
			"not yet granted"
		);
		assert_eq!(recorded(&policy), refusal("localhost", port, BrokerRefusal::Policy));
		forget(&policy);

		grants.insert("LOCALHOST.", port);
		assert!(grants.covers("localhost", port), "the grant is kept as the broker spells the host");
		let candidates = policy
			.authorize(&test_token(), "localhost", port)
			.expect("the granted endpoint passes the same running policy");
		assert!(candidates.iter().all(|address| address.ip().is_loopback()), "{candidates:?}");
		assert_eq!(recorded(&policy), None, "an admitted endpoint records nothing");
		assert_eq!(
			policy.authorize(&test_token(), "localhost", port + 1),
			Err(BrokerRefusal::Policy),
			"another port of a granted host"
		);
		forget(&policy);

		// An attempt of another binding never sees these grants.
		let other = ProxyPolicy { attempts: granted_attempts(None), ..policy.clone() };
		assert_eq!(other.authorize(&test_token(), "localhost", port), Err(BrokerRefusal::Policy));

		grants.clear();
		assert_eq!(
			policy.authorize(&test_token(), "localhost", port),
			Err(BrokerRefusal::Policy),
			"a cleared grant admits nothing"
		);
		drop(upstream);
	}

	/// An explicit deny rule beats every approval: neither the one-shot
	/// amendment nor a session grant admits a deny-listed host, and its refusal
	/// is the distinct, never amendable [`BrokerRefusal::DenyListed`]. A
	/// session grant still never reaches an address scoped networking refuses.
	#[test]
	fn deny_rules_beat_every_approval() {
		let grants = EgressGrants::default();
		grants.insert("blocked.example", 443);
		grants.insert("10.0.0.7", 443);
		let policy = ProxyPolicy {
			deny: Arc::from([Str::from("*.example"), Str::from("blocked.example")]),
			amendment: Some((Str::from("blocked.example"), 443)),
			attempts: granted_attempts(Some(grants)),
			..closed_broker(false)
		};
		assert_eq!(
			policy.authorize(&test_token(), "Blocked.Example.", 443),
			Err(BrokerRefusal::DenyListed)
		);
		assert_eq!(recorded(&policy), refusal("blocked.example", 443, BrokerRefusal::DenyListed));
		assert!(BrokerRefusal::DenyListed.fails_closed(), "a deny-listed host is never amendable");
		forget(&policy);
		assert_eq!(
			policy.authorize(&test_token(), "10.0.0.7", 443),
			Err(BrokerRefusal::NonRoutable),
			"a grant never reaches a private address"
		);

		// A later amendable refusal in the same attempt replaces the deny-listed
		// one, which fails closed like any other cause the user cannot amend.
		forget(&policy);
		assert!(policy.authorize(&test_token(), "api.example", 443).is_err());
		assert!(policy.authorize(&test_token(), "other.test", 443).is_err());
		assert_eq!(recorded(&policy), refusal("other.test", 443, BrokerRefusal::Policy));
	}

	#[test]
	fn localhost_grant_only_allows_literal_loopback_addresses() {
		for address in [
			IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
			IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
			IpAddr::V4(Ipv4Addr::new(100, 100, 100, 200)),
			IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
			IpAddr::V4(Ipv4Addr::new(168, 63, 129, 16)),
			IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
			IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)),
			IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)),
			IpAddr::V4(Ipv4Addr::UNSPECIFIED),
			IpAddr::V6("fd00::1".parse().expect("unique local")),
			IpAddr::V6("fe80::1".parse().expect("link local")),
			IpAddr::V6("ff00::1".parse().expect("multicast")),
			IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
		] {
			assert!(!globally_routable(address));
			assert!(!authorized_address(address, true));
		}
		assert!(authorized_address(IpAddr::V4(Ipv4Addr::LOCALHOST), true));
		assert!(authorized_address(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), true));
		assert!(!authorized_address(IpAddr::V4(Ipv4Addr::LOCALHOST), false));
		assert!(authorized_address(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), false));
	}

	fn closed_broker(localhost: bool) -> ProxyPolicy {
		ProxyPolicy {
			allow: Arc::from([]),
			deny: Arc::from([]),
			ports: Arc::from([80, 443, 3000]),
			localhost,
			amendment: None,
			declared: Arc::from([]),
			attempts: test_attempts(),
		}
	}

	/// An endpoint granted before the session opens exactly itself: not the host
	/// on another port, not a name below or above it, and never past a deny rule
	/// or into this machine.
	#[test]
	fn a_declared_endpoint_opens_itself_and_no_more() {
		let declared = |localhost, deny: &[&str]| ProxyPolicy {
			declared: Arc::from([(Str::new_static("127.0.0.1"), 3000)]),
			deny: deny.iter().map(Str::new).collect(),
			..closed_broker(localhost)
		};
		let asked = |policy: &ProxyPolicy, host: &str, port| {
			policy
				.authorize(&test_token(), host, port)
				.map(|addresses| addresses.len())
		};
		assert_eq!(asked(&closed_broker(true), "127.0.0.1", 3000), Err(BrokerRefusal::Policy));
		let open = declared(true, &[]);
		assert_eq!(asked(&open, "127.0.0.1", 3000), Ok(1));
		assert_eq!(asked(&open, "127.0.0.1", 443), Err(BrokerRefusal::Policy));
		assert_eq!(asked(&open, "localhost", 3000), Err(BrokerRefusal::Policy));
		assert_eq!(asked(&open, "a.127.0.0.1", 3000), Err(BrokerRefusal::Policy));
		let denied = declared(true, &["127.0.0.1"]);
		assert_eq!(asked(&denied, "127.0.0.1", 3000), Err(BrokerRefusal::DenyListed));
		let local = declared(false, &[]);
		assert_eq!(asked(&local, "127.0.0.1", 3000), Err(BrokerRefusal::NonRoutable));
	}

	/// Without the localhost grant, a loopback name or a non-routable literal
	/// is refused as non-routable, never as an amendable policy refusal:
	/// approving it would rerun the command into the same refusal after
	/// resolution, so no approval may be offered.
	#[test]
	fn unreachable_literals_are_refused_without_an_amendable_fact() {
		for host in [
			"localhost",
			"LocalHost.",
			"api.localhost",
			"127.0.0.1",
			"[::1]",
			"::1",
			"10.0.0.7",
			"192.168.1.10",
			"169.254.169.254",
			"[fd00::1]",
		] {
			let closed = closed_broker(false);
			assert_eq!(
				closed.authorize(&test_token(), host, 3000),
				Err(BrokerRefusal::NonRoutable),
				"{host}"
			);
			let normalized = normalize_host(host);
			assert_eq!(
				recorded(&closed),
				refusal(&normalized, 3000, BrokerRefusal::NonRoutable),
				"{host} must not offer an approval"
			);
		}
		// The approved rerun would refuse it as well, so no amendment admits it.
		let amended =
			ProxyPolicy { amendment: Some((Str::from("localhost"), 3000)), ..closed_broker(false) };
		assert!(amended.authorize(&test_token(), "localhost", 3000).is_err());
		assert_eq!(recorded(&amended), refusal("localhost", 3000, BrokerRefusal::NonRoutable));

		// A routable name or literal outside the allowlist still records the
		// fact the denial-and-rerun flow asks about, without being resolved.
		for host in ["blocked.example", "8.8.8.8"] {
			let open = closed_broker(false);
			assert!(open.authorize(&test_token(), host, 443).is_err());
			assert_eq!(recorded(&open), refusal(host, 443, BrokerRefusal::Policy), "{host}");
		}

		// With the localhost grant an approval for `localhost` can succeed, so
		// it records a policy refusal; a private literal stays non-routable.
		let granted = closed_broker(true);
		assert!(granted.authorize(&test_token(), "localhost", 3000).is_err());
		assert_eq!(recorded(&granted), refusal("localhost", 3000, BrokerRefusal::Policy));
		let granted = closed_broker(true);
		assert!(granted.authorize(&test_token(), "10.0.0.7", 3000).is_err());
		assert_eq!(recorded(&granted), refusal("10.0.0.7", 3000, BrokerRefusal::NonRoutable));
	}

	/// A refusal the user cannot amend is recorded with its cause, deterministic
	/// offline: a reserved `.invalid` name never resolves, a loopback name is
	/// refused as non-routable by the literal check even when the allowlist
	/// admits it, and an allowed address that accepts no connection fails
	/// upstream. The first policy refusal of an attempt is never replaced by a
	/// later fail-closed one. The non-routable judgment after resolution is
	/// covered by `resolved_addresses_are_judged_as_a_whole`.
	#[test]
	fn fail_closed_refusals_are_recorded_per_attempt() {
		let allowing = |host: &str, localhost| ProxyPolicy {
			allow: Arc::from([Str::from(host)]),
			ports: Arc::from([443, 3000]),
			localhost,
			..closed_broker(false)
		};

		let unresolved = allowing("unresolvable.invalid", false);
		assert!(
			unresolved
				.connect(&test_token(), "Unresolvable.Invalid.", 443)
				.is_err()
		);
		assert_eq!(
			recorded(&unresolved),
			refusal("unresolvable.invalid", 443, BrokerRefusal::Unresolved)
		);

		let private = allowing("localhost", false);
		assert!(private.connect(&test_token(), "localhost", 443).is_err());
		assert_eq!(recorded(&private), refusal("localhost", 443, BrokerRefusal::NonRoutable));

		// Nothing listens on a port just released, so the authorized connect
		// to loopback (granted) fails upstream.
		let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
			.expect("reserve a port")
			.local_addr()
			.expect("reserved address")
			.port();
		let upstream = ProxyPolicy {
			allow: Arc::from([Str::from("127.0.0.1")]),
			ports: Arc::from([port]),
			localhost: true,
			..closed_broker(true)
		};
		assert!(upstream.connect(&test_token(), "127.0.0.1", port).is_err());
		assert_eq!(recorded(&upstream), refusal("127.0.0.1", port, BrokerRefusal::Upstream));

		// The amendable policy refusal survives the fail-closed refusals that
		// follow it in the same attempt, and replaces one that preceded it.
		let mixed = allowing("unresolvable.invalid", false);
		assert!(
			mixed
				.authorize(&test_token(), "blocked.example", 443)
				.is_err()
		);
		assert!(
			mixed
				.authorize(&test_token(), "unresolvable.invalid", 443)
				.is_err()
		);
		assert!(mixed.authorize(&test_token(), "10.0.0.7", 443).is_err());
		assert_eq!(recorded(&mixed), refusal("blocked.example", 443, BrokerRefusal::Policy));
		let replaced = allowing("unresolvable.invalid", false);
		assert!(
			replaced
				.authorize(&test_token(), "unresolvable.invalid", 443)
				.is_err()
		);
		assert!(replaced.authorize(&test_token(), "10.0.0.7", 443).is_err());
		assert_eq!(
			recorded(&replaced),
			refusal("unresolvable.invalid", 443, BrokerRefusal::Unresolved),
			"the first fail-closed refusal wins over a later one"
		);
		assert!(
			replaced
				.authorize(&test_token(), "blocked.example", 443)
				.is_err()
		);
		assert!(
			replaced
				.authorize(&test_token(), "second.example", 443)
				.is_err()
		);
		assert_eq!(recorded(&replaced), refusal("blocked.example", 443, BrokerRefusal::Policy));
	}

	/// What an allowed name resolved to is judged after resolution: a name the
	/// literal check cannot see through, such as a corporate host with a
	/// private address, is refused as non-routable when any one of its
	/// addresses is outside the routable space, and an empty answer is
	/// unresolved.
	#[test]
	fn resolved_addresses_are_judged_as_a_whole() {
		let at = |ip: &str| SocketAddr::new(ip.parse().expect("test address"), 443);
		assert_eq!(resolved_refusal(&[], false), Some(BrokerRefusal::Unresolved));
		assert_eq!(resolved_refusal(&[], true), Some(BrokerRefusal::Unresolved));
		for addresses in [
			vec![at("10.0.0.7")],
			vec![at("192.168.1.10")],
			vec![at("172.16.0.1")],
			vec![at("169.254.169.254")],
			vec![at("100.64.0.1")],
			vec![at("fd00::1")],
			vec![at("fe80::1")],
			vec![at("::ffff:10.0.0.7")],
			vec![at("8.8.8.8"), at("10.0.0.7")],
			vec![at("2001:4860:4860::8888"), at("fd00::1")],
		] {
			for localhost in [false, true] {
				assert_eq!(
					resolved_refusal(&addresses, localhost),
					Some(BrokerRefusal::NonRoutable),
					"{addresses:?} (localhost grant: {localhost})"
				);
			}
		}
		for loopback in [vec![at("127.0.0.1")], vec![at("::1")], vec![at("8.8.8.8"), at("127.0.0.1")]]
		{
			assert_eq!(
				resolved_refusal(&loopback, false),
				Some(BrokerRefusal::NonRoutable),
				"{loopback:?}"
			);
			assert_eq!(resolved_refusal(&loopback, true), None, "{loopback:?}");
		}
		assert_eq!(resolved_refusal(&[at("8.8.8.8"), at("2001:4860:4860::8888")], false), None);
	}

	/// Only a refusal of the sandbox's own policy (the allowlist, the ports, a
	/// deny rule) carries the policy marker header. A fail-closed refusal is
	/// answered `502` with its cause, so a client that prints the proxy's
	/// response headers (`curl -v`) never shows `X-Omp-Policy-Blocked` for a
	/// refusal the policy did not make.
	#[test]
	fn only_policy_refusals_carry_the_policy_marker() {
		let response = |policy: ProxyPolicy, target: &str| {
			let (mut client, proxy) = serve_once(policy);
			write!(
				client,
				"CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Basic \
				 b21wOnRlc3QtdG9rZW4=\r\nHost: {target}\r\n\r\n"
			)
			.expect("connect request");
			client
				.shutdown(std::net::Shutdown::Write)
				.expect("request end");
			let mut response = String::new();
			client.read_to_string(&mut response).expect("broker answer");
			proxy.join().expect("broker");
			response
		};
		let allowing = |host: &str| ProxyPolicy {
			allow: Arc::from([Str::from(host)]),
			ports: Arc::from([443]),
			..closed_broker(false)
		};

		let policy = response(allowing("allowed.example"), "blocked.example:443");
		assert!(policy.starts_with("HTTP/1.1 403"), "{policy}");
		assert!(policy.contains("X-Omp-Policy-Blocked: blocked.example:443\r\n"), "{policy}");
		let deny_listed = response(
			ProxyPolicy {
				deny: Arc::from([Str::from("denied.example")]),
				..allowing("denied.example")
			},
			"denied.example:443",
		);
		assert!(deny_listed.starts_with("HTTP/1.1 403"), "{deny_listed}");
		assert!(
			deny_listed.contains("X-Omp-Policy-Blocked: denied.example:443\r\n"),
			"{deny_listed}"
		);

		for (target, cause) in [
			("unresolvable.invalid:443", "unresolved"),
			("localhost:443", "non-routable"),
			("10.0.0.7:443", "non-routable"),
		] {
			let host = target.rsplit_once(':').map_or(target, |(host, _)| host);
			let answer = response(allowing(host), target);
			assert!(answer.starts_with("HTTP/1.1 502"), "{target}: {answer}");
			assert!(answer.contains(&format!("X-Omp-Broker-Refused: {cause}\r\n")), "{answer}");
			assert!(!answer.to_ascii_lowercase().contains("x-omp-policy-blocked"), "{answer}");
		}
	}

	#[test]
	fn authority_parses_bracketed_ipv6_without_reresolution_shape() {
		assert_eq!(authority("[2001:db8::1]:8443", 443), Some(("2001:db8::1".into(), 8443)));
	}

	#[test]
	fn proxy_headers_are_removed() {
		assert!(is_hop_header("Proxy-Authorization", &[]));
		assert!(is_hop_header("X-Connection-Scoped", &["x-connection-scoped".into()]));
	}

	#[test]
	fn http_forward_rewrites_host_from_authorized_target() {
		let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("upstream");
		let port = upstream.local_addr().expect("upstream address").port();
		let upstream_task = thread::spawn(move || {
			let (stream, _) = upstream.accept().expect("upstream client");
			let mut reader = BufReader::new(stream.try_clone().expect("clone"));
			let mut request = String::new();
			loop {
				let mut line = String::new();
				reader.read_line(&mut line).expect("request line");
				if line == "\r\n" {
					break;
				}
				request.push_str(&line);
			}
			assert!(request.starts_with("GET /path?q=1 HTTP/1.1"));
			assert!(!request.to_ascii_lowercase().contains("proxy-authorization"));
			assert_eq!(
				request
					.lines()
					.filter(|line| line.to_ascii_lowercase().starts_with("host:"))
					.count(),
				1
			);
			assert!(request.contains(&format!("Host: 127.0.0.1:{port}\r\n")));
			assert!(!request.contains("Host: denied.example"));
			let mut stream = stream;
			stream
				.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
				.expect("response");
		});
		let (mut client, proxy) = serve_once(policy(port));
		write!(
			client,
			"GET http://127.0.0.1:{port}/path?q=1 HTTP/1.1\r\nProxy-Authorization: Basic \
			 b21wOnRlc3QtdG9rZW4=\r\nHost: denied.example\r\nHOST: another-denied.example\r\n\r\n"
		)
		.expect("request");
		let mut response = String::new();
		client.read_to_string(&mut response).expect("response");
		assert!(response.starts_with("HTTP/1.1 204"));
		drop(client);
		upstream_task.join().expect("upstream task");
		proxy.join().expect("proxy task");
	}

	#[test]
	fn socks_policy_rejection_uses_rule_denied_reply() {
		let (mut client, proxy) = serve_once(policy(443));
		client.write_all(&[5, 1, 2]).expect("socks greeting");
		let mut selected = [0; 2];
		client.read_exact(&mut selected).expect("socks selection");
		assert_eq!(selected, [5, 2]);
		socks_auth(&mut client);
		client
			.write_all(&[5, 1, 0, 3, 9, b'1', b'2', b'7', b'.', b'0', b'.', b'0', b'.', b'1', 0, 80])
			.expect("socks request");
		let mut reply = [0; 10];
		client.read_exact(&mut reply).expect("socks denial");
		assert_eq!(reply[1], 2);
		drop(client);
		proxy.join().expect("proxy task");
	}

	#[test]
	fn connect_and_socks5_tunnel_only_after_policy_approval() {
		let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("upstream");
		let port = upstream.local_addr().expect("upstream address").port();
		let upstream_task = thread::spawn(move || {
			for expected in [b"connect".as_slice(), b"socks".as_slice()] {
				let (mut stream, _) = upstream.accept().expect("upstream client");
				let mut received = vec![0; expected.len()];
				stream.read_exact(&mut received).expect("tunnel bytes");
				assert_eq!(received, expected);
				stream.write_all(expected).expect("tunnel reply");
			}
		});

		let (mut connect, proxy) = serve_once(policy(port));
		write!(
			connect,
			"CONNECT 127.0.0.1:{port} HTTP/1.1\r\nProxy-Authorization: Basic \
			 b21wOnRlc3QtdG9rZW4=\r\nHost: 127.0.0.1:{port}\r\n\r\n"
		)
		.expect("connect request");
		let mut reply = [0; 39];
		connect.read_exact(&mut reply).expect("connect reply");
		assert!(
			std::str::from_utf8(&reply)
				.expect("reply text")
				.starts_with("HTTP/1.1 200")
		);
		connect.write_all(b"connect").expect("connect tunnel");
		let mut echoed = [0; 7];
		connect.read_exact(&mut echoed).expect("connect echo");
		assert_eq!(&echoed, b"connect");
		drop(connect);
		proxy.join().expect("connect proxy");

		let (mut socks, proxy) = serve_once(policy(port));
		socks.write_all(&[5, 1, 2]).expect("socks greeting");
		let mut selected = [0; 2];
		socks.read_exact(&mut selected).expect("socks selection");
		assert_eq!(selected, [5, 2]);
		socks_auth(&mut socks);
		socks
			.write_all(&[
				5,
				1,
				0,
				3,
				9,
				b'1',
				b'2',
				b'7',
				b'.',
				b'0',
				b'.',
				b'0',
				b'.',
				b'1',
				(port >> 8) as u8,
				port as u8,
			])
			.expect("socks connect");
		let mut accepted = [0; 10];
		socks.read_exact(&mut accepted).expect("socks reply");
		assert_eq!(accepted[1], 0);
		socks.write_all(b"socks").expect("socks tunnel");
		let mut echoed = [0; 5];
		socks.read_exact(&mut echoed).expect("socks echo");
		assert_eq!(&echoed, b"socks");
		drop(socks);
		proxy.join().expect("socks proxy");
		upstream_task.join().expect("upstream task");
	}

	#[test]
	fn connect_tunnel_accepts_a_fragmented_matching_tls_client_hello() {
		let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("upstream");
		let port = upstream.local_addr().expect("upstream address").port();
		let hello = fragmented_client_hello("LoCaLhOsT");
		let expected = hello.clone();
		let upstream_task = thread::spawn(move || {
			let (mut stream, _) = upstream.accept().expect("upstream client");
			let mut received = vec![0; expected.len()];
			stream.read_exact(&mut received).expect("TLS ClientHello");
			assert_eq!(received, expected);
			stream.write_all(b"ok").expect("upstream reply");
		});

		let (mut client, proxy) = serve_once(host_policy("localhost", port));
		write!(
			client,
			"CONNECT localhost:{port} HTTP/1.1\r\nProxy-Authorization: Basic \
			 b21wOnRlc3QtdG9rZW4=\r\nHost: localhost:{port}\r\n\r\n"
		)
		.expect("CONNECT request");
		let mut reply = [0; 39];
		client.read_exact(&mut reply).expect("CONNECT success");
		let split = hello.len() / 2;
		client.write_all(&hello[..split]).expect("first fragment");
		thread::sleep(Duration::from_millis(10));
		client.write_all(&hello[split..]).expect("second fragment");
		let mut echoed = [0; 2];
		client.read_exact(&mut echoed).expect("upstream reply");
		assert_eq!(&echoed, b"ok");
		drop(client);
		proxy.join().expect("proxy task");
		upstream_task.join().expect("upstream task");
	}

	#[test]
	fn socks_tunnel_accepts_a_matching_tls_client_hello() {
		let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("upstream");
		let port = upstream.local_addr().expect("upstream address").port();
		let hello = client_hello(Some("localhost"));
		let expected = hello.clone();
		let upstream_task = thread::spawn(move || {
			let (mut stream, _) = upstream.accept().expect("upstream client");
			let mut received = vec![0; expected.len()];
			stream.read_exact(&mut received).expect("TLS ClientHello");
			assert_eq!(received, expected);
			stream.write_all(b"ok").expect("upstream reply");
		});

		let (mut client, proxy) = serve_once(host_policy("localhost", port));
		client.write_all(&[5, 1, 2]).expect("SOCKS greeting");
		let mut selected = [0; 2];
		client.read_exact(&mut selected).expect("SOCKS selection");
		assert_eq!(selected, [5, 2]);
		socks_auth(&mut client);
		client
			.write_all(&[
				5,
				1,
				0,
				3,
				9,
				b'l',
				b'o',
				b'c',
				b'a',
				b'l',
				b'h',
				b'o',
				b's',
				b't',
				(port >> 8) as u8,
				port as u8,
			])
			.expect("SOCKS request");
		let mut accepted = [0; 10];
		client.read_exact(&mut accepted).expect("SOCKS success");
		assert_eq!(accepted[1], 0);
		client.write_all(&hello).expect("TLS ClientHello");
		let mut echoed = [0; 2];
		client.read_exact(&mut echoed).expect("upstream reply");
		assert_eq!(&echoed, b"ok");
		drop(client);
		proxy.join().expect("proxy task");
		upstream_task.join().expect("upstream task");
	}

	#[test]
	fn mismatched_tunnel_sni_reaches_the_shared_address_with_no_payload() {
		let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("upstream");
		let port = upstream.local_addr().expect("upstream address").port();
		let upstream_task = thread::spawn(move || {
			for _ in 0..2 {
				let (mut stream, _) = upstream.accept().expect("upstream client");
				stream
					.set_read_timeout(Some(Duration::from_secs(1)))
					.expect("read timeout");
				assert_tunnel_closed(&mut stream);
			}
		});
		let hello = client_hello(Some("denied.localhost"));

		let (mut connect, proxy) = serve_once(host_policy("localhost", port));
		write!(
			connect,
			"CONNECT localhost:{port} HTTP/1.1\r\nProxy-Authorization: Basic \
			 b21wOnRlc3QtdG9rZW4=\r\nHost: localhost:{port}\r\n\r\n"
		)
		.expect("CONNECT request");
		let mut reply = [0; 39];
		connect.read_exact(&mut reply).expect("CONNECT success");
		connect.write_all(&hello).expect("mismatched ClientHello");
		assert_tunnel_closed(&mut connect);
		drop(connect);
		proxy.join().expect("CONNECT proxy");

		let (mut socks, proxy) = serve_once(host_policy("localhost", port));
		socks.write_all(&[5, 1, 2]).expect("SOCKS greeting");
		let mut selected = [0; 2];
		socks.read_exact(&mut selected).expect("SOCKS selection");
		assert_eq!(selected, [5, 2]);
		socks_auth(&mut socks);
		socks
			.write_all(&[
				5,
				1,
				0,
				3,
				9,
				b'l',
				b'o',
				b'c',
				b'a',
				b'l',
				b'h',
				b'o',
				b's',
				b't',
				(port >> 8) as u8,
				port as u8,
			])
			.expect("SOCKS request");
		let mut accepted = [0; 10];
		socks.read_exact(&mut accepted).expect("SOCKS success");
		socks.write_all(&hello).expect("mismatched ClientHello");
		assert_tunnel_closed(&mut socks);
		drop(socks);
		proxy.join().expect("SOCKS proxy");
		upstream_task.join().expect("upstream task");
	}

	#[test]
	fn missing_malformed_and_oversized_tls_client_hellos_are_not_forwarded() {
		assert_tunnel_rejected(b"opaque");
		assert_tunnel_rejected(&client_hello(None));
		assert_tunnel_rejected(&client_hello(Some("127.0.0.1")));
		assert_tunnel_rejected(&[22, 3, 3, 0, 4, 1, 0, 0, 0]);
		assert_tunnel_rejected(&[22, 3, 3, 0, 4, 1, 1, 0, 0]);
	}

	#[test]
	fn headers_are_bounded_cumulatively_and_by_count() {
		let (mut client, proxy) = serve_once(policy(80));
		let path = "x".repeat(MAX_HEADER_BYTES - 48);
		write!(
			client,
			"GET http://127.0.0.1:80/{path} HTTP/1.1\r\nX-Overflow: retained-never\r\n\r\n"
		)
		.expect("oversized aggregate request");
		let mut response = Vec::new();
		let _ = client.read_to_end(&mut response);
		assert!(response.is_empty());
		drop(client);
		proxy.join().expect("aggregate proxy");

		let (mut client, proxy) = serve_once(policy(80));
		write!(client, "GET http://127.0.0.1:80/ HTTP/1.1\r\n").expect("request line");
		for index in 0..=MAX_HEADER_COUNT {
			write!(client, "X-{index}: value\r\n").expect("header");
		}
		client.write_all(b"\r\n").expect("header terminator");
		let mut response = String::new();
		client
			.read_to_string(&mut response)
			.expect("header count response");
		assert!(response.starts_with("HTTP/1.1 403"));
		drop(client);
		proxy.join().expect("header count proxy");
	}

	#[test]
	fn early_denial_survives_unread_request_bytes() {
		// The denial fires while request bytes beyond the proxy's read buffer are
		// still queued; closing over them would reset the connection instead.
		let (mut client, proxy) = serve_once(policy(80));
		let mut request = b"GET http://127.0.0.1:80/ HTTP/1.1\r\n".to_vec();
		for index in 0..=MAX_HEADER_COUNT {
			write!(request, "X-{index}: value\r\n").expect("header");
		}
		request.extend_from_slice(b"\r\n");
		request.resize(request.len() + 32 * 1024, b'x');
		client
			.write_all(&request)
			.expect("request past the header limit");
		client
			.shutdown(std::net::Shutdown::Write)
			.expect("request end");
		let mut response = String::new();
		client
			.read_to_string(&mut response)
			.expect("denial is delivered before a clean close");
		assert!(response.starts_with("HTTP/1.1 403"));
		proxy.join().expect("denial proxy");
	}

	/// Accepts the way BSD and macOS do for a nonblocking listener: the stream
	/// inherits the listener's `O_NONBLOCK`, which Linux never passes on.
	struct InheritingListener(TcpListener);

	impl BrokerListener for InheritingListener {
		type Stream = TcpStream;

		fn accept(&self) -> io::Result<Self::Stream> {
			let (stream, _) = self.0.accept()?;
			stream.set_nonblocking(true)?;
			Ok(stream)
		}

		#[cfg(unix)]
		fn make_nonblocking(&self) -> io::Result<()> {
			self.0.make_nonblocking()
		}

		#[cfg(unix)]
		fn descriptor(&self) -> BorrowedFd<'_> {
			self.0.descriptor()
		}

		#[cfg(not(unix))]
		fn address(&self) -> io::Result<SocketAddr> {
			self.0.address()
		}
	}

	#[test]
	fn requests_arriving_after_accept_survive_an_inherited_nonblocking_socket() {
		let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("upstream");
		let port = upstream.local_addr().expect("upstream address").port();
		let upstream_task = thread::spawn(move || {
			let (stream, _) = upstream.accept().expect("upstream client");
			let mut reader = BufReader::new(stream.try_clone().expect("clone"));
			let mut line = String::new();
			while line != "\r\n" {
				line.clear();
				reader.read_line(&mut line).expect("request head");
			}
			let mut body = [0_u8; 5];
			reader.read_exact(&mut body).expect("request body");
			assert_eq!(&body, b"hello");
			let mut stream = stream;
			stream
				.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
				.expect("response");
		});

		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("proxy listener");
		let address = listener.local_addr().expect("proxy address");
		let live = Arc::new(AtomicUsize::new(0));
		let broker = spawn_listener(
			"omp-scoped-proxy-test",
			InheritingListener(listener),
			policy(port),
			Arc::clone(&live),
		)
		.expect("broker");

		let mut client = TcpStream::connect(address).expect("connect proxy");
		// Every byte arrives after the broker has accepted, so no read may assume
		// the socket already holds data.
		let accepted = Instant::now();
		while live.load(Ordering::Acquire) == 0 {
			assert!(accepted.elapsed() < Duration::from_secs(5), "broker never accepted");
			thread::sleep(Duration::from_millis(5));
		}
		thread::sleep(Duration::from_millis(50));
		write!(
			client,
			"POST http://127.0.0.1:{port}/upload HTTP/1.1\r\nProxy-Authorization: Basic \
			 b21wOnRlc3QtdG9rZW4=\r\nContent-Length: 5\r\n\r\n"
		)
		.expect("request head");
		thread::sleep(Duration::from_millis(50));
		client.write_all(b"hello").expect("request body");
		client
			.set_read_timeout(Some(Duration::from_secs(5)))
			.expect("read timeout");
		let mut response = String::new();
		client.read_to_string(&mut response).expect("response");
		assert!(response.starts_with("HTTP/1.1 204"), "response: {response:?}");
		drop(client);
		upstream_task.join().expect("upstream task");
		drop(broker);
	}

	#[test]
	fn over_limit_denial_survives_unread_request_bytes() {
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("proxy listener");
		let address = listener.local_addr().expect("proxy address");
		let mut client = TcpStream::connect(address).expect("connect proxy");
		// The whole request is queued before the broker accepts, so closing right
		// after the denial would close over unread input and reset.
		let mut request = b"GET http://127.0.0.1:80/ HTTP/1.1\r\n\r\n".to_vec();
		request.resize(request.len() + 32 * 1024, b'x');
		client.write_all(&request).expect("request");
		client
			.shutdown(std::net::Shutdown::Write)
			.expect("request end");
		let saturated = Arc::new(AtomicUsize::new(MAX_CONNECTIONS));
		let broker =
			spawn_listener("omp-scoped-proxy-test", listener, policy(80), saturated).expect("broker");
		let mut response = String::new();
		client
			.read_to_string(&mut response)
			.expect("over-limit denial is delivered before a clean close");
		assert!(response.starts_with("HTTP/1.1 403"));
		drop(broker);
	}

	#[test]
	fn over_limit_rejections_never_stall_accept() {
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("proxy listener");
		let address = listener.local_addr().expect("proxy address");
		let saturated = Arc::new(AtomicUsize::new(MAX_CONNECTIONS));
		let broker =
			spawn_listener("omp-scoped-proxy-test", listener, policy(80), saturated).expect("broker");
		// Silent clients never end their input, so every lingering rejection holds
		// its drain open; clients past the rejection cap must still be answered.
		// A stalled accept delays one client by a full drain timeout, so each
		// client is timed on its own against half of it. Bounding the whole loop
		// by one timeout would instead fail on a slow runner where 40 sequential
		// connects merely add up.
		let mut clients = Vec::new();
		for index in 0..MAX_LINGERING_REJECTIONS + 8 {
			let started = Instant::now();
			let mut client = TcpStream::connect(address).expect("connect proxy");
			client
				.set_read_timeout(Some(Duration::from_secs(5)))
				.expect("read timeout");
			let mut response = Vec::new();
			let mut byte = [0_u8; 1];
			while !response.ends_with(b"\r\n\r\n") {
				client.read_exact(&mut byte).expect("over-limit denial");
				response.push(byte[0]);
			}
			assert!(response.starts_with(b"HTTP/1.1 403"));
			let elapsed = started.elapsed();
			assert!(
				elapsed < DENIAL_DRAIN_TIMEOUT / 2,
				"accept waited on a lingering rejection: client {index} took {elapsed:?} to be denied"
			);
			clients.push(client);
		}
		drop(clients);
		drop(broker);
	}

	/// Wraps a real listener and fails its first accepts with scripted errnos,
	/// and every later one with `EMFILE` while `exhausted`, counting each
	/// call. A failed accept leaves the pending connection queued, as the
	/// kernel does for exhaustion, so the listener stays readable.
	#[cfg(unix)]
	struct ScriptedListener {
		inner:     TcpListener,
		failures:  &'static [i32],
		exhausted: bool,
		calls:     Arc<AtomicUsize>,
	}

	#[cfg(unix)]
	impl BrokerListener for ScriptedListener {
		type Stream = TcpStream;

		fn accept(&self) -> io::Result<Self::Stream> {
			let call = self.calls.fetch_add(1, Ordering::AcqRel);
			if let Some(&code) = self.failures.get(call) {
				return Err(io::Error::from_raw_os_error(code));
			}
			if self.exhausted {
				return Err(io::Error::from_raw_os_error(libc::EMFILE));
			}
			self.inner.accept().map(|(stream, _)| stream)
		}

		fn make_nonblocking(&self) -> io::Result<()> {
			self.inner.make_nonblocking()
		}

		fn descriptor(&self) -> BorrowedFd<'_> {
			self.inner.descriptor()
		}
	}

	/// A scripted loopback listener, its address and its accept counter.
	#[cfg(unix)]
	fn scripted(
		failures: &'static [i32],
		exhausted: bool,
	) -> (ScriptedListener, SocketAddr, Arc<AtomicUsize>) {
		let inner = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("proxy listener");
		let address = inner.local_addr().expect("proxy address");
		let calls = Arc::new(AtomicUsize::new(0));
		(ScriptedListener { inner, failures, exhausted, calls: Arc::clone(&calls) }, address, calls)
	}

	#[cfg(unix)]
	#[test]
	fn an_idle_broker_waits_without_calling_accept() {
		let (listener, _, calls) = scripted(&[], false);
		let broker = spawn_listener(
			"omp-scoped-proxy-test",
			listener,
			policy(80),
			Arc::new(AtomicUsize::new(0)),
		)
		.expect("broker");
		thread::sleep(Duration::from_millis(200));
		assert_eq!(calls.load(Ordering::Acquire), 0, "an idle broker polled accept");
		drop(broker);
	}

	#[cfg(unix)]
	#[test]
	fn transient_and_exhausted_accept_failures_keep_the_broker_serving() {
		let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("upstream");
		let port = upstream.local_addr().expect("upstream address").port();
		let upstream_task = thread::spawn(move || {
			let (mut stream, _) = upstream.accept().expect("upstream client");
			let mut reader = BufReader::new(stream.try_clone().expect("clone"));
			let mut line = String::new();
			while line != "\r\n" {
				line.clear();
				reader.read_line(&mut line).expect("request head");
			}
			stream
				.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
				.expect("response");
		});

		let failures = &[libc::ECONNABORTED, libc::EMFILE, libc::EINTR, libc::ENOBUFS, libc::EPROTO];
		let (listener, address, calls) = scripted(failures, false);
		let broker = spawn_listener(
			"omp-scoped-proxy-test",
			listener,
			policy(port),
			Arc::new(AtomicUsize::new(0)),
		)
		.expect("broker");
		let started = Instant::now();
		let mut client = TcpStream::connect(address).expect("connect proxy");
		write!(
			client,
			"GET http://127.0.0.1:{port}/ HTTP/1.1\r\nProxy-Authorization: Basic \
			 b21wOnRlc3QtdG9rZW4=\r\n\r\n"
		)
		.expect("request");
		client
			.set_read_timeout(Some(Duration::from_secs(5)))
			.expect("read timeout");
		let mut response = String::new();
		client.read_to_string(&mut response).expect("response");
		assert!(response.starts_with("HTTP/1.1 204"), "response: {response:?}");
		assert_eq!(calls.load(Ordering::Acquire), failures.len() + 1);
		// The two exhausted accepts waited out the first two backoff steps.
		assert!(started.elapsed() >= AcceptBackoff::FIRST * 3);
		upstream_task.join().expect("upstream task");
		drop(broker);
	}

	#[cfg(unix)]
	#[test]
	fn persistent_exhaustion_backs_off_instead_of_spinning() {
		let (listener, address, calls) = scripted(&[], true);
		let broker = spawn_listener(
			"omp-scoped-proxy-test",
			listener,
			policy(80),
			Arc::new(AtomicUsize::new(0)),
		)
		.expect("broker");
		// The pending connection keeps the listener readable while every accept
		// fails.
		let _client = TcpStream::connect(address).expect("connect proxy");
		thread::sleep(Duration::from_millis(300));
		// Waits of 5, 10, 20, 40, 80 and 160 ms fit at most seven accepts in
		// 300 ms; a spinning listener makes thousands.
		let made = calls.load(Ordering::Acquire);
		assert!((2..=8).contains(&made), "{made} accepts in 300 ms of exhaustion");
		drop(broker);
	}

	#[cfg(unix)]
	#[test]
	fn stopping_ends_an_exhaustion_backoff_at_once() {
		let shutdown = Arc::new(AtomicBool::new(false));
		let (wake, woken) = UnixStream::pair().expect("wake pair");
		let stop = StopSignal { shutdown: Arc::clone(&shutdown), woken };
		let pausing = thread::spawn(move || {
			let started = Instant::now();
			(stop.pause(Duration::from_secs(30)), started.elapsed())
		});
		thread::sleep(Duration::from_millis(50));
		shutdown.store(true, Ordering::Release);
		drop(wake);
		let (stopped, waited) = pausing.join().expect("pause");
		assert!(stopped, "the pause did not report the stop");
		assert!(waited < Duration::from_secs(10), "the backoff outlived its stop: {waited:?}");
	}

	#[test]
	fn denial_drain_is_bounded_by_time_and_bytes() {
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("listener");
		let mut peer = TcpStream::connect(listener.local_addr().expect("address")).expect("connect");
		let (client, _) = listener.accept().expect("accept");
		let mut reader = client.try_clone().expect("reader");

		let started = Instant::now();
		drain(&client, &mut reader, MAX_DENIAL_DRAIN_BYTES, Duration::from_millis(100));
		assert!(
			started.elapsed() < Duration::from_secs(5),
			"drain outlived its timeout on a silent peer"
		);

		peer.write_all(&[0; 64]).expect("tail");
		drain(&client, &mut reader, 16, Duration::from_secs(30));
		client
			.set_read_timeout(Some(Duration::from_secs(5)))
			.expect("read timeout");
		let mut rest = [0_u8; 48];
		reader.read_exact(&mut rest).expect("undrained tail");
		drop(peer);
		assert_eq!(reader.read(&mut rest).expect("end of stream"), 0);
	}

	#[test]
	fn http_basic_auth_requires_the_omp_capability_shape() {
		assert_eq!(http_token("Basic b21wOnRlc3Q=").as_deref(), Some("test"));
		assert_eq!(http_token("Basic b3RoZXI6dGVzdA="), None);
		assert_eq!(http_token("Basic not-base64"), None);
		assert_eq!(http_token("Bearer token"), None);
	}

	#[test]
	fn attempt_registry_is_bounded_and_invalidates_evicted_capabilities() {
		let proxy = ScopedProxy::start(&SandboxSettings::default()).expect("broker");
		for _ in 0..=MAX_ATTEMPTS {
			proxy.begin_attempt(None);
		}
		assert!(proxy.attempts.lock().len() <= MAX_ATTEMPTS);
	}

	#[test]
	fn broker_denials_are_scoped_to_one_attempt() {
		let proxy = ScopedProxy::start(&SandboxSettings::default()).expect("broker");
		let first = proxy.begin_attempt(None);
		let second = proxy.begin_attempt(None);
		let policy =
			ProxyPolicy::from_settings(&SandboxSettings::default(), None, Arc::clone(&proxy.attempts));
		assert!(policy.authorize(&first, "blocked.example", 443).is_err());
		assert_eq!(
			proxy.finish_attempt(&first),
			refusal("blocked.example", 443, BrokerRefusal::Policy)
		);
		assert!(policy.authorize(&first, "delayed.example", 443).is_err());
		assert!(policy.authorize(&second, "current.example", 443).is_err());
		assert_eq!(
			proxy.finish_attempt(&second),
			refusal("current.example", 443, BrokerRefusal::Policy)
		);
		assert_eq!(proxy.finish_attempt(&second), None, "a refusal is consumed exactly once");
	}

	#[test]
	fn broker_owns_its_listener_lifetime() {
		let settings = SandboxSettings::default();
		let proxy = ScopedProxy::start(&settings).expect("broker");
		assert_ne!(proxy.port(), 0);
		#[cfg(target_os = "linux")]
		let endpoint = proxy.socket().to_path_buf();
		#[cfg(target_os = "linux")]
		assert!(endpoint.exists());
		drop(proxy);
		#[cfg(target_os = "linux")]
		assert!(!endpoint.exists());
	}

	#[test]
	fn connection_limit_is_bounded() {
		assert_eq!(MAX_CONNECTIONS, 32);
		assert_eq!(CONNECT_TIMEOUT, Duration::from_secs(30));
		assert_eq!(IDLE_TIMEOUT, Duration::from_secs(30));
	}
}
