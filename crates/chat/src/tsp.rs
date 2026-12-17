//! Native Tern Surface Protocol presentation for the terminal chat host.
//!
//! This is deliberately a presenter, not a second chat tree. It derives TSP
//! nodes from the existing chat projection and leaves all input ownership with
//! the ordinary terminal host.

use std::{
	collections::VecDeque,
	fs, io,
	path::{Path, PathBuf},
	sync::Arc,
	time::Duration,
};

use bytes::BytesMut;
use omp_core::{FastHashMap, Hash32, Str, base64};
use omp_tui::{
	IntoComponent as _,
	components::TextLeaf,
	tsp::{
		DEFAULT_APC_LIMIT, DEFAULT_CREDITS,
		frame::{Encoder, Incoming},
		record::{Direction, Recorder},
		wire::{
			Close, Event, Frame, Hello, Kind, Mode, Node, Op, Open, Query, Reply, TextMode, Verb,
		},
	},
};
use serde::Serialize;
use serde_json::{Map, Value};
use strum::{EnumCount as _, IntoStaticStr, VariantArray as _};

use crate::{
	chrome::PLACEHOLDER,
	project::{BlockKind, BlockView, RenderedBlock},
	settings::TspStreamPacing,
	transcript::REVEAL_HORIZON,
};

mod effort;
pub mod prefs;

pub use effort::THINKING_CYCLE;
pub use prefs::PREFS_ID;

const SURFACE_ID: &str = "omp-chat";
const COVER_ID: &str = "omp-screen";
const MAIN_ID: &str = "main";
const DOCK_ID: &str = "dock";
const LAYER_ID: &str = "layer";
const COMPOSER_ID: &str = "composer";
const STATUS_ID: &str = "status";

/// Bytes of an image by its content address (sha256 hex). The application reads
/// them from its blob store, as the cell renderer's `<img>` does
/// ([`artifact_blob_source`]).
pub type BlobSource = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

/// Most blob queries kept to pair late replies.
const MAX_BLOB_QUERIES: usize = 16;
/// How long a `blobs` query may go unanswered before its ids go inline (v1's
/// `BLOB_REPLY_MS`).
const BLOB_REPLY: Duration = Duration::from_secs(3);

/// One image's media type and bytes.
#[derive(Clone)]
struct Blob {
	mime:  Str,
	bytes: Arc<Vec<u8>>,
}

/// Where one content address stands on this terminal connection.
#[derive(Clone)]
enum BlobState {
	/// The source has no bytes for it, or they do not hash to it.
	Unavailable,
	/// Asked of the terminal; sent inline if the reply lacks it or never comes.
	Asked(Blob),
	/// Held by the terminal, or sent inline, on this connection.
	Sent,
}

/// A `blobs` query. The terminal answers each query once, in order.
struct BlobQuery {
	ids:      Vec<Str>,
	/// When the ids go inline unless answered; `None` once that has happened.
	deadline: Option<Duration>,
}

/// Blob delivery of one surface (ADR 0041 phase 4). Its source and cache
/// survive a new terminal epoch; what the terminal holds does not.
#[derive(Default)]
struct BlobLedger {
	source:  Option<BlobSource>,
	cache:   Option<PathBuf>,
	states:  FastHashMap<String, BlobState>,
	queries: VecDeque<BlobQuery>,
	replies: VecDeque<Vec<Str>>,
	/// Replies still owed to queries asked before a reset. Each reset adds what
	/// it leaves owed, and each such reply pops one: a later reset keeps the
	/// count an earlier one left.
	stale:   usize,
}

impl BlobLedger {
	/// A new terminal epoch asks again: the terminal may have lost what it held.
	fn reset(&mut self) {
		// The terminal still owes a reply to each query it has not answered. Those
		// replies belong to the old epoch and must not pair with a query asked after
		// this reset. A reply already queued is not owed. Owed replies from an earlier
		// reset stay owed, so the count accumulates.
		self.stale += self.queries.len().saturating_sub(self.replies.len());
		self.states.clear();
		self.queries.clear();
		self.replies.clear();
	}
}

/// Whether `id` is a sha256 content address: 64 lowercase hex digits. Only such
/// an id ever names a file in the blob cache.
fn is_content_address(id: &str) -> bool {
	id.len() == 64
		&& id
			.bytes()
			.all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Writes `bytes` to `<dir>/<id>` through a temporary name, unless that file is
/// there. A failure only means Tern does not find the blob, so it is asked
/// about and then sent inline. The directory is never created: only Tern
/// creates it.
fn write_aside(dir: &Path, id: &str, bytes: &[u8]) {
	if !is_content_address(id) {
		return;
	}
	let target = dir.join(id);
	if target.exists() {
		return;
	}
	let temp = dir.join(format!("{id}.tmp{}", std::process::id()));
	if fs::write(&temp, bytes)
		.and_then(|()| fs::rename(&temp, &target))
		.is_err()
	{
		let _ = fs::remove_file(&temp);
	}
}

/// Every `(blob id, media type)` of an `image` node under `node`.
fn image_blobs(node: &Node, out: &mut Vec<(Str, Str)>) {
	if matches!(node.k, Kind::Image)
		&& let (Some(Value::String(id)), Some(Value::String(mime))) =
			(node.p.get("blob"), node.p.get("mime"))
	{
		out.push((Str::new(id.as_str()), Str::new(mime.as_str())));
	}
	for child in &node.c {
		image_blobs(child, out);
	}
}

/// The terminal's blob cache directory from `TERN_BLOB_DIR`, when it is set
/// (ADR 0041 phase 4).
pub(crate) fn tern_blob_dir() -> Option<PathBuf> {
	std::env::var_os("TERN_BLOB_DIR")
		.filter(|dir| !dir.is_empty())
		.map(PathBuf::from)
}

/// Reads an image's bytes through the application's `artifact://` resolver, the
/// one the cell renderer's `<img>` uses, so both presentations name the same
/// blob.
pub(crate) fn artifact_blob_source() -> BlobSource {
	Arc::new(|id: &str| {
		let path = omp_tui::resolve_image_source(&format!("artifact://sha256/{id}"))?;
		fs::read(path).ok()
	})
}

#[derive(Clone, Debug)]
struct BlockState {
	id:        Str,
	text_id:   Str,
	text:      Str,
	finalized: bool,
}

#[derive(Serialize)]
struct Stylesheet {
	sf:   Str,
	name: Str,
	css:  Str,
}

/// The `screen` surface that covers the pane while a full-screen overlay draws
/// natively.
///
/// Tern keeps the session surface live underneath: its document, focus and
/// frame numbering stay as they were, frames addressed to it still apply, and
/// it shows again exactly as it was once the cover closes.
struct Cover {
	opened:   bool,
	/// Next frame number. It never restarts, so a late `ack` for an earlier
	/// cover cannot be taken for one of the next.
	next_seq: u64,
	acked:    u64,
	/// The mounted view as last sent; `None` when none is.
	view:     Option<Node>,
}

impl Cover {
	fn new() -> Self {
		Self { opened: false, next_seq: 1, acked: 0, view: None }
	}

	fn credit_available(&self, credits: u32) -> bool {
		(self.next_seq.saturating_sub(1)).saturating_sub(self.acked) < u64::from(credits)
	}

	/// Drops the cover, whether Tern removed it or the presenter closed it.
	/// Frames still in flight will never be acknowledged, so the credit window
	/// starts over.
	fn forget(&mut self) {
		self.opened = false;
		self.acked = self.next_seq.saturating_sub(1);
		self.view = None;
	}
}

/// One terminal-epoch TSP surface presenter.
///
/// The surface sits in the pane as the [`Mode`] it was built for. The chat
/// session is inline; a screen surface is discarded when it closes; a flow
/// surface is command output that stays in the scrollback, never listens and
/// mounts none of the session chrome. While an inline session is live it can
/// cover the pane with a second, screen, surface ([`Surface::present_cover`]).
pub struct Surface {
	id:               Str,
	mode:             Mode,
	hello:            Hello,
	encoder:          Encoder,
	recorder:         Option<Recorder>,
	next_seq:         u64,
	acked:            u64,
	blocks:           FastHashMap<u64, BlockState>,
	opened:           bool,
	adopting:         bool,
	suspended:        bool,
	dirty:            bool,
	last_paced:       Option<Duration>,
	composer_mounted: bool,
	composer:         Str,
	composer_cursor:  u32,
	/// Whether the host wants the composer to accept a `send`
	/// ([`Surface::set_sendable`]).
	sendable:         bool,
	/// Whether Tern was last told the composer is `sendable`.
	sendable_sent:    bool,
	status_mounted:   bool,
	status_text:      Str,
	/// Thinking effort the status band should show; `None` when the model
	/// cannot reason.
	effort:           Option<Str>,
	/// The effort level and glyph kind of the mounted status band.
	status_effort:    Option<(Str, Option<Kind>)>,
	approval_id:      Str,
	form_id:          Str,
	/// What each [`Sheet`] last sent, so the next one is patched in place.
	sheets:           [Option<Node>; Sheet::COUNT],
	cover:            Cover,
	/// Blob delivery of this terminal connection (ADR 0041 phase 4).
	blobs:            BlobLedger,
	events:           VecDeque<Event>,
}

/// A node the presenter keeps mounted in the layer region and patches in
/// place as it changes ([`Surface::present_sheet`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::EnumCount)]
pub enum Sheet {
	/// The open picker overlay (models, prompt history).
	Picker,
	/// The composer's completion list at the caret.
	Completion,
}

/// HTML-like element tags supported by Tern's `el` vocabulary.
#[derive(Clone, Copy, Debug, Eq, IntoStaticStr, PartialEq)]
#[strum(serialize_all = "lowercase")]
pub enum ElementTag {
	/// Form root.
	Form,
	/// Generic block.
	Div,
	/// Form label.
	Label,
	/// Generic input.
	Input,
	/// Action button.
	Button,
	/// Inline text.
	Span,
	/// Select control.
	Select,
	/// Select option.
	Option,
}

/// Builds a typed TSP `el` node.
#[must_use]
pub fn element_node(
	id: Str,
	tag: ElementTag,
	props: Map<String, Value>,
	children: Vec<Node>,
) -> Node {
	let tag: &'static str = tag.into();
	let mut props = props;
	props.insert("tag".into(), Value::String(tag.into()));
	Node { id, k: Kind::El, p: props, c: children }
}

fn approval_node(id: &str, reason: &str) -> Node {
	let mut form = Map::new();
	form.insert("class".into(), Value::String("omp-approval".into()));
	let mut message = Map::new();
	message.insert("text".into(), Value::String(reason.into()));
	let button = |suffix: &str, label: &str, action: &str| {
		let mut props = Map::new();
		props.insert("text".into(), Value::String(label.into()));
		props.insert(
			"actions".into(),
			Value::Object(Map::from_iter([(String::from("click"), Value::String(action.into()))])),
		);
		element_node(Str::from(format!("{id}-{suffix}")), ElementTag::Button, props, Vec::new())
	};
	element_node(Str::new_static("approval"), ElementTag::Form, form, vec![
		element_node(Str::from(format!("{id}-reason")), ElementTag::Div, message, Vec::new()),
		button("approve", "Approve", "approve"),
		button("deny", "Deny", "deny"),
	])
}
impl Surface {
	/// Starts a surface for a terminal whose `hello` beat the DA1 fence.
	///
	/// `mode` is where the surface sits. Only an inline surface adopts one Tern
	/// still holds (`adopt`). A flow surface needs the terminal `flow` feature;
	/// without it [`Surface::present`] refuses with
	/// [`io::ErrorKind::Unsupported`] and the caller prints plainly instead.
	///
	/// That reply reached the host through the startup probe rather than
	/// through [`Surface::incoming`], so it is recorded here: a recording
	/// `surface-play` replays must hold both directions of the handshake.
	pub fn new(hello: Hello, mode: Mode, adopt: bool) -> Self {
		let mut surface = Self::with_hello(hello, mode, adopt);
		surface.record_reply(&Reply::Hello(surface.hello.clone()));
		surface
	}

	/// Starts an optimistic v1 surface before a `hello` reply arrives.
	///
	/// The assumed capabilities (every kind, the default `apc` limit and
	/// credits) are the ADR's phase-1 contract; a later reply narrows them
	/// through [`Surface::replace_hello`].
	pub fn optimistic(adopt: bool) -> Self {
		Self::with_hello(
			Hello {
				v:             1,
				term:          Str::new_static("tern"),
				ver:           None,
				kinds:         Kind::VARIANTS
					.iter()
					.map(|kind| Str::new_static((*kind).into()))
					.collect(),
				features:      Vec::new(),
				apc:           Some(DEFAULT_APC_LIMIT as u32),
				credits:       Some(DEFAULT_CREDITS),
				cols:          None,
				cell:          None,
				dark:          None,
				reduce_motion: None,
				hour12:        None,
			},
			Mode::Inline,
			adopt,
		)
	}

	fn with_hello(hello: Hello, mode: Mode, adopt: bool) -> Self {
		let encoder = Encoder::new(hello.apc_limit());
		Self {
			id: Str::new_static(SURFACE_ID),
			mode,
			hello,
			encoder,
			recorder: Recorder::from_env(),
			next_seq: 1,
			acked: 0,
			blocks: FastHashMap::default(),
			opened: false,
			adopting: adopt && mode == Mode::Inline,
			suspended: false,
			dirty: true,
			last_paced: None,
			composer_mounted: false,
			composer: Str::default(),
			composer_cursor: u32::MAX,
			sendable: false,
			sendable_sent: false,
			status_mounted: false,
			status_text: Str::default(),
			effort: None,
			status_effort: None,
			approval_id: Str::default(),
			form_id: Str::default(),
			sheets: Default::default(),
			cover: Cover::new(),
			events: VecDeque::new(),
			blobs: BlobLedger::default(),
		}
	}

	/// Sets the thinking effort the status band shows from the next
	/// [`Self::present`]; `None` when the model cannot reason.
	pub fn set_effort(&mut self, level: Option<&str>) {
		if self.effort.as_deref() != level {
			self.effort = level.map(Str::new);
		}
	}

	/// Whether the terminal draws the data-first `prefs` sheet, so a settings
	/// panel describes itself as one instead of as an `el` form.
	#[must_use]
	pub fn draws_prefs(&self) -> bool {
		self.hello.draws(Kind::Prefs)
	}

	/// Adopts the capabilities a `hello` reply announced.
	pub fn replace_hello(&mut self, hello: Hello) {
		self.encoder.set_limit(hello.apc_limit());
		self.hello = hello;
	}

	/// Installs or replaces a stylesheet scoped to this surface.
	///
	/// Styles are sent only when Tern advertises `styles`; otherwise the
	/// caller keeps the semantic `el` nodes and Tern's own theme/layout.
	///
	/// # Errors
	///
	/// Returns invalid input for an illegal sheet name or a CSS payload over
	/// Tern's 256 KiB per-surface budget, or the writer error.
	pub fn set_stylesheet(
		&mut self,
		writer: &mut impl io::Write,
		name: &str,
		css: &str,
	) -> io::Result<()> {
		if !self.hello.has_feature("styles") {
			return Ok(());
		}
		if name.is_empty()
			|| name.len() > 64
			|| !name
				.bytes()
				.all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
		{
			return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid TSP stylesheet name"));
		}
		if css.len() > 256 * 1024 {
			return Err(io::Error::new(io::ErrorKind::InvalidInput, "TSP stylesheet exceeds 256 KiB"));
		}
		self.send(writer, Verb::Stylesheet, &Stylesheet {
			sf:   self.id.clone(),
			name: Str::new(name),
			css:  Str::new(css),
		})
	}

	/// Sets how an image's bytes are read by content address. Without a source
	/// no image is delivered, and its node shows what Tern draws for a missing
	/// blob.
	pub fn set_blob_source(&mut self, source: BlobSource) {
		self.blobs.source = Some(source);
	}

	/// Sets the terminal's blob cache directory (`TERN_BLOB_DIR`). Bytes are
	/// written there before the terminal is asked about them; the directory is
	/// never created.
	pub fn set_blob_cache(&mut self, dir: Option<PathBuf>) {
		self.blobs.cache = dir;
	}

	/// Re-enters the surface for a new terminal epoch.
	pub fn reenter(&mut self, adopt: bool) {
		self.opened = false;
		self.adopting = adopt && self.mode == Mode::Inline;
		if !self.adopting {
			self.blocks.clear();
		}
		self.composer_mounted = false;
		self.composer = Str::default();
		self.composer_cursor = u32::MAX;
		self.sendable_sent = false;
		self.status_mounted = false;
		self.status_text = Str::default();
		self.approval_id = Str::default();
		self.form_id = Str::default();
		self.sheets = Default::default();
		self.cover.forget();
		self.blobs.reset();
		self.dirty = true;
	}

	/// Earliest time the surface wants a wake: a paced stream's retry, or a blob
	/// query's deadline.
	pub fn next_wake(&self, pacing: TspStreamPacing) -> Option<Duration> {
		// A blob query is due at its deadline, unless the terminal answers first (ADR
		// 0041 phase 4).
		let blob = self
			.blobs
			.queries
			.iter()
			.filter_map(|query| query.deadline)
			.min();
		self.paced_next_wake(pacing).into_iter().chain(blob).min()
	}

	fn paced_next_wake(&self, pacing: TspStreamPacing) -> Option<Duration> {
		if pacing == TspStreamPacing::Paced {
			self
				.last_paced
				.map(|last| last.saturating_add(REVEAL_HORIZON))
		} else {
			None
		}
	}

	/// Emits pending native presentation updates if surface flow control allows.
	///
	/// A flow surface carries the blocks alone: the composer and the status band
	/// are the chat session chrome. One the terminal cannot show (no `flow`
	/// feature) is refused with [`io::ErrorKind::Unsupported`] before anything
	/// is written.
	pub fn present(
		&mut self,
		writer: &mut impl io::Write,
		blocks: &[RenderedBlock],
		composer: &str,
		cursor_utf16: u32,
		status: &str,
		now: Duration,
		pacing: TspStreamPacing,
	) -> io::Result<()> {
		if !self.supported() {
			return Err(io::ErrorKind::Unsupported.into());
		}
		if self.suspended || !self.credit_available() {
			self.dirty = true;
			return Ok(());
		}
		let mut ops = Vec::new();
		if !self.opened {
			let was_adopting = self.adopting;
			self.send_open(writer)?;
			if was_adopting {
				ops.extend([
					add(DOCK_ID, self.id.as_str(), Kind::Col, Map::new()),
					add(LAYER_ID, self.id.as_str(), Kind::Col, Map::new()),
				]);
			} else {
				ops.extend([
					add(MAIN_ID, self.id.as_str(), Kind::Col, Map::new()),
					add(DOCK_ID, self.id.as_str(), Kind::Col, Map::new()),
					add(LAYER_ID, self.id.as_str(), Kind::Col, Map::new()),
				]);
			}
			self.opened = true;
		}
		self.deliver_blobs(writer, blocks, now)?;
		self.blocks(blocks, &mut ops, now, pacing);
		if self.mode != Mode::Flow {
			self.composer(composer, cursor_utf16, &mut ops);
			self.status(status, &mut ops);
		}
		if ops.is_empty() {
			self.dirty = false;
			return Ok(());
		}
		self.send_frame(writer, ops)?;
		self.dirty = false;
		Ok(())
	}

	/// Presents or removes the native approval form in the layer region.
	pub fn present_approval(
		&mut self,
		writer: &mut impl io::Write,
		id: Option<&str>,
		reason: Option<&str>,
	) -> io::Result<()> {
		let next = id.map_or_else(Str::default, Str::new);
		if self.approval_id == next {
			return Ok(());
		}
		if self.suspended || !self.credit_available() {
			self.dirty = true;
			return Ok(());
		}
		let mut ops = Vec::new();
		if !self.approval_id.is_empty() {
			ops.push(Op::Del(Str::new_static("approval")));
		}
		if let (Some(id), Some(reason)) = (id, reason) {
			ops.push(add_node(approval_node(id, reason), LAYER_ID));
		}
		if !ops.is_empty() {
			self.send_frame(writer, ops)?;
		}
		self.approval_id = next;
		Ok(())
	}

	/// Presents or removes one surface-scoped settings form.
	pub fn present_form(
		&mut self,
		writer: &mut impl io::Write,
		node: Option<Node>,
	) -> io::Result<()> {
		let next = node
			.as_ref()
			.map_or_else(Str::default, |node| node.id.clone());
		if self.form_id == next {
			return Ok(());
		}
		if self.suspended || !self.credit_available() {
			self.dirty = true;
			return Ok(());
		}
		let mut ops = Vec::new();
		if !self.form_id.is_empty() {
			ops.push(Op::Del(self.form_id.clone()));
		}
		if let Some(node) = node {
			ops.push(add_node(node, LAYER_ID));
		}
		if !ops.is_empty() {
			self.send_frame(writer, ops)?;
		}
		self.form_id = next;
		Ok(())
	}

	/// Presents, patches or removes the node one [`Sheet`] holds in the layer
	/// region.
	///
	/// A sheet whose root id and kind stay the same is patched in place: a
	/// `set` with the props that changed (`null` for those it dropped), and its
	/// children patched alike while their ids and kinds stay in order, else
	/// replaced. So moving a picker's selection sends its `selected` and the
	/// preview's text, never its catalogue again. Nothing is sent while the
	/// node is unchanged.
	///
	/// # Errors
	/// Returns the error writing to the terminal.
	pub fn present_sheet(
		&mut self,
		writer: &mut impl io::Write,
		sheet: Sheet,
		node: Option<&Node>,
	) -> io::Result<()> {
		let slot = sheet as usize;
		if self.sheets[slot].as_ref() == node {
			return Ok(());
		}
		if self.suspended || !self.credit_available() {
			self.dirty = true;
			return Ok(());
		}
		let mut ops = Vec::new();
		match (self.sheets[slot].as_ref(), node) {
			(Some(old), Some(new)) => patch(old, new, LAYER_ID, &mut ops),
			(Some(old), None) => ops.push(Op::Del(old.id.clone())),
			(None, Some(new)) => ops.push(add_node(new.clone(), LAYER_ID)),
			(None, None) => {},
		}
		if !ops.is_empty() {
			self.send_frame(writer, ops)?;
		}
		self.sheets[slot] = node.cloned();
		Ok(())
	}

	/// Covers the pane with a `screen` surface that draws `view`, or removes the
	/// cover when `view` is `None`.
	///
	/// The session surface stays live underneath: frames for it keep applying
	/// and nothing is resent when the cover closes. A view is identified by the
	/// id of its root: while the view stays the same nothing is sent, a view
	/// whose root changed only its props is updated with one `set` of the
	/// changed props, any other change to it remounts it, and a new id replaces
	/// the old view in one frame. A cover is mounted only over an opened,
	/// unsuspended session.
	///
	/// # Errors
	/// Returns the error writing to the terminal.
	pub fn present_cover(
		&mut self,
		writer: &mut impl io::Write,
		view: Option<&Node>,
	) -> io::Result<()> {
		let Some(view) = view else {
			return self.drop_cover(writer);
		};
		if self.cover.opened && self.cover.view.as_ref() == Some(view) {
			return Ok(());
		}
		if !self.opened || self.suspended || !self.cover.credit_available(self.hello.credit_limit()) {
			self.dirty = true;
			return Ok(());
		}
		let mut ops = Vec::with_capacity(2);
		if self.cover.opened {
			match self.cover.view.as_ref() {
				Some(sent) if sent.id == view.id && sent.k == view.k && sent.c == view.c => {
					ops.push(Op::Set { id: view.id.clone(), props: changed_props(&sent.p, &view.p) });
					self.send_cover_frame(writer, ops)?;
					self.cover.view = Some(view.clone());
					return Ok(());
				},
				Some(sent) => ops.push(Op::Del(sent.id.clone())),
				None => {},
			}
		} else {
			let open = Open {
				id:     Str::new_static(COVER_ID),
				mode:   Mode::Screen,
				title:  None,
				role:   None,
				adopt:  None,
				listen: Some(true),
			};
			self.send(writer, Verb::Open, &open)?;
			self.cover.opened = true;
			ops.push(add(MAIN_ID, COVER_ID, Kind::Col, Map::new()));
		}
		ops.push(add_node(view.clone(), MAIN_ID));
		self.send_cover_frame(writer, ops)?;
		self.cover.view = Some(view.clone());
		Ok(())
	}

	/// Whether the terminal draws `node` and everything below it, kind by kind.
	/// A view it cannot draw is not sent, so its overlay stays in cells.
	#[must_use]
	pub fn draws(&self, node: &Node) -> bool {
		self.hello.draws(node.k) && node.c.iter().all(|child| self.draws(child))
	}

	/// Handles a terminal reply or event.
	pub fn incoming(&mut self, incoming: Incoming) {
		self.record_incoming(&incoming);
		match incoming {
			Incoming::Reply(Reply::Hello(hello)) => self.replace_hello(hello),
			Incoming::Reply(Reply::Blobs { .. }) if self.blobs.stale > 0 => {
				// Answers a query from before the last reset: it pairs with nothing.
				self.blobs.stale -= 1;
			},
			Incoming::Reply(Reply::Blobs { have }) => {
				self.blobs.replies.push_back(have);
				self.dirty = true;
			},
			Incoming::Event(Event::Ack { sf, s }) if sf == self.id => {
				self.acked = self.acked.max(s);
			},
			Incoming::Event(Event::Ack { sf, s }) if sf.as_str() == COVER_ID => {
				self.cover.acked = self.cover.acked.max(s);
			},
			Incoming::Event(Event::Gone { sf: Some(sf), .. }) if sf.as_str() == COVER_ID => {
				self.cover.forget();
				self.dirty = true;
			},
			Incoming::Event(Event::Gone { sf, .. })
				if sf.as_ref().is_none_or(|surface| surface == &self.id) =>
			{
				self.opened = false;
				self.adopting = false;
				self.blocks.clear();
				self.events.clear();
				self.blobs.reset();
				self.composer_mounted = false;
				self.composer = Str::default();
				self.composer_cursor = u32::MAX;
				self.sendable_sent = false;
				self.status_mounted = false;
				self.status_text = Str::default();
				self.approval_id = Str::default();
				self.form_id = Str::default();
				self.sheets = Default::default();
				self.dirty = true;
			},
			Incoming::Event(event) => self.events.push_back(event),
		}
	}

	/// Removes the next terminal interaction event for the host actor.
	pub fn take_event(&mut self) -> Option<Event> {
		self.events.pop_front()
	}

	/// Sets whether the composer is ready to accept a `send`: the host's
	/// verdict on whether Enter would reach it. The next frame carries the
	/// composer's `sendable` prop.
	pub const fn set_sendable(&mut self, sendable: bool) {
		self.sendable = sendable;
	}

	/// Whether `sf` and `id` name this surface's live composer: the inline
	/// surface is open and not suspended behind a cell overlay, and the
	/// editor node is mounted in it. A `send` for anything else is stale.
	#[must_use]
	pub fn addresses_composer(&self, sf: &str, id: &str) -> bool {
		self.opened
			&& !self.suspended
			&& self.composer_mounted
			&& sf == self.id.as_str()
			&& id == COMPOSER_ID
	}

	/// Suspends native composition so the regular renderer can paint overlays.
	///
	/// The cover goes first: it would hide what the renderer paints.
	pub fn suspend(&mut self, writer: &mut impl io::Write) -> io::Result<()> {
		self.drop_cover(writer)?;
		if !self.suspended {
			self.send_frame(writer, vec![Op::Suspend])?;
			self.suspended = true;
		}
		Ok(())
	}

	/// Resumes native composition after the cell overlay closes.
	pub fn resume(&mut self, writer: &mut impl io::Write) -> io::Result<()> {
		if self.suspended {
			self.send_frame(writer, vec![Op::Resume])?;
			self.suspended = false;
			self.dirty = true;
		}
		Ok(())
	}

	/// Closes the live epoch: the cover first, then the surface. An inline
	/// surface closed with `keep` stays in the scrollback for adoption and a
	/// flow surface stays there as command output; a screen surface is
	/// discarded whatever `keep` says.
	pub fn close(&mut self, writer: &mut impl io::Write, keep: bool) -> io::Result<()> {
		self.drop_cover(writer)?;
		if self.opened {
			let keep = keep && self.mode != Mode::Screen;
			self.send(writer, Verb::Close, &Close { id: self.id.clone(), keep })?;
			self.opened = false;
		}
		Ok(())
	}

	fn drop_cover(&mut self, writer: &mut impl io::Write) -> io::Result<()> {
		if self.cover.opened {
			let close = Close { id: Str::new_static(COVER_ID), keep: false };
			self.send(writer, Verb::Close, &close)?;
			self.cover.forget();
		}
		Ok(())
	}

	/// Whether a blocked frame still needs replaying after an `ack`.
	pub const fn dirty(&self) -> bool {
		self.dirty
	}

	fn credit_available(&self) -> bool {
		let unacknowledged = (self.next_seq.saturating_sub(1)).saturating_sub(self.acked);
		!self.listening() || unacknowledged < u64::from(self.hello.credit_limit())
	}

	/// Whether Tern hears this surface. A flow surface never reads its input, so
	/// Tern sends it no acks and its frames never wait for credits.
	const fn listening(&self) -> bool {
		!matches!(self.mode, Mode::Flow)
	}

	/// Whether the terminal can show this surface: an older Tern rejects the
	/// flow mode.
	fn supported(&self) -> bool {
		!matches!(self.mode, Mode::Flow) || self.hello.has_feature("flow")
	}

	/// Delivers the image blobs that `blocks` name and this terminal connection
	/// has not handled yet, before the frame that first refers to them (ADR
	/// 0041 phase 4). With the `blobs` feature the terminal is asked first and
	/// only the ids it lacks go inline; without it the bytes go inline at once.
	/// A frame never waits for a blob.
	fn deliver_blobs(
		&mut self,
		writer: &mut impl io::Write,
		blocks: &[RenderedBlock],
		now: Duration,
	) -> io::Result<()> {
		self.settle_blob_replies(writer)?;
		self.expire_blob_queries(writer, now)?;
		if self.blobs.source.is_none() || !self.hello.draws(Kind::Image) {
			return Ok(());
		}
		let mut named = Vec::new();
		for block in blocks {
			if let Some(node) = &block.description {
				image_blobs(node, &mut named);
			}
		}
		let mut fresh = Vec::new();
		for (id, mime) in named {
			if self.blobs.states.contains_key(id.as_str()) {
				continue;
			}
			let bytes = is_content_address(id.as_str())
				.then(|| {
					self
						.blobs
						.source
						.as_ref()
						.and_then(|source| source(id.as_str()))
				})
				.flatten()
				.filter(|bytes| Hash32::sum(bytes).to_hex().as_str() == id.as_str());
			match bytes {
				Some(bytes) => fresh.push((id, Blob { mime, bytes: Arc::new(bytes) })),
				None => {
					self
						.blobs
						.states
						.insert(id.to_string(), BlobState::Unavailable);
				},
			}
		}
		if fresh.is_empty() {
			return Ok(());
		}
		if !self.hello.has_feature("blobs") {
			for (id, blob) in fresh {
				// Sent only once the write succeeded: a failed one leaves the id unhandled, so
				// the next present delivers it again.
				self.send_blob(writer, &id, &blob)?;
				self.blobs.states.insert(id.to_string(), BlobState::Sent);
			}
			return Ok(());
		}
		if let Some(dir) = self.blobs.cache.clone() {
			for (id, blob) in &fresh {
				write_aside(&dir, id.as_str(), blob.bytes.as_slice());
			}
		}
		while self.blobs.queries.len() >= MAX_BLOB_QUERIES
			&& self
				.blobs
				.queries
				.front()
				.is_some_and(|query| query.deadline.is_none())
		{
			self.blobs.queries.pop_front();
			// The evicted query's reply is queued if one arrived, and goes with it;
			// otherwise it is still owed and must be discarded when it comes.
			if self.blobs.replies.pop_front().is_none() {
				self.blobs.stale += 1;
			}
		}
		let ids: Vec<Str> = fresh.iter().map(|(id, _)| id.clone()).collect();
		for (id, blob) in fresh {
			self
				.blobs
				.states
				.insert(id.to_string(), BlobState::Asked(blob));
		}
		self.blobs.queries.push_back(BlobQuery {
			ids:      ids.clone(),
			deadline: Some(now.saturating_add(BLOB_REPLY)),
		});
		self.send(writer, Verb::Query, &Query::Blobs { ids })
	}

	/// Pairs each queued reply with the oldest query: an id the reply holds is
	/// held; each other id of that query goes inline (ADR 0041 phase 4).
	fn settle_blob_replies(&mut self, writer: &mut impl io::Write) -> io::Result<()> {
		while let Some(have) = self.blobs.replies.pop_front() {
			let Some(query) = self.blobs.queries.pop_front() else {
				continue;
			};
			for id in &have {
				if let Some(blob) = self.mark_sent(id.as_str()) {
					self.record_blob(id.as_str(), &blob);
				}
			}
			for id in &query.ids {
				if !have.contains(id)
					&& let Err(error) = self.send_asked_inline(writer, id)
				{
					self.withdraw_asked(&query.ids);
					return Err(error);
				}
			}
		}
		Ok(())
	}

	/// Sends inline the ids of each query whose deadline has passed unanswered.
	/// The query stays queued, to pair a late reply (ADR 0041 phase 4).
	fn expire_blob_queries(&mut self, writer: &mut impl io::Write, now: Duration) -> io::Result<()> {
		let mut due = Vec::new();
		for query in &mut self.blobs.queries {
			if query.deadline.is_some_and(|deadline| now >= deadline) {
				query.deadline = None;
				due.extend(query.ids.iter().cloned());
			}
		}
		for id in &due {
			if let Err(error) = self.send_asked_inline(writer, id) {
				self.withdraw_asked(&due);
				return Err(error);
			}
		}
		Ok(())
	}

	/// Moves `id` from asked to sent, returning its bytes; `None` when it was
	/// not asked. The terminal already holds it, so nothing is written.
	fn mark_sent(&mut self, id: &str) -> Option<Blob> {
		let blob = self.asked_blob(id)?;
		self.blobs.states.insert(id.to_owned(), BlobState::Sent);
		Some(blob)
	}

	/// The bytes of `id` while it is asked; `None` when it was not asked.
	fn asked_blob(&self, id: &str) -> Option<Blob> {
		match self.blobs.states.get(id) {
			Some(BlobState::Asked(blob)) => Some(blob.clone()),
			_ => None,
		}
	}

	/// Sends `id` inline when it still waits on a query: the terminal lacked it
	/// or did not answer. It becomes `Sent` only once the write succeeded; a
	/// failed write withdraws it, so a later present asks the terminal again.
	fn send_asked_inline(&mut self, writer: &mut impl io::Write, id: &Str) -> io::Result<()> {
		let Some(blob) = self.asked_blob(id.as_str()) else {
			return Ok(());
		};
		match self.send_blob(writer, id, &blob) {
			Ok(()) => {
				self.blobs.states.insert(id.to_string(), BlobState::Sent);
				Ok(())
			},
			Err(error) => {
				self.withdraw_asked(std::slice::from_ref(id));
				Err(error)
			},
		}
	}

	/// Forgets each asked id in `ids` that a failed write left unsent, so the
	/// next present asks for it again. Ids already `Sent` are kept.
	fn withdraw_asked(&mut self, ids: &[Str]) {
		for id in ids {
			if matches!(self.blobs.states.get(id.as_str()), Some(BlobState::Asked(_))) {
				self.blobs.states.remove(id.as_str());
			}
		}
	}

	/// Writes one blob as verb `b`, chunked as every message is.
	fn send_blob(&mut self, writer: &mut impl io::Write, id: &Str, blob: &Blob) -> io::Result<()> {
		let mut out = BytesMut::new();
		self
			.encoder
			.blob(blob.bytes.as_slice(), Some(blob.mime.as_str()), &mut out);
		self.record_blob(id.as_str(), blob);
		writer.write_all(&out)?;
		writer.flush()
	}

	/// Records a blob with its bytes, the terminal holding it or it being sent,
	/// so that a replay of the recording (`surface-play`) can show the image.
	fn record_blob(&mut self, id: &str, blob: &Blob) {
		if let Some(recorder) = &mut self.recorder {
			let mut body = Vec::new();
			base64::encode(blob.bytes.as_slice()).extend_into(&mut body);
			let _ = recorder.log(
				Direction::Out,
				Verb::Blob.into(),
				&[("id", id), ("mime", blob.mime.as_str())],
				&body,
			);
		}
	}

	fn send_open(&mut self, writer: &mut impl io::Write) -> io::Result<()> {
		let open = Open {
			id:     self.id.clone(),
			mode:   self.mode,
			title:  Some(Str::new_static("omp")),
			role:   (self.mode == Mode::Inline).then_some(Str::new_static("omp.session")),
			adopt:  self.adopting.then_some(true),
			listen: Some(self.listening()),
		};
		self.send(writer, Verb::Open, &open)?;
		self.adopting = false;
		// A new inline or screen surface replaces any screen surface Tern holds,
		// so a cover is mounted again from scratch.
		self.cover.forget();
		Ok(())
	}

	fn send_frame(&mut self, writer: &mut impl io::Write, ops: Vec<Op>) -> io::Result<()> {
		let frame = Frame { sf: self.id.clone(), s: self.next_seq, ops };
		self.next_seq = self.next_seq.saturating_add(1);
		log_frame(&frame);
		self.send(writer, Verb::Frame, &frame)
	}

	fn send_cover_frame(&mut self, writer: &mut impl io::Write, ops: Vec<Op>) -> io::Result<()> {
		let frame = Frame { sf: Str::new_static(COVER_ID), s: self.cover.next_seq, ops };
		self.cover.next_seq = self.cover.next_seq.saturating_add(1);
		log_frame(&frame);
		self.send(writer, Verb::Frame, &frame)
	}

	fn send<T: Serialize>(
		&mut self,
		writer: &mut impl io::Write,
		verb: Verb,
		value: &T,
	) -> io::Result<()> {
		let body = serde_json::to_vec(value).map_err(io::Error::other)?;
		if let Some(recorder) = &mut self.recorder {
			let _ = recorder.log(Direction::Out, verb.into(), &[], &body);
		}
		let mut out = BytesMut::new();
		self.encoder.message(verb, &[], &body, &mut out);
		writer.write_all(&out)?;
		writer.flush()
	}

	fn record_incoming(&mut self, incoming: &Incoming) {
		match incoming {
			Incoming::Reply(reply) => self.record_reply(reply),
			Incoming::Event(event) => self.record(Direction::In, "e", event),
		}
	}

	fn record_reply(&mut self, reply: &Reply) {
		self.record(Direction::In, "r", reply);
	}

	fn record<T: Serialize>(&mut self, direction: Direction, verb: &str, value: &T) {
		let Some(recorder) = &mut self.recorder else {
			return;
		};
		if let Ok(body) = serde_json::to_vec(value) {
			let _ = recorder.log(direction, verb, &[], &body);
		}
	}

	fn blocks(
		&mut self,
		blocks: &[RenderedBlock],
		ops: &mut Vec<Op>,
		now: Duration,
		pacing: TspStreamPacing,
	) {
		let mut retained = VecDeque::new();
		for block in blocks {
			retained.push_back(block.view.key);
			let id = block_id(block.view.key);
			let (node, text_id) = node_for(block, &self.hello);
			let prior = self.blocks.get(&block.view.key).cloned();
			match prior {
				None => {
					if is_stream(block) && pacing == TspStreamPacing::Paced && self.last_paced.is_none()
					{
						self.last_paced = Some(now);
					}
					ops.push(add_node(node, MAIN_ID));
					self.blocks.insert(block.view.key, BlockState {
						id: id.clone(),
						text_id,
						text: block.view.text.clone(),
						finalized: block.view.finalized,
					});
					if block.view.finalized {
						ops.push(Op::Settle(id));
					}
				},
				Some(mut prior) => {
					let stream = is_stream(block);
					let grew = stream && block.view.text.starts_with(prior.text.as_str());
					let pacing_due = pacing != TspStreamPacing::Paced
						|| block.view.finalized
						|| self
							.last_paced
							.is_none_or(|last| now >= last.saturating_add(REVEAL_HORIZON));
					if grew && block.view.text.len() > prior.text.len() && pacing_due {
						ops.push(Op::Text {
							id:   prior.text_id.clone(),
							mode: TextMode::Append,
							text: Str::new(&block.view.text.as_str()[prior.text.len()..]),
						});
						prior.text.clone_from(&block.view.text);
						if pacing == TspStreamPacing::Paced {
							self.last_paced = Some(now);
						}
					} else if !grew && prior.text != block.view.text {
						ops.push(Op::Set {
							id:    prior.text_id.clone(),
							props: text_props(block.view.text.clone()),
						});
						prior.text.clone_from(&block.view.text);
					}
					if block.view.finalized && !prior.finalized {
						if prior.text != block.view.text {
							ops.push(Op::Text {
								id:   prior.text_id.clone(),
								mode: TextMode::Append,
								text: Str::new(&block.view.text.as_str()[prior.text.len()..]),
							});
							prior.text.clone_from(&block.view.text);
						}
						ops.push(Op::Settle(prior.id.clone()));
						prior.finalized = true;
					}
					self.blocks.insert(block.view.key, prior);
				},
			}
		}
		let stale = self
			.blocks
			.keys()
			.filter(|key| !retained.contains(key))
			.copied()
			.collect::<Vec<_>>();
		for key in stale {
			if let Some(block) = self.blocks.remove(&key) {
				ops.push(Op::Del(block.id));
			}
		}
	}

	fn composer(&mut self, text: &str, cursor_utf16: u32, ops: &mut Vec<Op>) {
		let id = Str::new_static(COMPOSER_ID);
		if !self.composer_mounted {
			let mut props = text_props(Str::new(text));
			props.insert("placeholder".into(), Value::String(PLACEHOLDER.into()));
			props.insert("cursor".into(), Value::from(cursor_utf16));
			if self.sendable {
				props.insert("sendable".into(), Value::Bool(true));
			}
			ops.push(add(COMPOSER_ID, DOCK_ID, Kind::Editor, props));
			ops.push(Op::Focus(Some(id)));
			self.composer_mounted = true;
			self.composer = Str::new(text);
			self.composer_cursor = cursor_utf16;
			self.sendable_sent = self.sendable;
			return;
		}
		if self.sendable_sent != self.sendable {
			let mut sendable = Map::new();
			sendable.insert("sendable".into(), Value::Bool(self.sendable));
			ops.push(Op::Set { id: id.clone(), props: sendable });
			self.sendable_sent = self.sendable;
		}
		if self.composer.as_str() != text {
			ops.push(Op::Text { id: id.clone(), mode: TextMode::Replace, text: Str::new(text) });
			self.composer = Str::new(text);
		}
		if self.composer_cursor != cursor_utf16 {
			let mut cursor = Map::new();
			cursor.insert("cursor".into(), Value::from(cursor_utf16));
			ops.push(Op::Set { id, props: cursor });
			self.composer_cursor = cursor_utf16;
		}
	}

	fn status(&mut self, status: &str, ops: &mut Vec<Op>) {
		let glyph = effort::glyph_kind(&self.hello);
		let effort_due = match (&self.effort, &self.status_effort) {
			(Some(level), Some((mounted, kind))) => level != mounted || glyph != *kind,
			(None, None) => false,
			_ => true,
		};
		if self.status_mounted && self.status_text.as_str() == status && !effort_due {
			return;
		}
		let text = Str::new(status);
		let mut node = status_node(text.as_str());
		if let Some(level) = &self.effort {
			node.c.push(effort::effort_seg(level, glyph));
		}
		if self.status_mounted {
			ops.push(Op::Del(Str::new_static(STATUS_ID)));
		}
		ops.push(add_node(node, DOCK_ID));
		self.status_mounted = true;
		self.status_text = text;
		self.status_effort = self.effort.clone().map(|level| (level, glyph));
	}
}

/// Logs one frame at debug level with how many of its added nodes fell back to
/// `rows` (ADR 0041 phase 2): the count is a field computed only when the
/// event is enabled, so a build that does not log pays nothing per frame.
fn log_frame(frame: &Frame) {
	tracing::debug!(
		surface = frame.sf.as_str(),
		seq = frame.s,
		ops = frame.ops.len(),
		rows = rows_added(&frame.ops),
		"tsp frame"
	);
}

/// How many nodes `ops` add as `rows`, the pre-rendered ANSI fallback, anywhere
/// in the added subtrees.
fn rows_added(ops: &[Op]) -> usize {
	fn rows_in(node: &Node) -> usize {
		usize::from(node.k == Kind::Rows) + node.c.iter().map(rows_in).sum::<usize>()
	}
	ops.iter()
		.map(|op| match op {
			Op::Add { node, .. } => rows_in(node),
			_ => 0,
		})
		.sum()
}

/// Whether a block's text grows by append, so deltas ride `text append`.
const fn is_stream(block: &RenderedBlock) -> bool {
	matches!(block.view.kind, BlockKind::Assistant | BlockKind::Thinking)
}

fn status_node(text: &str) -> Node {
	let children = text
		.split('·')
		.enumerate()
		.map(|(index, segment)| Node {
			id: Str::from(format!("{STATUS_ID}-{index}")),
			k:  Kind::Seg,
			p:  text_props(Str::new(segment.trim())),
			c:  Vec::new(),
		})
		.collect();
	Node {
		id: Str::new_static(STATUS_ID),
		k:  Kind::Status,
		p:  text_props(Str::new(text)),
		c:  children,
	}
}

fn block_id(key: u64) -> Str {
	Str::from(format!("b-{key:x}"))
}

fn text_props(text: Str) -> Map<String, Value> {
	let mut props = Map::new();
	props.insert("text".into(), Value::String(text.into()));
	props
}

fn add(id: &str, parent: &str, kind: Kind, props: Map<String, Value>) -> Op {
	Op::Add {
		parent: Str::new(parent),
		before: None,
		node:   Node { id: Str::new(id), k: kind, p: props, c: Vec::new() },
	}
}

fn add_node(node: Node, parent: &str) -> Op {
	Op::Add { parent: Str::new(parent), before: None, node }
}

/// A typed props struct as the props map of a wire [`Node`].
fn typed_props<T: Serialize>(props: &T) -> Map<String, Value> {
	match serde_json::to_value(props) {
		Ok(Value::Object(map)) => map,
		_ => Map::new(),
	}
}

/// The `set` props that turn `sent` into `next`: every prop that changed or
/// appeared, and `null` for every prop that went away.
fn changed_props(sent: &Map<String, Value>, next: &Map<String, Value>) -> Map<String, Value> {
	let mut props = Map::new();
	for (key, value) in next {
		if sent.get(key) != Some(value) {
			props.insert(key.clone(), value.clone());
		}
	}
	for key in sent.keys() {
		if !next.contains_key(key) {
			props.insert(key.clone(), Value::Null);
		}
	}
	props
}

/// The ops that turn `old`, a child of `parent`, into `new`.
fn patch(old: &Node, new: &Node, parent: &str, ops: &mut Vec<Op>) {
	if old.id != new.id || old.k != new.k {
		ops.push(Op::Del(old.id.clone()));
		ops.push(add_node(new.clone(), parent));
		return;
	}
	let changed = changed_props(&old.p, &new.p);
	if !changed.is_empty() {
		ops.push(Op::Set { id: new.id.clone(), props: changed });
	}
	let same_shape = old.c.len() == new.c.len()
		&& old
			.c
			.iter()
			.zip(&new.c)
			.all(|(old, new)| old.id == new.id && old.k == new.k);
	if same_shape {
		for (old_child, new_child) in old.c.iter().zip(&new.c) {
			patch(old_child, new_child, new.id.as_str(), ops);
		}
		return;
	}
	ops.extend(old.c.iter().map(|child| Op::Del(child.id.clone())));
	ops.extend(
		new.c
			.iter()
			.map(|child| add_node(child.clone(), new.id.as_str())),
	);
}

fn node_for(block: &RenderedBlock, hello: &Hello) -> (Node, Str) {
	let id = block_id(block.view.key);
	if let Some(node) = block
		.description
		.as_ref()
		.filter(|node| hello.draws(node.k))
	{
		return (node.clone(), node.id.clone());
	}
	let kind = match block.view.kind {
		BlockKind::User => Kind::Card,
		BlockKind::Assistant if hello.draws(Kind::Md) => Kind::Md,
		BlockKind::Thinking if hello.draws(Kind::Section) => Kind::Section,
		BlockKind::Notice if hello.draws(Kind::Toast) => Kind::Toast,
		BlockKind::Tool if hello.draws(Kind::Tool) => Kind::Tool,
		BlockKind::Tool if hello.draws(Kind::Card) => Kind::Card,
		_ => Kind::Rows,
	};
	match kind {
		Kind::Md | Kind::Toast => (
			Node { id: id.clone(), k: kind, p: text_props(block.view.text.clone()), c: Vec::new() },
			id,
		),
		Kind::Rows => {
			let mut props = text_props(block.view.text.clone());
			props.insert(
				"lines".into(),
				Value::Array(
					block
						.view
						.text
						.lines()
						.map(|l| Value::String(l.to_string()))
						.collect(),
				),
			);
			(Node { id: id.clone(), k: kind, p: props, c: Vec::new() }, id)
		},
		Kind::Card | Kind::Section | Kind::Tool => {
			let child_id = Str::from(format!("{id}-text"));
			(
				Node {
					id,
					k: kind,
					p: Map::new(),
					c: vec![Node {
						id: child_id.clone(),
						k:  if matches!(block.view.kind, BlockKind::Assistant | BlockKind::Thinking) {
							Kind::Md
						} else {
							Kind::Text
						},
						p:  text_props(block.view.text.clone()),
						c:  Vec::new(),
					}],
				},
				child_id,
			)
		},
		_ => unreachable!("phase-one node mapping is closed"),
	}
}

/// Whether print mode may present its response as a `flow` surface: stdout is a
/// terminal, Tern is the terminal program, and no multiplexer swallows APC (ADR
/// 0041 phase 4). `OMP_TSP=0` turns TSP off.
pub fn print_flow_wanted(
	stdout_is_terminal: bool,
	term_program: Option<&str>,
	inside_multiplexer: bool,
	var: impl Fn(&str) -> Option<String>,
) -> bool {
	stdout_is_terminal
		&& term_program.is_some_and(|program| program.eq_ignore_ascii_case("tern"))
		&& omp_tui::tsp::probe_wanted(inside_multiplexer, var)
}

/// Why [`present_print_flow`] did not show its text as a flow. The text is
/// never lost: the caller prints it plainly unless the flow already showed it.
#[derive(Debug)]
pub enum PrintFlowError {
	/// The text frame was not known to reach the terminal whole and flushed, so
	/// the caller prints the text plainly. Showing it twice is acceptable;
	/// losing it is not.
	NotShown(io::Error),
	/// The text frame reached the terminal whole and was flushed; only closing
	/// the surface failed. The text is on the terminal, so the caller must not
	/// print it again.
	Shown(io::Error),
}

/// Presents `text` as one settled block of a `flow` surface and closes it with
/// `keep`, so it stays in the terminal's scrollback. A terminal without the
/// `flow` feature is refused with [`io::ErrorKind::Unsupported`] before
/// anything is written. Any other failure before the text frame was written and
/// flushed is [`PrintFlowError::NotShown`], after the surface is closed
/// (discarded) when the terminal still takes that.
pub fn present_print_flow(
	writer: &mut impl io::Write,
	hello: Hello,
	text: &str,
) -> Result<(), PrintFlowError> {
	let mut surface = Surface::new(hello, Mode::Flow, false);
	let frames_before = surface.next_seq;
	let presented = surface.present(
		writer,
		&[print_block(text)],
		"",
		0,
		"",
		Duration::ZERO,
		TspStreamPacing::Raw,
	);
	// `send_frame` advances `next_seq` before it writes, so only an `Ok` from
	// `present` together with the advance means the frame was written and flushed
	// whole. An error never shows the text: its frame may be incomplete.
	match presented {
		Ok(()) if surface.next_seq != frames_before => {
			surface.close(writer, true).map_err(PrintFlowError::Shown)
		},
		Ok(()) => {
			let _ = surface.close(writer, false);
			Err(PrintFlowError::NotShown(io::Error::other("the flow frame was not sent")))
		},
		Err(error) => {
			let _ = surface.close(writer, false);
			Err(PrintFlowError::NotShown(error))
		},
	}
}

/// The response as one finalized assistant block: print mode has no transcript
/// to project.
fn print_block(text: &str) -> RenderedBlock {
	RenderedBlock {
		view:        BlockView {
			key:       1,
			kind:      BlockKind::Assistant,
			text:      Str::new(text),
			mode:      omp_tui::slots::Mode::AppendOnly,
			finalized: true,
		},
		component:   TextLeaf::new().text(text).into_component(),
		description: None,
		stream:      None,
		forms:       None,
	}
}

#[cfg(test)]
mod tests {
	use std::{fmt, sync::Arc};

	use omp_tui::{
		IntoComponent as _,
		components::TextLeaf,
		slots::Mode,
		tsp::{
			doc::{Closed, Document},
			frame::split,
			wire::Mode as SurfaceMode,
		},
	};
	use parking_lot::Mutex;
	use tracing::{
		Subscriber,
		field::{Field, Visit},
	};
	use tracing_subscriber::{
		layer::{Context, Layer, SubscriberExt as _},
		registry,
	};

	use super::*;
	use crate::project::BlockView;

	fn make_block(key: u64, kind: BlockKind, text: &str, finalized: bool) -> RenderedBlock {
		RenderedBlock {
			view:        BlockView {
				key,
				kind,
				text: Str::new(text),
				mode: Mode::AppendOnly,
				finalized,
			},
			component:   TextLeaf::new().text(text).into_component(),
			description: None,
			stream:      Some(Str::new(text)),
			forms:       None,
		}
	}

	fn apply_output_to_doc(doc: &mut Document, output: &[u8]) {
		let mut rest = output;
		while let Some(start) = rest.windows(2).position(|w| w == b"\x1b_") {
			let after = &rest[start + 2..];
			let end = after
				.windows(2)
				.position(|w| w == b"\x1b\\")
				.expect("terminated message");
			let payload = &after[..end];
			if let Some(raw) = split(payload)
				&& raw.verb == "f"
			{
				let frame: Frame = serde_json::from_slice(raw.body).expect("valid frame JSON");
				let rejected = doc.apply(&frame);
				assert!(rejected.is_empty(), "frame had rejected ops: {rejected:?}");
			}
			rest = &after[end + 2..];
		}
	}

	#[test]
	fn optimistic_surface_emits_valid_regions_and_document_applies() {
		let mut surface = Surface::optimistic(false);
		let mut out = Vec::new();
		let mut doc = Document::new(SURFACE_ID);

		let blocks = [make_block(1, BlockKind::User, "Hello assistant", true)];
		surface
			.present(
				&mut out,
				&blocks,
				"my draft",
				8,
				"model-v1",
				Duration::ZERO,
				TspStreamPacing::Raw,
			)
			.expect("present succeeds");

		apply_output_to_doc(&mut doc, &out);
		assert!(doc.contains(MAIN_ID));
		assert!(doc.contains(DOCK_ID));
		assert!(doc.contains(LAYER_ID));
		assert!(doc.contains(COMPOSER_ID));
		assert_eq!(doc.focus(), Some(COMPOSER_ID));
		assert!(doc.contains(&block_id(1)));
		assert!(doc.is_settled(&block_id(1)));
	}

	#[test]
	fn streaming_assistant_uses_text_append_and_settles() {
		let mut surface = Surface::optimistic(false);
		let mut doc = Document::new(SURFACE_ID);

		// Frame 1: streaming delta 1
		let mut out1 = Vec::new();
		let blocks1 = [make_block(2, BlockKind::Assistant, "The answer is", false)];
		surface
			.present(&mut out1, &blocks1, "", 0, "status", Duration::ZERO, TspStreamPacing::Raw)
			.unwrap();
		apply_output_to_doc(&mut doc, &out1);
		assert!(!doc.is_settled(&block_id(2)));

		// Frame 2: streaming delta 2
		let mut out2 = Vec::new();
		let blocks2 = [make_block(2, BlockKind::Assistant, "The answer is 42.", false)];
		surface
			.present(
				&mut out2,
				&blocks2,
				"",
				0,
				"status",
				Duration::from_millis(50),
				TspStreamPacing::Raw,
			)
			.unwrap();
		apply_output_to_doc(&mut doc, &out2);
		assert!(!doc.is_settled(&block_id(2)));
		// Acknowledge frame 1 to grant credit for frame 3
		surface.incoming(Incoming::Event(Event::Ack { sf: Str::new(SURFACE_ID), s: 1 }));

		// Frame 3: finalized
		let mut out3 = Vec::new();
		let blocks3 = [make_block(2, BlockKind::Assistant, "The answer is 42.", true)];
		surface
			.present(
				&mut out3,
				&blocks3,
				"",
				0,
				"status",
				Duration::from_millis(100),
				TspStreamPacing::Raw,
			)
			.unwrap();
		apply_output_to_doc(&mut doc, &out3);
		assert!(doc.is_settled(&block_id(2)));
	}

	#[test]
	fn flow_control_credit_limit_and_ack_unblocking() {
		let mut surface = Surface::optimistic(false);
		let mut out = Vec::new();

		// Frame 1
		let blocks = [make_block(1, BlockKind::Assistant, "chunk 1", false)];
		surface
			.present(&mut out, &blocks, "", 0, "", Duration::ZERO, TspStreamPacing::Raw)
			.unwrap();
		assert!(!out.is_empty());
		out.clear();

		// Frame 2
		let blocks = [make_block(1, BlockKind::Assistant, "chunk 1 and 2", false)];
		surface
			.present(&mut out, &blocks, "", 0, "", Duration::from_millis(10), TspStreamPacing::Raw)
			.unwrap();
		assert!(!out.is_empty());
		out.clear();

		// Frame 3 should be blocked because credits = 2 and unacknowledged = 2
		let blocks = [make_block(1, BlockKind::Assistant, "chunk 1 and 2 and 3", false)];
		surface
			.present(&mut out, &blocks, "", 0, "", Duration::from_millis(20), TspStreamPacing::Raw)
			.unwrap();
		assert!(out.is_empty(), "frame 3 must be blocked by credit limit");
		assert!(surface.dirty());

		// Acknowledge frame 1
		surface.incoming(Incoming::Event(Event::Ack { sf: Str::new(SURFACE_ID), s: 1 }));

		// Now frame 3 can be sent
		surface
			.present(&mut out, &blocks, "", 0, "", Duration::from_millis(30), TspStreamPacing::Raw)
			.unwrap();
		assert!(!out.is_empty(), "frame 3 must be sent after ack 1");
	}

	#[test]
	fn overlay_suspends_and_resumes() {
		let mut surface = Surface::optimistic(false);
		let mut out = Vec::new();
		let mut doc = Document::new(SURFACE_ID);

		let blocks = [make_block(1, BlockKind::User, "hi", true)];
		surface
			.present(&mut out, &blocks, "", 0, "", Duration::ZERO, TspStreamPacing::Raw)
			.unwrap();
		apply_output_to_doc(&mut doc, &out);
		assert!(!doc.suspended());

		out.clear();
		surface.suspend(&mut out).unwrap();
		apply_output_to_doc(&mut doc, &out);
		assert!(doc.suspended());

		out.clear();
		surface.resume(&mut out).unwrap();
		apply_output_to_doc(&mut doc, &out);
		assert!(!doc.suspended());
	}

	#[test]
	fn close_with_keep_and_adopt() {
		let mut surface = Surface::optimistic(false);
		let mut out = Vec::new();
		let mut doc = Document::new(SURFACE_ID);

		let blocks = [make_block(1, BlockKind::User, "historical user", true)];
		surface
			.present(&mut out, &blocks, "draft", 5, "ok", Duration::ZERO, TspStreamPacing::Raw)
			.unwrap();
		apply_output_to_doc(&mut doc, &out);

		// Close with keep: true
		out.clear();
		surface.close(&mut out, true).unwrap();
		doc.close(true);
		assert!(doc.contains(MAIN_ID));
		assert!(!doc.contains(DOCK_ID));

		// Adopt in next epoch
		surface.reenter(true);
		out.clear();
		let new_blocks = [
			make_block(1, BlockKind::User, "historical user", true),
			make_block(2, BlockKind::Assistant, "new reply", true),
		];
		surface
			.present(&mut out, &new_blocks, "draft 2", 7, "ok", Duration::ZERO, TspStreamPacing::Raw)
			.unwrap();
		apply_output_to_doc(&mut doc, &out);
		assert!(doc.contains(MAIN_ID));
		assert!(doc.contains(DOCK_ID));
		assert!(doc.contains(&block_id(1)));
		assert!(doc.contains(&block_id(2)));
	}

	#[test]
	fn stream_pacing_holds_deltas_until_horizon() {
		let mut surface = Surface::optimistic(false);
		let mut out = Vec::new();

		let blocks1 = [make_block(1, BlockKind::Assistant, "A", false)];
		surface
			.present(&mut out, &blocks1, "", 0, "", Duration::from_millis(100), TspStreamPacing::Paced)
			.unwrap();
		assert!(!out.is_empty(), "initial block must be added");
		out.clear();

		// Delta arrived too quickly before REVEAL_HORIZON
		let blocks2 = [make_block(1, BlockKind::Assistant, "AB", false)];
		surface
			.present(&mut out, &blocks2, "", 0, "", Duration::from_millis(150), TspStreamPacing::Paced)
			.unwrap();
		assert!(out.is_empty(), "delta must be held under paced mode before horizon");

		// Delta released once REVEAL_HORIZON passes
		surface
			.present(
				&mut out,
				&blocks2,
				"",
				0,
				"",
				Duration::from_millis(100) + REVEAL_HORIZON,
				TspStreamPacing::Paced,
			)
			.unwrap();
		assert!(!out.is_empty(), "delta must be emitted after horizon");
	}

	#[test]
	fn tool_kind_fallback_to_card_when_tool_absent() {
		let hello_without_tool = Hello {
			v:             1,
			term:          Str::new_static("tern"),
			ver:           None,
			kinds:         vec![
				Str::new_static("col"),
				Str::new_static("card"),
				Str::new_static("md"),
			],
			features:      Vec::new(),
			apc:           None,
			credits:       None,
			cols:          None,
			cell:          None,
			dark:          None,
			reduce_motion: None,
			hour12:        None,
		};
		assert!(!hello_without_tool.draws(Kind::Tool));

		let block = make_block(5, BlockKind::Tool, "bash exit 0", true);
		let (node, _) = node_for(&block, &hello_without_tool);
		assert_eq!(node.k, Kind::Card, "tool must fall back to card when tool kind is missing");
	}

	#[test]
	fn mutation_detects_unsettled_blocks() {
		let mut doc = Document::new(SURFACE_ID);
		let frame = Frame {
			sf:  Str::new_static(SURFACE_ID),
			s:   1,
			ops: vec![
				add(MAIN_ID, SURFACE_ID, Kind::Col, Map::new()),
				add_node(
					Node { id: Str::new_static("b-1"), k: Kind::Card, p: Map::new(), c: vec![] },
					MAIN_ID,
				),
				// Intentionally omitted Op::Settle("b-1")
			],
		};
		doc.apply(&frame);
		assert!(!doc.is_settled("b-1"), "omitted settle must leave block unsettled");
	}
	#[test]
	fn element_builder_is_typed_and_surface_scoped() {
		let mut props = Map::new();
		props.insert("text".into(), Value::String(Str::new_static("Approve").into()));
		let node = element_node(Str::new_static("approve"), ElementTag::Button, props, Vec::new());
		assert_eq!(node.k, Kind::El);
		assert_eq!(node.p.get("tag"), Some(&Value::String("button".into())));
	}

	/// Bytes standing in for a PNG: the presenter needs only a content address
	/// for them.
	const PNG: &[u8] = b"\x89PNG presenter test bytes";

	/// A block whose description is a card holding one `image` node for `id`.
	fn image_block(key: u64, id: &str) -> RenderedBlock {
		let mut props = Map::new();
		props.insert("blob".into(), Value::String(id.into()));
		props.insert("mime".into(), Value::String("image/png".into()));
		let image = Node { id: Str::new_static("image"), k: Kind::Image, p: props, c: Vec::new() };
		let card = Node { id: block_id(key), k: Kind::Card, p: Map::new(), c: vec![image] };
		RenderedBlock {
			view:        BlockView {
				key,
				kind: BlockKind::Tool,
				text: Str::new("read logo.png"),
				mode: Mode::AppendOnly,
				finalized: true,
			},
			component:   TextLeaf::new().text("read logo.png").into_component(),
			description: Some(card),
			stream:      None,
			forms:       None,
		}
	}

	fn image_surface(features: &[&'static str], source: BlobSource) -> Surface {
		let mut surface = Surface::new(hello(features), SurfaceMode::Inline, false);
		surface.set_blob_source(source);
		surface
	}

	fn present_blocks(
		surface: &mut Surface,
		out: &mut Vec<u8>,
		blocks: &[RenderedBlock],
		now: Duration,
	) {
		surface
			.present(out, blocks, "", 0, "", now, TspStreamPacing::Raw)
			.expect("present");
	}

	fn source_of(bytes: &'static [u8]) -> BlobSource {
		Arc::new(move |_: &str| Some(bytes.to_vec()))
	}

	fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
		haystack
			.windows(needle.len())
			.position(|window| window == needle)
	}

	#[test]
	fn without_the_blobs_feature_an_image_goes_inline_once_before_the_frame_naming_it() {
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let mut surface = image_surface(&[], source_of(PNG));
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::ZERO);
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::ZERO);
		let blob = position(&out, b"\x1b_tsp;b;").expect("the bytes");
		let frame = position(&out, b"\x1b_tsp;f;").expect("the frame");
		assert!(blob < frame, "the bytes arrive before the frame that names them");
		let mut tern = Tern::default();
		tern.read(&out);
		assert_eq!(tern.blobs, [(id.to_owned(), "image/png".to_owned())], "sent once");
		assert!(tern.queries.is_empty(), "no blobs query without the feature");
	}

	#[test]
	fn with_the_blobs_feature_the_terminal_is_asked_first_and_an_id_it_lacks_goes_inline() {
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let mut surface = image_surface(&["blobs"], source_of(PNG));
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::ZERO);
		let mut tern = Tern::default();
		tern.read(&out);
		assert_eq!(tern.queries, [vec![id.to_owned()]], "the terminal is asked first");
		assert!(tern.blobs.is_empty(), "no bytes move before the reply");
		surface.incoming(Incoming::Reply(Reply::Blobs { have: Vec::new() }));
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::from_secs(1));
		tern.read(&out);
		assert_eq!(
			tern.blobs,
			[(id.to_owned(), "image/png".to_owned())],
			"the id it lacks goes inline"
		);
	}

	#[test]
	fn an_id_the_terminal_holds_is_never_sent_on_this_connection() {
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let mut surface = image_surface(&["blobs"], source_of(PNG));
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::ZERO);
		surface.incoming(Incoming::Reply(Reply::Blobs { have: vec![Str::new(id)] }));
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::from_secs(1));
		assert!(position(&out, b"\x1b_tsp;b;").is_none(), "the terminal already holds it");
	}

	#[test]
	fn a_query_unanswered_for_three_seconds_sends_its_blob_inline() {
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let mut surface = image_surface(&["blobs"], source_of(PNG));
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::ZERO);
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::from_secs(2));
		assert!(position(&out, b"\x1b_tsp;b;").is_none(), "still inside the reply window");
		assert_eq!(
			surface.next_wake(TspStreamPacing::Raw),
			Some(Duration::from_secs(3)),
			"the deadline is a wake"
		);
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::from_secs(3));
		assert!(position(&out, b"\x1b_tsp;b;").is_some(), "unanswered, the bytes go inline");
	}

	#[test]
	fn a_new_terminal_epoch_asks_again() {
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let mut surface = image_surface(&["blobs"], source_of(PNG));
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::ZERO);
		surface.incoming(Incoming::Reply(Reply::Blobs { have: vec![Str::new(id)] }));
		surface.reenter(false);
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::ZERO);
		let mut tern = Tern::default();
		tern.read(&out);
		assert_eq!(
			tern.queries,
			[vec![id.to_owned()], vec![id.to_owned()]],
			"the new epoch asks again"
		);
	}

	/// A terminal connection whose writes fail while `fail` is set, as a dropped
	/// one does.
	#[derive(Default)]
	struct Flaky {
		fail: bool,
		out:  Vec<u8>,
	}

	impl io::Write for Flaky {
		fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
			if self.fail {
				return Err(io::ErrorKind::BrokenPipe.into());
			}
			self.out.extend_from_slice(buf);
			Ok(buf.len())
		}

		fn flush(&mut self) -> io::Result<()> {
			Ok(())
		}
	}

	fn present_with(
		surface: &mut Surface,
		writer: &mut Flaky,
		blocks: &[RenderedBlock],
		now: Duration,
	) -> io::Result<()> {
		// The terminal acknowledges each frame, so the credit window never holds a
		// present back.
		let seq = surface.next_seq.saturating_sub(1);
		surface.incoming(Incoming::Event(Event::Ack { sf: surface.id.clone(), s: seq }));
		surface.present(writer, blocks, "", 0, "", now, TspStreamPacing::Raw)
	}

	#[test]
	fn an_inline_blob_whose_write_failed_is_sent_by_the_next_present() {
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let mut surface = image_surface(&[], source_of(PNG));
		let mut writer = Flaky::default();
		present_with(&mut surface, &mut writer, &[], Duration::ZERO).expect("open");
		writer.fail = true;
		let failed = present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::ZERO);
		assert!(failed.is_err(), "the write fails");
		writer.fail = false;
		present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::ZERO)
			.expect("present");
		assert!(position(&writer.out, b"\x1b_tsp;b;").is_some(), "the failed blob is sent again");
	}

	#[test]
	fn an_asked_blob_whose_inline_write_failed_is_asked_again_then_sent() {
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let mut surface = image_surface(&["blobs"], source_of(PNG));
		let mut writer = Flaky::default();
		present_with(&mut surface, &mut writer, &[], Duration::ZERO).expect("open");
		present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::ZERO)
			.expect("query");
		surface.incoming(Incoming::Reply(Reply::Blobs { have: Vec::new() }));
		writer.fail = true;
		let failed =
			present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::from_secs(1));
		assert!(failed.is_err(), "the inline write fails");
		writer.fail = false;
		present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::from_secs(1))
			.expect("the id is asked again");
		surface.incoming(Incoming::Reply(Reply::Blobs { have: Vec::new() }));
		present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::from_secs(1))
			.expect("present");
		assert!(position(&writer.out, b"\x1b_tsp;b;").is_some(), "the retry is answered and sent");
	}

	#[test]
	fn a_reply_from_before_a_new_epoch_does_not_settle_a_query_asked_after_it() {
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let mut surface = image_surface(&["blobs"], source_of(PNG));
		let mut writer = Flaky::default();
		present_with(&mut surface, &mut writer, &[], Duration::ZERO).expect("open");
		present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::ZERO)
			.expect("query");
		surface.reenter(false);
		present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::ZERO)
			.expect("the new epoch asks again");
		surface.incoming(Incoming::Reply(Reply::Blobs { have: vec![Str::new(id)] }));
		surface.incoming(Incoming::Reply(Reply::Blobs { have: Vec::new() }));
		present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::from_secs(1))
			.expect("present");
		assert!(
			position(&writer.out, b"\x1b_tsp;b;").is_some(),
			"the new reply decides: the blob is sent"
		);
	}

	#[test]
	fn replies_owed_across_two_resets_do_not_settle_a_query_of_the_third_epoch() {
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let mut surface = image_surface(&["blobs"], source_of(PNG));
		let mut writer = Flaky::default();
		present_with(&mut surface, &mut writer, &[], Duration::ZERO).expect("open");
		present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::ZERO)
			.expect("the first epoch asks");
		// Tern drops the surface, then the program re-enters it, before the first
		// epoch's reply arrives: two resets in a row, with no query between them.
		surface.incoming(Incoming::Event(Event::Gone {
			sf:  None,
			ids: vec![Str::new_static(SURFACE_ID)],
		}));
		surface.reenter(false);
		present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::ZERO)
			.expect("the third epoch asks again");
		// The first epoch's reply claims the terminal holds the blob. It settles
		// nothing; the third epoch's own reply says it lacks the blob.
		surface.incoming(Incoming::Reply(Reply::Blobs { have: vec![Str::new(id)] }));
		surface.incoming(Incoming::Reply(Reply::Blobs { have: Vec::new() }));
		present_with(&mut surface, &mut writer, &[image_block(1, id)], Duration::from_secs(1))
			.expect("present");
		assert!(
			position(&writer.out, b"\x1b_tsp;b;").is_some(),
			"the third epoch's own reply decides: the blob is sent"
		);
	}

	#[test]
	fn evicting_an_expired_query_discards_the_reply_it_is_owed() {
		let blobs: Vec<(String, Vec<u8>)> = (0..17)
			.map(|index| {
				let bytes = format!("picture {index}").into_bytes();
				(Hash32::sum(&bytes).to_hex().as_str().to_owned(), bytes)
			})
			.collect();
		let ids: Vec<String> = blobs.iter().map(|(id, _)| id.clone()).collect();
		let table = blobs.clone();
		let source: BlobSource = Arc::new(move |id: &str| {
			table
				.iter()
				.find(|(digest, _)| digest == id)
				.map(|(_, bytes)| bytes.clone())
		});
		let mut surface = image_surface(&["blobs"], source);
		let mut writer = Flaky::default();
		present_with(&mut surface, &mut writer, &[], Duration::ZERO).expect("open");
		for (index, id) in ids.iter().enumerate() {
			let now = Duration::from_secs(4 * index as u64);
			present_with(&mut surface, &mut writer, &[image_block(index as u64 + 1, id)], now)
				.expect("present");
		}
		// Seventeen queries were asked; the first one expired and was evicted, so its
		// reply arrives first and must be discarded, leaving the last query its own.
		let owed = writer.out.len();
		for _ in 0..16 {
			surface.incoming(Incoming::Reply(Reply::Blobs { have: Vec::new() }));
		}
		surface.incoming(Incoming::Reply(Reply::Blobs { have: vec![Str::new(ids[16].as_str())] }));
		present_with(&mut surface, &mut writer, &[], Duration::from_secs(64)).expect("settle");
		assert!(
			position(&writer.out[owed..], b"\x1b_tsp;b;").is_none(),
			"the last query's reply holds its blob: nothing is sent inline"
		);
	}

	#[test]
	fn bytes_that_do_not_hash_to_their_id_are_never_asked_for_or_sent() {
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let mut surface = image_surface(&["blobs"], source_of(b"other bytes"));
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::ZERO);
		let mut tern = Tern::default();
		tern.read(&out);
		assert!(tern.queries.is_empty() && tern.blobs.is_empty(), "a mismatch is not a blob");
	}

	#[test]
	fn tern_blob_dir_is_written_aside_then_asked_and_an_existing_file_is_never_rewritten() {
		let scratch = tempfile::tempdir().expect("scratch");
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let target = scratch.path().join(id);
		let mut surface = image_surface(&["blobs"], source_of(PNG));
		surface.set_blob_cache(Some(scratch.path().to_path_buf()));
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::ZERO);
		assert_eq!(fs::read(&target).expect("written aside"), PNG);
		let mut tern = Tern::default();
		tern.read(&out);
		assert_eq!(
			tern.queries,
			[vec![id.to_owned()]],
			"the terminal is asked about the file it can now find"
		);
		assert!(tern.blobs.is_empty(), "the bytes never cross the pty");
		fs::write(&target, b"kept").expect("overwrite fixture");
		let mut again = image_surface(&["blobs"], source_of(PNG));
		again.set_blob_cache(Some(scratch.path().to_path_buf()));
		let mut out = Vec::new();
		present_blocks(&mut again, &mut out, &[image_block(1, id)], Duration::ZERO);
		assert_eq!(
			fs::read(&target).expect("still there"),
			b"kept",
			"an existing file is not rewritten"
		);
	}

	#[test]
	fn a_blob_dir_that_is_missing_is_never_created() {
		let scratch = tempfile::tempdir().expect("scratch");
		let missing = scratch.path().join("not-yet");
		let digest = Hash32::sum(PNG).to_hex();
		let id = digest.as_str();
		let mut surface = image_surface(&["blobs"], source_of(PNG));
		surface.set_blob_cache(Some(missing.clone()));
		let mut out = Vec::new();
		present_blocks(&mut surface, &mut out, &[image_block(1, id)], Duration::ZERO);
		assert!(!missing.exists(), "only Tern creates the cache directory");
		let mut tern = Tern::default();
		tern.read(&out);
		assert_eq!(tern.queries, [vec![id.to_owned()]]);
	}

	#[test]
	fn only_a_sha256_content_address_names_a_file_in_the_blob_cache() {
		let digest = Hash32::sum(PNG).to_hex();
		assert!(is_content_address(digest.as_str()));
		assert!(!is_content_address("../escape"));
		assert!(!is_content_address(&digest.as_str().to_uppercase()));
	}

	#[test]
	fn print_flow_is_wanted_only_in_tern_on_a_terminal_outside_a_multiplexer() {
		assert!(print_flow_wanted(true, Some("tern"), false, |_| None));
		assert!(print_flow_wanted(true, Some("Tern"), false, |_| None));
		assert!(!print_flow_wanted(false, Some("tern"), false, |_| None), "a captured stdout");
		assert!(!print_flow_wanted(true, Some("iTerm.app"), false, |_| None));
		assert!(!print_flow_wanted(true, None, false, |_| None));
		assert!(!print_flow_wanted(true, Some("tern"), true, |_| None), "a multiplexer swallows APC");
		assert!(!print_flow_wanted(true, Some("tern"), false, |name| {
			(name == "OMP_TSP").then(|| "0".to_owned())
		}));
	}

	#[test]
	fn print_flow_presents_the_response_as_one_settled_block_and_keeps_it() {
		let mut out = Vec::new();
		present_print_flow(&mut out, hello(&["flow"]), "hello from print mode").expect("flow");
		let mut tern = Tern::default();
		tern.read(&out);
		let [open] = tern.opens.as_slice() else {
			panic!("one surface opens: {:?}", tern.opens);
		};
		assert_eq!(open.mode, SurfaceMode::Flow);
		assert_eq!(open.listen, Some(false));
		assert_eq!(tern.closes[0].1, Closed::Kept);
		let kept = &tern.kept[0];
		assert!(kept.contains(MAIN_ID) && kept.contains(&block_id(1)));
		assert!(kept.is_settled(&block_id(1)));
	}

	#[test]
	fn print_flow_without_the_flow_feature_writes_nothing() {
		let mut out = Vec::new();
		let error = present_print_flow(&mut out, hello(&[]), "unseen").unwrap_err();
		match error {
			PrintFlowError::NotShown(error) => assert_eq!(error.kind(), io::ErrorKind::Unsupported),
			PrintFlowError::Shown(error) => panic!("nothing was written, yet: {error}"),
		}
		assert!(out.is_empty(), "nothing is written for a feature the terminal lacks");
	}

	#[test]
	fn a_flow_whose_close_fails_after_its_text_frame_is_shown() {
		struct FailAtClose {
			out: Vec<u8>,
		}
		impl io::Write for FailAtClose {
			fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
				if buf.starts_with(b"\x1b_tsp;x;") {
					return Err(io::ErrorKind::BrokenPipe.into());
				}
				self.out.extend_from_slice(buf);
				Ok(buf.len())
			}

			fn flush(&mut self) -> io::Result<()> {
				Ok(())
			}
		}
		let mut writer = FailAtClose { out: Vec::new() };
		let error = present_print_flow(&mut writer, hello(&["flow"]), "response").unwrap_err();
		assert!(
			matches!(error, PrintFlowError::Shown(_)),
			"the text frame was flushed before the close failed: {error:?}"
		);
		assert!(position(&writer.out, b"\x1b_tsp;o;").is_some(), "the surface was opened");
		assert!(position(&writer.out, b"response").is_some(), "the text frame carries the text");
	}

	#[test]
	fn a_flow_that_fails_before_its_text_frame_completes_is_not_shown() {
		/// Refuses the frame: the open reaches the terminal, the frame does not.
		struct FailAtFrame {
			out: Vec<u8>,
		}
		impl io::Write for FailAtFrame {
			fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
				if buf.starts_with(b"\x1b_tsp;f;") {
					return Err(io::ErrorKind::BrokenPipe.into());
				}
				self.out.extend_from_slice(buf);
				Ok(buf.len())
			}

			fn flush(&mut self) -> io::Result<()> {
				Ok(())
			}
		}
		let mut writer = FailAtFrame { out: Vec::new() };
		let error = present_print_flow(&mut writer, hello(&["flow"]), "response").unwrap_err();
		assert!(
			matches!(error, PrintFlowError::NotShown(_)),
			"the text frame never completed: {error:?}"
		);
		assert!(position(&writer.out, b"\x1b_tsp;o;").is_some(), "the surface was opened");
		assert!(position(&writer.out, b"response").is_none(), "no text reached the terminal");
		assert!(position(&writer.out, b"\x1b_tsp;x;").is_some(), "the surface was abandoned");
	}

	#[test]
	fn a_flow_whose_text_frame_does_not_flush_is_not_shown() {
		/// Accepts every write, but the flush of the text frame fails.
		#[derive(Default)]
		struct FlushFailsOnFrame {
			out:  Vec<u8>,
			last: Vec<u8>,
		}
		impl io::Write for FlushFailsOnFrame {
			fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
				self.out.extend_from_slice(buf);
				self.last = buf.to_vec();
				Ok(buf.len())
			}

			fn flush(&mut self) -> io::Result<()> {
				if self.last.starts_with(b"\x1b_tsp;f;") {
					return Err(io::ErrorKind::BrokenPipe.into());
				}
				Ok(())
			}
		}
		let mut writer = FlushFailsOnFrame::default();
		let error = present_print_flow(&mut writer, hello(&["flow"]), "response").unwrap_err();
		assert!(
			matches!(error, PrintFlowError::NotShown(_)),
			"the text frame was not flushed: {error:?}"
		);
		assert!(position(&writer.out, b"\x1b_tsp;x;").is_some(), "the surface was abandoned");
	}

	#[test]
	fn stylesheet_requires_feature_and_rejects_invalid_names() {
		let hello = Hello {
			v:             1,
			term:          Str::new_static("tern"),
			ver:           None,
			kinds:         vec![Str::new_static("col")],
			features:      vec![Str::new_static("styles")],
			apc:           None,
			credits:       None,
			cols:          None,
			cell:          None,
			dark:          None,
			reduce_motion: None,
			hour12:        None,
		};
		let mut surface = Surface::new(hello, SurfaceMode::Inline, false);
		let mut out = Vec::new();
		surface
			.set_stylesheet(&mut out, "forms", ".ask { display: flex }")
			.unwrap();
		assert!(out.windows(6).any(|window| window == b"tsp;s;"));
		assert!(surface.set_stylesheet(&mut out, "bad/name", "").is_err());
		assert!(
			surface
				.set_stylesheet(&mut out, "too-large", &"x".repeat(256 * 1024 + 1))
				.is_err()
		);
		let mut no_styles = Surface::optimistic(false);
		let mut untouched = Vec::new();
		no_styles
			.set_stylesheet(&mut untouched, "forms", "body {}")
			.unwrap();
		assert!(untouched.is_empty(), "optimistic hello does not assume styles");
	}

	#[test]
	fn approval_form_and_native_actions_are_protocol_nodes() {
		let form = approval_node("ticket-1", "Approve network access?");
		assert_eq!(form.k, Kind::El);
		assert_eq!(form.p.get("tag"), Some(&Value::String("form".into())));
		assert_eq!(form.c.len(), 3);
		assert_eq!(form.c[1].p.get("text"), Some(&Value::String("Approve".into())));

		let mut surface = Surface::optimistic(false);
		surface.incoming(Incoming::Event(Event::Action {
			sf:     Str::new_static(SURFACE_ID),
			id:     Str::new_static("approval"),
			act:    Str::new_static("approve"),
			value:  None,
			mods:   Vec::new(),
			values: None,
		}));
		assert!(matches!(surface.take_event(), Some(Event::Action { .. })));
	}

	/// A terminal reading one presenter output: each `o` opens a document, each
	/// `f` applies to the live surface it names and each `x` closes one.
	#[derive(Default)]
	struct Tern {
		opens:   Vec<Open>,
		closes:  Vec<(Close, Closed)>,
		frames:  usize,
		live:    Vec<Document>,
		kept:    Vec<Document>,
		/// Each `b` the terminal received: its content address and media type.
		blobs:   Vec<(String, String)>,
		/// The ids of each `q blobs` the terminal received, oldest first.
		queries: Vec<Vec<String>>,
	}

	impl Tern {
		fn read(&mut self, output: &[u8]) {
			let mut rest = output;
			while let Some(start) = rest.windows(2).position(|w| w == b"\x1b_") {
				let after = &rest[start + 2..];
				let end = after
					.windows(2)
					.position(|w| w == b"\x1b\\")
					.expect("terminated message");
				let raw = split(&after[..end]).expect("a TSP message");
				match raw.verb {
					"o" => {
						let open: Open = serde_json::from_slice(raw.body).expect("valid open JSON");
						self.open(open);
					},
					"f" => {
						let frame: Frame = serde_json::from_slice(raw.body).expect("valid frame JSON");
						self.apply(&frame);
					},
					"x" => {
						let close: Close = serde_json::from_slice(raw.body).expect("valid close JSON");
						self.close(&close);
					},
					"b" => self.blobs.push((
						raw.param("id").unwrap_or_default().to_owned(),
						raw.param("mime").unwrap_or_default().to_owned(),
					)),
					"q" => {
						let query: serde_json::Value =
							serde_json::from_slice(raw.body).expect("a blobs query is JSON");
						let ids = query["ids"]
							.as_array()
							.expect("the query names ids")
							.iter()
							.map(|id| id.as_str().unwrap_or_default().to_owned())
							.collect();
						self.queries.push(ids);
					},
					verb => panic!("the presenter sent a {verb:?} message this terminal does not model"),
				}
				rest = &after[end + 2..];
			}
		}

		fn open(&mut self, open: Open) {
			// A new surface replaces the live one of its mode, and a new inline
			// surface also discards a screen cover.
			self.live.retain(|doc| {
				doc.mode() != open.mode
					&& !(open.mode == SurfaceMode::Inline && doc.mode() == SurfaceMode::Screen)
			});
			self.live.push(Document::open(&open));
			self.opens.push(open);
		}

		fn apply(&mut self, frame: &Frame) {
			let doc = self
				.live
				.iter_mut()
				.find(|doc| doc.surface() == &frame.sf)
				.unwrap_or_else(|| panic!("a frame for {}, which is not open", frame.sf));
			let rejected = doc.apply(frame);
			assert!(rejected.is_empty(), "frame had rejected ops: {rejected:?}");
			self.frames += 1;
		}

		fn close(&mut self, close: &Close) {
			let index = self
				.live
				.iter()
				.position(|doc| doc.surface() == &close.id)
				.unwrap_or_else(|| panic!("a close for {}, which is not open", close.id));
			let mut doc = self.live.remove(index);
			let closed = doc.close(close.keep);
			if closed == Closed::Kept {
				self.kept.push(doc);
			}
			self.closes.push((close.clone(), closed));
		}

		/// The live document of surface `id`.
		fn doc(&self, id: &str) -> &Document {
			self
				.live
				.iter()
				.find(|doc| doc.surface().as_str() == id)
				.unwrap_or_else(|| panic!("surface {id} is not open"))
		}

		/// The ids under the cover `main` region.
		fn cover_main(&self) -> Vec<String> {
			self
				.doc(COVER_ID)
				.get("main")
				.expect("main region")
				.c
				.iter()
				.map(|node| node.id.as_str().to_owned())
				.collect()
		}
	}

	/// The optimistic v1 `hello` (every kind) advertising `features`.
	fn hello(features: &[&'static str]) -> Hello {
		let mut hello = Surface::optimistic(false).hello;
		hello.features = features.iter().copied().map(Str::new_static).collect();
		hello
	}

	/// The view a full-screen panel hands the presenter.
	fn view(id: &'static str) -> Node {
		element_node(Str::new_static(id), ElementTag::Form, Map::new(), Vec::new())
	}

	fn session_present(surface: &mut Surface, out: &mut Vec<u8>, blocks: &[RenderedBlock]) {
		surface
			.present(out, blocks, "draft", 5, "ok", Duration::ZERO, TspStreamPacing::Raw)
			.unwrap();
	}

	#[test]
	fn the_session_surface_opens_inline_with_its_role_and_listens() {
		let mut surface = Surface::optimistic(false);
		let mut tern = Tern::default();
		let mut out = Vec::new();
		session_present(&mut surface, &mut out, &[make_block(1, BlockKind::User, "hi", true)]);
		tern.read(&out);
		let [open] = tern.opens.as_slice() else {
			panic!("one surface opens: {:?}", tern.opens);
		};
		assert_eq!(open.id.as_str(), SURFACE_ID);
		assert_eq!(open.mode, SurfaceMode::Inline);
		assert_eq!(open.role.as_deref(), Some("omp.session"));
		assert_eq!(open.listen, Some(true));
		assert_eq!(open.adopt, None);
	}

	#[test]
	fn a_screen_cover_opens_over_the_live_session_and_leaves_it_untouched() {
		let mut surface = Surface::optimistic(false);
		let mut tern = Tern::default();
		let mut out = Vec::new();
		session_present(&mut surface, &mut out, &[make_block(
			1,
			BlockKind::Assistant,
			"Hello",
			true,
		)]);
		tern.read(&out);
		let before = tern.doc(SURFACE_ID).snapshot();

		out.clear();
		surface
			.present_cover(&mut out, Some(&view("settings")))
			.unwrap();
		tern.read(&out);
		let screen = &tern.opens[1];
		assert_eq!(screen.id.as_str(), COVER_ID);
		assert_eq!(screen.mode, SurfaceMode::Screen);
		assert_eq!(screen.listen, Some(true));
		assert_eq!(tern.cover_main(), ["settings"]);
		assert_eq!(tern.doc(SURFACE_ID).snapshot(), before, "the cover leaves the session as it was");

		// The session keeps drawing underneath: frames for it still apply.
		out.clear();
		let blocks = [
			make_block(1, BlockKind::Assistant, "Hello", true),
			make_block(2, BlockKind::Assistant, "More", true),
		];
		session_present(&mut surface, &mut out, &blocks);
		tern.read(&out);
		assert!(tern.doc(SURFACE_ID).contains(&block_id(2)));
		assert!(!tern.doc(COVER_ID).contains(&block_id(2)));

		out.clear();
		surface.present_cover(&mut out, None).unwrap();
		tern.read(&out);
		let (close, closed) = &tern.closes[0];
		assert_eq!(close.id.as_str(), COVER_ID);
		assert!(!close.keep, "a screen surface is discarded whatever keep says");
		assert_eq!(*closed, Closed::Discarded);
		assert!(tern.doc(SURFACE_ID).contains(&block_id(2)), "the session shows again as it was");
	}

	#[test]
	fn a_cover_is_identified_by_its_root_and_mounts_again_after_it_closes() {
		let mut surface = Surface::optimistic(false);
		let mut tern = Tern::default();
		let mut out = Vec::new();
		session_present(&mut surface, &mut out, &[]);
		surface
			.present_cover(&mut out, Some(&view("settings")))
			.unwrap();
		tern.read(&out);

		out.clear();
		surface
			.present_cover(&mut out, Some(&view("settings")))
			.unwrap();
		assert!(out.is_empty(), "the same view is not sent twice");

		surface
			.present_cover(&mut out, Some(&view("models")))
			.unwrap();
		tern.read(&out);
		assert_eq!(tern.cover_main(), ["models"], "a new root replaces the old view");
		assert_eq!(
			tern.opens.len(),
			2,
			"the cover stays open: one surface for the session, one for it"
		);

		out.clear();
		surface.present_cover(&mut out, None).unwrap();
		surface
			.present_cover(&mut out, Some(&view("settings")))
			.unwrap();
		tern.read(&out);
		assert_eq!(tern.opens.len(), 3, "a closed cover opens again");
		assert_eq!(tern.cover_main(), ["settings"]);
	}

	#[test]
	fn the_cover_has_credits_of_its_own_and_starts_over_when_it_closes() {
		let mut surface = Surface::optimistic(false);
		let mut tern = Tern::default();
		let mut out = Vec::new();
		session_present(&mut surface, &mut out, &[]);
		surface.present_cover(&mut out, Some(&view("a"))).unwrap();
		surface.present_cover(&mut out, Some(&view("b"))).unwrap();
		tern.read(&out);

		out.clear();
		surface.present_cover(&mut out, Some(&view("c"))).unwrap();
		assert!(out.is_empty(), "two cover frames are unacknowledged, so the third waits");
		assert!(surface.dirty());

		surface.incoming(Incoming::Event(Event::Ack { sf: Str::new_static(COVER_ID), s: 1 }));
		surface.present_cover(&mut out, Some(&view("c"))).unwrap();
		tern.read(&out);
		assert_eq!(tern.cover_main(), ["c"]);

		// Frames still in flight when a cover closes are never acknowledged.
		out.clear();
		surface.present_cover(&mut out, None).unwrap();
		surface.present_cover(&mut out, Some(&view("d"))).unwrap();
		tern.read(&out);
		assert_eq!(tern.opens.len(), 3);
		assert_eq!(tern.cover_main(), ["d"]);
	}

	#[test]
	fn a_cover_mounts_again_after_tern_drops_it_or_the_session_opens_anew() {
		let mut surface = Surface::optimistic(false);
		let mut tern = Tern::default();
		let mut out = Vec::new();
		session_present(&mut surface, &mut out, &[]);
		surface
			.present_cover(&mut out, Some(&view("settings")))
			.unwrap();
		tern.read(&out);
		let covers = |tern: &Tern| {
			tern
				.opens
				.iter()
				.filter(|open| open.mode == SurfaceMode::Screen)
				.count()
		};
		assert_eq!(covers(&tern), 1);

		// Tern dropped the cover and said so.
		tern.live.retain(|doc| doc.surface().as_str() != COVER_ID);
		surface.incoming(Incoming::Event(Event::Gone {
			sf:  Some(Str::new_static(COVER_ID)),
			ids: vec![Str::new_static(COVER_ID)],
		}));
		out.clear();
		surface
			.present_cover(&mut out, Some(&view("settings")))
			.unwrap();
		tern.read(&out);
		assert_eq!(covers(&tern), 2);

		// A session that opens anew discards any cover, silently.
		surface.incoming(Incoming::Event(Event::Gone {
			sf:  None,
			ids: vec![Str::new_static(SURFACE_ID)],
		}));
		out.clear();
		session_present(&mut surface, &mut out, &[]);
		surface
			.present_cover(&mut out, Some(&view("settings")))
			.unwrap();
		tern.read(&out);
		assert_eq!(covers(&tern), 3);
		assert_eq!(tern.cover_main(), ["settings"]);
	}

	#[test]
	fn suspending_or_closing_the_session_closes_the_cover_first() {
		let mut surface = Surface::optimistic(false);
		let mut tern = Tern::default();
		let mut out = Vec::new();
		session_present(&mut surface, &mut out, &[]);
		surface
			.present_cover(&mut out, Some(&view("settings")))
			.unwrap();
		tern.read(&out);

		out.clear();
		surface.suspend(&mut out).unwrap();
		tern.read(&out);
		assert_eq!(tern.closes.len(), 1, "the cover would hide what the cell renderer paints");
		assert_eq!(tern.closes[0].1, Closed::Discarded);
		assert!(tern.doc(SURFACE_ID).suspended());

		out.clear();
		surface.resume(&mut out).unwrap();
		surface
			.present_cover(&mut out, Some(&view("settings")))
			.unwrap();
		surface.close(&mut out, true).unwrap();
		tern.read(&out);
		let closed: Vec<_> = tern
			.closes
			.iter()
			.map(|(close, _)| close.id.as_str())
			.collect();
		assert_eq!(closed, [COVER_ID, COVER_ID, SURFACE_ID]);
		assert_eq!(tern.closes[2].1, Closed::Kept);
	}

	#[test]
	fn a_flow_surface_needs_the_terminal_flow_feature() {
		let mut surface = Surface::new(hello(&[]), SurfaceMode::Flow, false);
		let mut out = Vec::new();
		let blocks = [make_block(1, BlockKind::Assistant, "Done", true)];
		let error = surface
			.present(&mut out, &blocks, "", 0, "", Duration::ZERO, TspStreamPacing::Raw)
			.unwrap_err();
		assert_eq!(error.kind(), io::ErrorKind::Unsupported);
		assert!(out.is_empty(), "nothing is written for a mode the terminal lacks");
	}

	#[test]
	fn a_flow_surface_prints_its_blocks_without_chrome_and_never_waits_for_credits() {
		let mut surface = Surface::new(hello(&["flow"]), SurfaceMode::Flow, true);
		let mut tern = Tern::default();
		let mut out = Vec::new();
		for count in 1..=4_u64 {
			let blocks: Vec<_> = (1..=count)
				.map(|key| make_block(key, BlockKind::Assistant, "line", true))
				.collect();
			session_present(&mut surface, &mut out, &blocks);
		}
		tern.read(&out);
		let [open] = tern.opens.as_slice() else {
			panic!("one surface opens: {:?}", tern.opens);
		};
		assert_eq!(open.mode, SurfaceMode::Flow);
		assert_eq!(open.listen, Some(false));
		assert_eq!(open.adopt, None, "only an inline surface adopts");
		assert_eq!(open.role, None);
		assert_eq!(tern.frames, 4, "no acknowledgement is owed, so frames never wait for credits");
		let doc = tern.doc(SURFACE_ID);
		assert!((1..=4).all(|key| doc.contains(&block_id(key)) && doc.is_settled(&block_id(key))));
		assert!(
			!doc.contains(COMPOSER_ID) && !doc.contains(STATUS_ID),
			"a flow surface has no session chrome"
		);

		out.clear();
		surface.close(&mut out, true).unwrap();
		tern.read(&out);
		assert_eq!(tern.closes[0].1, Closed::Kept);
		let kept = &tern.kept[0];
		assert!(
			kept.contains(MAIN_ID) && kept.contains(&block_id(4)),
			"command output stays in the scrollback"
		);
		assert!(!kept.contains(DOCK_ID));
	}

	#[test]
	fn a_screen_surface_never_adopts_and_is_discarded_on_close() {
		let mut surface = Surface::new(hello(&[]), SurfaceMode::Screen, true);
		let mut tern = Tern::default();
		let mut out = Vec::new();
		let blocks = [make_block(1, BlockKind::User, "hi", true)];
		session_present(&mut surface, &mut out, &blocks);
		tern.read(&out);
		let [open] = tern.opens.as_slice() else {
			panic!("one surface opens: {:?}", tern.opens);
		};
		assert_eq!(open.mode, SurfaceMode::Screen);
		assert_eq!(open.adopt, None);
		assert_eq!(open.listen, Some(true));
		assert!(tern.doc(SURFACE_ID).contains(MAIN_ID) && tern.doc(SURFACE_ID).contains(COMPOSER_ID));

		out.clear();
		surface.close(&mut out, true).unwrap();
		tern.read(&out);
		let (close, closed) = &tern.closes[0];
		assert!(!close.keep, "a screen surface is discarded whatever keep says");
		assert_eq!(*closed, Closed::Discarded);

		surface.reenter(true);
		out.clear();
		session_present(&mut surface, &mut out, &blocks);
		tern.read(&out);
		assert_eq!(tern.opens[1].adopt, None, "re-entry does not adopt a screen surface");
		assert!(
			tern.doc(SURFACE_ID).contains(&block_id(1)),
			"the blocks mount again in the new surface"
		);
	}

	#[test]
	fn a_view_is_drawn_only_when_every_kind_in_it_is() {
		let mut narrow = hello(&[]);
		narrow.kinds = ["col", "el"].map(Str::new_static).into_iter().collect();
		let surface = Surface::new(narrow, SurfaceMode::Inline, false);
		assert!(surface.draws(&view("settings")));
		let picker =
			Node { id: Str::new_static("p"), k: Kind::Picker, p: Map::new(), c: Vec::new() };
		assert!(!surface.draws(&picker));
		let nested =
			Node { id: Str::new_static("f"), k: Kind::El, p: Map::new(), c: vec![picker] };
		assert!(!surface.draws(&nested), "one kind the terminal lacks keeps the whole view in cells");
	}

	/// Every frame in one presenter output, in order.
	fn frames_in(output: &[u8]) -> Vec<Frame> {
		let mut frames = Vec::new();
		let mut rest = output;
		while let Some(start) = rest.windows(2).position(|w| w == b"\x1b_") {
			let after = &rest[start + 2..];
			let end = after
				.windows(2)
				.position(|w| w == b"\x1b\\")
				.expect("terminated message");
			let raw = split(&after[..end]).expect("a TSP message");
			if raw.verb == "f" {
				frames.push(serde_json::from_slice(raw.body).expect("valid frame JSON"));
			}
			rest = &after[end + 2..];
		}
		frames
	}

	fn leaf(id: &'static str, kind: Kind, props: &[(&str, Value)]) -> Node {
		Node {
			id: Str::new_static(id),
			k:  kind,
			p:  props
				.iter()
				.map(|(key, value)| ((*key).to_owned(), value.clone()))
				.collect(),
			c:  Vec::new(),
		}
	}

	#[test]
	fn a_cover_view_whose_root_props_changed_is_updated_with_one_set() {
		let mut surface = Surface::optimistic(false);
		let mut tern = Tern::default();
		let mut out = Vec::new();
		session_present(&mut surface, &mut out, &[]);
		let first =
			leaf(PREFS_ID, Kind::Prefs, &[("page", Value::from("a")), ("focus", Value::from("x"))]);
		surface.present_cover(&mut out, Some(&first)).unwrap();
		tern.read(&out);

		out.clear();
		let next =
			leaf(PREFS_ID, Kind::Prefs, &[("page", Value::from("b")), ("query", Value::from("q"))]);
		surface.present_cover(&mut out, Some(&next)).unwrap();
		tern.read(&out);
		let frames = frames_in(&out);
		let [frame] = frames.as_slice() else {
			panic!("one frame updates the view: {frames:?}");
		};
		let [Op::Set { id, props }] = frame.ops.as_slice() else {
			panic!("the view is updated in place, not remounted: {:?}", frame.ops);
		};
		assert_eq!(id.as_str(), PREFS_ID);
		assert_eq!(props.get("focus"), Some(&Value::Null), "a prop that went away is deleted");
		assert_eq!(props.get("page"), Some(&Value::from("b")));
		assert_eq!(props.get("query"), Some(&Value::from("q")));
		assert_eq!(tern.doc(COVER_ID).get(PREFS_ID).map(|node| node.p), Some(next.p.clone()));

		// A changed child cannot be expressed as a `set`: the view is remounted.
		out.clear();
		let mut nested = next.clone();
		nested.c.push(leaf("child", Kind::Text, &[]));
		surface.incoming(Incoming::Event(Event::Ack { sf: Str::new_static(COVER_ID), s: 2 }));
		surface.present_cover(&mut out, Some(&nested)).unwrap();
		tern.read(&out);
		assert!(
			frames_in(&out)
				.iter()
				.flat_map(|frame| &frame.ops)
				.any(|op| matches!(op, Op::Del(id) if id.as_str() == PREFS_ID)),
			"a view whose children changed is replaced"
		);
		assert!(tern.doc(COVER_ID).contains("child"));
		assert_eq!(tern.cover_main(), [PREFS_ID]);
	}

	/// The effort segment of the status band as the session document holds it.
	fn effort_seg_in(surface: &mut Surface, level: Option<&str>) -> Option<Node> {
		let mut tern = Tern::default();
		let mut out = Vec::new();
		surface.set_effort(level);
		session_present(surface, &mut out, &[]);
		tern.read(&out);
		tern.doc(SURFACE_ID).get(effort::EFFORT_SEG_ID)
	}

	#[test]
	fn the_status_band_shows_thinking_effort_as_the_kind_tern_draws() {
		let mut surface = Surface::optimistic(false);
		let mut tern = Tern::default();
		let mut out = Vec::new();
		surface.set_effort(Some("medium"));
		session_present(&mut surface, &mut out, &[]);
		tern.read(&out);
		let seg = tern
			.doc(SURFACE_ID)
			.get(effort::EFFORT_SEG_ID)
			.expect("an effort segment");
		assert_eq!(seg.k, Kind::Seg);
		assert_eq!(seg.p.get("text"), Some(&Value::from("medium")));
		assert_eq!(
			seg.p
				.get("actions")
				.and_then(|actions| actions.get("click")),
			Some(&Value::from(THINKING_CYCLE)),
			"a click cycles the level"
		);
		let [glyph] = seg.c.as_slice() else {
			panic!("one glyph: {:?}", seg.c);
		};
		assert_eq!(glyph.k, Kind::Effort);
		assert_eq!(glyph.p.get("level"), Some(&Value::from("medium")));

		// A new level remounts the band with it, on the same surface.
		out.clear();
		surface.set_effort(Some("xhigh"));
		session_present(&mut surface, &mut out, &[]);
		tern.read(&out);
		let glyph = tern
			.doc(SURFACE_ID)
			.get("status-effort-glyph")
			.expect("the glyph");
		assert_eq!(glyph.p.get("level"), Some(&Value::from("xhigh")));

		// A Tern without `effort` gets v1's four-cell blocks meter.
		let mut narrow = hello(&[]);
		narrow.kinds.retain(|kind| kind.as_str() != "effort");
		let mut surface = Surface::new(narrow.clone(), SurfaceMode::Inline, false);
		let seg = effort_seg_in(&mut surface, Some("medium")).expect("an effort segment");
		let [meter] = seg.c.as_slice() else {
			panic!("one meter: {:?}", seg.c);
		};
		assert_eq!(meter.k, Kind::Meter);
		assert_eq!(meter.p.get("style"), Some(&Value::from("blocks")));
		assert_eq!(meter.p.get("steps"), Some(&Value::from(4)));
		assert_eq!(meter.p.get("value"), Some(&Value::from(0.5)), "medium fills two of four");
		let mut surface = Surface::new(narrow.clone(), SurfaceMode::Inline, false);
		let seg = effort_seg_in(&mut surface, Some("auto")).expect("an effort segment");
		assert_eq!(seg.c[0].k, Kind::Meter);
		assert_eq!(seg.c[0].p.get("value"), None, "a level without a rung has no value");

		// Without `meter` either, the level is text alone.
		narrow.kinds.retain(|kind| kind.as_str() != "meter");
		let mut surface = Surface::new(narrow, SurfaceMode::Inline, false);
		let seg = effort_seg_in(&mut surface, Some("medium")).expect("an effort segment");
		assert!(seg.c.is_empty(), "no glyph the terminal cannot draw: {:?}", seg.c);
		assert_eq!(seg.p.get("text"), Some(&Value::from("medium")));

		// A model that cannot reason shows no effort.
		let mut surface = Surface::optimistic(false);
		assert_eq!(effort_seg_in(&mut surface, None), None);
	}

	fn ack(surface: &mut Surface, s: u64) {
		surface.incoming(Incoming::Event(Event::Ack { sf: Str::new_static(SURFACE_ID), s }));
	}

	/// The composer's `sendable` prop as Tern holds it.
	fn sendable_in(tern: &Tern) -> Option<Value> {
		tern
			.doc(SURFACE_ID)
			.get(COMPOSER_ID)
			.and_then(|composer| composer.p.get("sendable").cloned())
	}

	#[test]
	fn the_composer_is_sendable_exactly_while_the_host_says_so() {
		let mut surface = Surface::optimistic(false);
		let mut tern = Tern::default();
		let mut out = Vec::new();
		session_present(&mut surface, &mut out, &[]);
		tern.read(&out);
		assert_eq!(sendable_in(&tern), None, "a composer that is not ready omits the prop");

		surface.set_sendable(true);
		ack(&mut surface, 1);
		out.clear();
		session_present(&mut surface, &mut out, &[]);
		tern.read(&out);
		assert_eq!(sendable_in(&tern), Some(Value::Bool(true)), "ready: one `set` away");

		ack(&mut surface, 2);
		out.clear();
		session_present(&mut surface, &mut out, &[]);
		assert!(out.is_empty(), "an unchanged verdict is not resent");

		surface.set_sendable(false);
		session_present(&mut surface, &mut out, &[]);
		tern.read(&out);
		assert_eq!(sendable_in(&tern), Some(Value::Bool(false)), "an approval or modal withdraws it");

		// A composer that mounts, or mounts again, carries the current verdict.
		surface.set_sendable(true);
		surface.incoming(Incoming::Event(Event::Gone {
			sf:  None,
			ids: vec![Str::new_static(SURFACE_ID)],
		}));
		let mut remounted = Tern::default();
		out.clear();
		session_present(&mut surface, &mut out, &[]);
		remounted.read(&out);
		assert_eq!(sendable_in(&remounted), Some(Value::Bool(true)));
	}

	#[test]
	fn a_send_addresses_only_the_live_session_composer() {
		let mut surface = Surface::optimistic(false);
		assert!(
			!surface.addresses_composer(SURFACE_ID, COMPOSER_ID),
			"nothing is mounted before the first frame"
		);
		let mut out = Vec::new();
		session_present(&mut surface, &mut out, &[]);
		assert!(surface.addresses_composer(SURFACE_ID, COMPOSER_ID));
		assert!(!surface.addresses_composer(COVER_ID, COMPOSER_ID), "another surface's id is stale");
		assert!(!surface.addresses_composer(SURFACE_ID, STATUS_ID), "only the editor takes a send");
		assert!(!surface.addresses_composer(SURFACE_ID, "composer-2"), "an invented id is stale");

		surface.suspend(&mut out).unwrap();
		assert!(
			!surface.addresses_composer(SURFACE_ID, COMPOSER_ID),
			"the cell overlay owns the keys while the surface is suspended"
		);
		ack(&mut surface, 1);
		surface.resume(&mut out).unwrap();
		assert!(surface.addresses_composer(SURFACE_ID, COMPOSER_ID));

		surface.incoming(Incoming::Event(Event::Gone {
			sf:  Some(Str::new_static(SURFACE_ID)),
			ids: vec![Str::new_static(COMPOSER_ID)],
		}));
		assert!(
			!surface.addresses_composer(SURFACE_ID, COMPOSER_ID),
			"a composer Tern dropped is gone until it mounts again"
		);

		let mut flow = Surface::new(hello(&["flow"]), SurfaceMode::Flow, false);
		session_present(&mut flow, &mut out, &[make_block(1, BlockKind::Assistant, "x", true)]);
		assert!(
			!flow.addresses_composer(SURFACE_ID, COMPOSER_ID),
			"a flow surface mounts no composer"
		);
	}

	#[test]
	fn rows_are_counted_where_they_are_added_at_any_depth() {
		let rows = |id: &'static str| Node {
			id: Str::new_static(id),
			k:  Kind::Rows,
			p:  Map::new(),
			c:  Vec::new(),
		};
		let card = Node {
			id: Str::new_static("card"),
			k:  Kind::Card,
			p:  Map::new(),
			c:  vec![rows("inner"), rows("inner-2")],
		};
		let ops = [
			add_node(rows("top"), MAIN_ID),
			add_node(card, MAIN_ID),
			Op::Set { id: Str::new_static("top"), props: Map::new() },
			Op::Del(Str::new_static("gone")),
		];
		assert_eq!(rows_added(&ops), 3, "a set or a delete adds nothing; children count");
		assert_eq!(rows_added(&[]), 0);
	}

	/// What the frame log said: surface, sequence number and `rows` per event.
	#[derive(Clone, Default)]
	struct FrameLog(Arc<Mutex<Vec<(String, u64, u64)>>>);

	#[derive(Default)]
	struct FrameFields {
		surface: String,
		seq:     u64,
		rows:    Option<u64>,
	}

	impl Visit for FrameFields {
		fn record_str(&mut self, field: &Field, value: &str) {
			if field.name() == "surface" {
				self.surface = value.to_owned();
			}
		}

		fn record_u64(&mut self, field: &Field, value: u64) {
			match field.name() {
				"seq" => self.seq = value,
				"rows" => self.rows = Some(value),
				_ => {},
			}
		}

		fn record_debug(&mut self, _: &Field, _: &dyn fmt::Debug) {}
	}

	impl<S: Subscriber> Layer<S> for FrameLog {
		fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
			let mut fields = FrameFields::default();
			event.record(&mut fields);
			if let Some(rows) = fields.rows {
				self.0.lock().push((fields.surface, fields.seq, rows));
			}
		}
	}

	#[test]
	fn every_frame_logs_how_many_of_its_nodes_fell_back_to_rows() {
		// A Tern that draws no `md`: assistant text can only be `rows`.
		let mut narrow = hello(&[]);
		narrow.kinds.retain(|kind| kind.as_str() != "md");
		let mut surface = Surface::new(narrow, SurfaceMode::Inline, false);
		let log = FrameLog::default();
		let subscriber = registry().with(log.clone());
		tracing::subscriber::with_default(subscriber, || {
			let mut out = Vec::new();
			let blocks = [
				make_block(1, BlockKind::Assistant, "one", true),
				make_block(2, BlockKind::User, "two", true),
				make_block(3, BlockKind::Assistant, "three", true),
			];
			session_present(&mut surface, &mut out, &blocks);
			ack(&mut surface, 1);
			let more = [
				make_block(1, BlockKind::Assistant, "one", true),
				make_block(2, BlockKind::User, "two", true),
				make_block(3, BlockKind::Assistant, "three", true),
				make_block(4, BlockKind::Assistant, "four", true),
			];
			session_present(&mut surface, &mut out, &more);
			ack(&mut surface, 2);
			surface
				.present(&mut out, &more, "typing", 6, "ok", Duration::ZERO, TspStreamPacing::Raw)
				.unwrap();
		});
		let frames = log.0.lock().clone();
		assert_eq!(
			frames,
			[
				(SURFACE_ID.to_owned(), 1, 2),
				(SURFACE_ID.to_owned(), 2, 1),
				(SURFACE_ID.to_owned(), 3, 0),
			],
			"two assistant blocks fell back in the first frame, one in the second, none in the third"
		);
	}
}
