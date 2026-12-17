//! Elastic speculative transcript slots.
//!
//! The engine separates mutable viewport presentation from the irreversible
//! terminal history transaction. [`Slots::plan`] only stages rows; history and
//! lifecycle state advance in [`Slots::commit`] after the presenter reports
//! what reached the terminal.

use std::{num::NonZeroU32, sync::Arc, time::Duration};

use omp_core::Str;

use crate::{
	CellContent, Frame, IntoComponent, Pipeline, Prop, RichSink, RichText, RowMark, Size, Style, Ui,
	UiContext,
	components::{Pre, TextLeaf},
	frame_text,
};

/// Component id an append-only stream root must carry: [`Slots::append`]
/// drives the block's text through `Ui::set_text` at this id.
pub const STREAM_ID: &str = "elastic-slots-append";

/// Stable, creation-ordered block identity.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BlockId(NonZeroU32);

impl BlockId {
	fn index(self) -> usize {
		usize::try_from(self.0.get() - 1).expect("u32 block index fits usize")
	}

	/// Returns the one-based numeric identity.
	pub const fn get(self) -> u32 {
		self.0.get()
	}
}

/// A block's presentation contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::Display, strum::EnumString)]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
pub enum Mode {
	/// Snapshots may be replaced, but never enter history before finalization.
	Mutable,
	/// Content grows by prefix extension and stable rows may stream from the
	/// head.
	AppendOnly,
}

/// Native-history behavior when terminal width changes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, strum::Display, strum::EnumString)]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
pub enum ResizePolicy {
	/// Keep the current native-history epoch unchanged.
	Preserve,
	/// Append a newly wrapped copy of logical history.
	Append,
	/// Clear the physical epoch and replay logical history at the new width.
	#[default]
	Rebuild,
}

/// Observable block lifecycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockState {
	/// The block may still change.
	Active,
	/// The block is sealed but has rows awaiting delivery.
	Finalized,
	/// Every final row has been delivered exactly once.
	Committed,
}
/// How much of a block the live viewport paints (ADR 0034, "Viewport
/// geometry"; `GeoOf` in `docs/adr/0034/ElasticSlots.tla`).
///
/// The size is read from the rows a block holds, never chosen on its own:
/// [`geometry_for`] is the only mapping. Variants run from the most to the
/// least detailed.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Geometry {
	/// Three rows or more: the whole card.
	Full,
	/// Two rows: a title/status line plus one line of latest output.
	Compact,
	/// One row: a quiet status line.
	Pulse,
	/// No rows: nothing of the block is painted in the live viewport.
	Hidden,
}
/// Reads a painted row count as a [`Geometry`] (`GeoOf` in the spec): zero
/// rows are hidden, one is a pulse, two are compact, three or more are full.
#[must_use]
pub const fn geometry_for(rows: usize) -> Geometry {
	match rows {
		0 => Geometry::Hidden,
		1 => Geometry::Pulse,
		2 => Geometry::Compact,
		_ => Geometry::Full,
	}
}

/// One block's claim on the live rows, read by [`allocate_geometry`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Claim {
	/// Rows the block paints at its settled (full) height.
	pub rows:      usize,
	/// Whether the block changes in place and so may contract (ADR 0034 owner
	/// decision Q2). Append-only text, user input and notices never do.
	pub contracts: bool,
}

/// What one block is painted as: the rows it holds and their [`Geometry`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Painted {
	/// [`geometry_for`] of [`Painted::rows`].
	pub geometry: Geometry,
	/// Rows the block holds in the live viewport.
	pub rows:     usize,
}

/// Divides `budget` live rows among `claims` (oldest first) for the host's
/// cell-paint path (ADR 0034 D9a). It is the budget-aware counterpart of
/// [`Slots::geometry`]: the same newest-first ladder, but it is fed the rows
/// the host really has and each card's settled height, and it reads every
/// height through [`geometry_for`].
///
/// Blocks that do not contract keep their rows. Every contracting block starts
/// as a pulse (one row). The spare rows then go newest-first: a block that fits
/// whole is painted at its settled height; the first one that does not takes
/// the compact form when a row is left and it is at least three rows tall, and
/// every older contracting block stays a pulse. Stopping there keeps the
/// allocation monotone: a smaller budget, or a newer block, never makes an
/// older block more detailed. A block is never painted taller than its claim,
/// and an empty one holds nothing.
///
/// When the fixed rows and one pulse per block already exceed `budget`, every
/// contracting block stays a pulse and the caller retires or clips; the result
/// then sums to more than `budget`.
#[must_use]
pub fn allocate_geometry(budget: usize, claims: &[Claim]) -> Vec<Painted> {
	let fixed: usize = claims
		.iter()
		.filter(|claim| !claim.contracts)
		.map(|claim| claim.rows)
		.sum();
	let floor: usize = claims
		.iter()
		.filter(|claim| claim.contracts)
		.map(|claim| claim.rows.min(1))
		.sum();
	let mut room = budget.saturating_sub(fixed.saturating_add(floor));
	let mut rows = claims
		.iter()
		.map(|claim| {
			if claim.contracts {
				claim.rows.min(1)
			} else {
				claim.rows
			}
		})
		.collect::<Vec<_>>();
	for (index, claim) in claims.iter().enumerate().rev() {
		if !claim.contracts || claim.rows <= 1 {
			continue;
		}
		let extra = claim.rows - 1;
		if extra <= room {
			rows[index] = claim.rows;
			room -= extra;
			continue;
		}
		if claim.rows >= 3 && room >= 1 {
			rows[index] = 2;
		}
		break;
	}
	rows
		.into_iter()
		.map(|rows| Painted { geometry: geometry_for(rows), rows })
		.collect()
}

/// One width-independent logical-history row.
///
/// The plain text and its coalesced semantic styles are retained together.
/// Terminal escapes are never cached here: the renderer materializes them
/// exactly once when this row enters native history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
	block:        BlockId,
	ordinal:      u32,
	text:         Str,
	rich:         Arc<RichText>,
	soft_wrap:    bool,
	prompt_start: bool,
	prompt_end:   bool,
}

impl Row {
	/// Block that owns this row.
	pub const fn block(&self) -> BlockId {
		self.block
	}

	/// Zero-based row position in the block snapshot that was committed.
	pub const fn ordinal(&self) -> u32 {
		self.ordinal
	}

	/// Plain semantic text represented by this styled row.
	pub fn text(&self) -> &str {
		self.text.as_str()
	}
}

/// One physical row staged for the presenter.
#[derive(Clone, Debug)]
pub struct PlannedRow {
	logical: Row,
	frame:   Arc<Frame>,
}

impl PlannedRow {
	/// Logical source of this physical row.
	pub const fn logical(&self) -> &Row {
		&self.logical
	}

	/// One-row frame ready for terminal materialization.
	pub fn frame(&self) -> &Frame {
		&self.frame
	}
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PlanKind {
	Normal,
	Replay,
	Repair(BlockId),
}

/// Staged terminal write. Creating a plan has no history side effect.
#[derive(Clone, Debug)]
pub struct WritePlan {
	serial:   u64,
	kind:     PlanKind,
	rows:     Arc<[PlannedRow]>,
	viewport: Arc<Frame>,
	rebuild:  bool,
}

impl WritePlan {
	/// History rows to append, in delivery order.
	pub fn rows(&self) -> &[PlannedRow] {
		&self.rows
	}

	/// Final viewport that must remain visible after the history rows scroll.
	pub fn viewport(&self) -> &Frame {
		&self.viewport
	}

	/// Whether presentation starts a new physical history epoch.
	pub const fn rebuild(&self) -> bool {
		self.rebuild
	}

	/// Viewport height captured by this transaction.
	pub fn viewport_rows(&self) -> u16 {
		self.viewport.size().height
	}

	/// Whether the transaction carries no history rows and no epoch reset.
	pub fn is_paint_only(&self) -> bool {
		self.rows.is_empty() && !self.rebuild
	}
}

/// Presenter acknowledgement for a staged write.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delivered {
	/// Every staged history row reached the terminal.
	All,
	/// Exactly this prefix of staged history rows reached the terminal.
	Partial(usize),
}

#[derive(Clone)]
struct RenderedRow {
	frame:        Arc<Frame>,
	text:         Str,
	rich:         Arc<RichText>,
	soft_wrap:    bool,
	prompt_start: bool,
	prompt_end:   bool,
}

struct Block {
	mode:        Mode,
	state:       BlockState,
	ui:          Option<Ui>,
	/// Whether `ui` is a host-supplied stream root ([`Slots::open_with`])
	/// rather than the engine's plain text leaf: its settled render, not a
	/// preformatted copy of `text`, is what commits.
	custom_root: bool,
	/// A discarded streaming prefix is frozen at exactly the rows already
	/// acknowledged; later context or width changes must not resurrect its
	/// vanished tail.
	frozen:      bool,
	text:        String,
	rendered:    Vec<RenderedRow>,
	commit_rows: Vec<RenderedRow>,
	emitted:     usize,
}

impl Block {
	const fn new(mode: Mode) -> Self {
		Self {
			mode,
			state: BlockState::Active,
			ui: None,
			custom_root: false,
			frozen: false,
			text: String::new(),
			rendered: Vec::new(),
			commit_rows: Vec::new(),
			emitted: 0,
		}
	}

	fn stream_root(width: u16, ctx: UiContext) -> Ui {
		Ui::from_root(
			TextLeaf::new()
				.with(Prop::Id, STREAM_ID)
				.with(Prop::Reveal, true),
			width,
			ctx,
		)
	}

	/// Settles a custom stream root — the reveal cursor jumps to the end —
	/// so the frame it presents is the block's committed shape.
	fn settle_root(&mut self) {
		if let Some(ui) = &mut self.ui
			&& self.custom_root
		{
			ui.set_prop(STREAM_ID, Prop::Reveal, false);
		}
	}
}

struct Replay {
	rows:       Arc<[PlannedRow]>,
	cursor:     usize,
	rebuild:    bool,
	reset_sent: bool,
}

struct Repair {
	block:      BlockId,
	rows:       Arc<[PlannedRow]>,
	cursor:     usize,
	reset_sent: bool,
}
/// A finalized block caught mid-delivery by a width change: the rows already
/// in native history, and the rows still owed, both at the old width.
struct PartialBlock {
	index:     usize,
	written:   Vec<RenderedRow>,
	unwritten: Vec<RenderedRow>,
}

/// Elastic transcript state: retained blocks, logical history, and viewport.
pub struct Slots {
	width:         u16,
	viewport_rows: u16,
	policy:        ResizePolicy,
	ctx:           UiContext,
	blocks:        Vec<Block>,
	frontier:      usize,
	history:       Vec<Row>,
	replay:        Option<Replay>,
	repair:        Option<Repair>,
	pending:       Option<WritePlan>,
	next_serial:   u64,
}

impl Slots {
	/// Creates an empty transcript at the supplied terminal geometry.
	///
	/// Width and viewport height are clamped to one because terminal frame
	/// materialization has no useful zero-geometry state.
	pub fn new(width: u16, viewport_rows: u16, policy: ResizePolicy) -> Self {
		Self {
			width: width.max(1),
			viewport_rows: viewport_rows.max(1),
			policy,
			ctx: UiContext::default(),
			blocks: Vec::new(),
			frontier: 0,
			history: Vec::new(),
			replay: None,
			repair: None,
			pending: None,
			next_serial: 1,
		}
	}

	/// Replaces the ambient renderer context and refreshes retained snapshots.
	pub fn set_context(&mut self, ctx: UiContext) {
		self.rollback_pending();
		self.ctx = ctx;
		for block in &mut self.blocks {
			if let Some(ui) = &mut block.ui {
				ui.set_context(self.ctx.clone());
			}
		}
		self.render_all();
	}

	/// Opens a new active block in creation and commitment order.
	pub fn open(&mut self, mode: Mode) -> BlockId {
		self.rollback_pending();
		let number = u32::try_from(self.blocks.len() + 1).expect("slot block identity overflow");
		let id = BlockId(NonZeroU32::new(number).expect("block identities start at one"));
		self.blocks.push(Block::new(mode));
		id
	}

	/// Opens a new active block presented by a host-supplied root.
	///
	/// An append-only root must contain a component with `id` =
	/// [`STREAM_ID`] (a `<text>` or `<md>` carrying `reveal`): every
	/// [`Slots::append`] sets that component's text to the block's whole
	/// text, and [`Slots::finalize`] commits the root's settled rows.
	pub fn open_with(&mut self, mode: Mode, root: impl IntoComponent) -> BlockId {
		let id = self.open(mode);
		let width = self.width;
		let ctx = self.ctx.clone();
		let block = self.block_mut(id);
		block.ui = Some(Ui::from_root(root, width, ctx));
		block.custom_root = true;
		Self::render_block(width, block);
		if mode == Mode::Mutable {
			block.commit_rows.clone_from(&block.rendered);
		}
		id
	}

	/// Replaces a mutable active or finalized-but-uncommitted block snapshot.
	///
	/// Replacing a final whose prefix was physically delivered schedules an
	/// atomic Rebuild transaction; logical history changes only after the
	/// rebuilt band is acknowledged in full.
	pub fn set(&mut self, id: BlockId, content: impl IntoComponent) {
		self.rollback_pending();
		let width = self.width;
		let ctx = self.ctx.clone();
		let block = self.block_mut(id);
		assert_eq!(block.mode, Mode::Mutable, "set requires a mutable block");
		assert_ne!(block.state, BlockState::Committed, "committed blocks are immutable");
		block.ui = Some(Ui::from_root(content, width, ctx));
		block.custom_root = false;
		block.text.clear();
		Self::render_block(width, block);
		block.commit_rows.clone_from(&block.rendered);
		if block.emitted > 0 {
			self.begin_repair(id);
		}
	}

	/// Extends an active append-only block by a stable text prefix.
	pub fn append(&mut self, id: BlockId, text: &str) {
		self.rollback_pending();
		let width = self.width;
		let ctx = self.ctx.clone();
		let block = self.block_mut(id);
		assert_eq!(block.mode, Mode::AppendOnly, "append requires an append-only block");
		assert_eq!(block.state, BlockState::Active, "append requires an active block");
		let first = block.text.is_empty() && !text.is_empty();
		block.text.push_str(text);
		let ui = block
			.ui
			.get_or_insert_with(|| Block::stream_root(width, ctx));
		// A root built with its opening text already in place reports no
		// change; the id lookup is what proves the stream child exists.
		let changed = ui.set_text(STREAM_ID, Str::from(block.text.as_str()));
		debug_assert!(
			changed || !first || ui.invalidate(STREAM_ID),
			"an append-only stream root must contain a component with id `{STREAM_ID}`",
		);
		Self::render_block(width, block);
	}

	/// Retires an active block that vanished before it finalized.
	///
	/// Nothing it never emitted enters history: with no rows acknowledged
	/// it commits empty, so later blocks are not stalled behind it;
	/// otherwise it finalizes on exactly the emitted prefix — committed
	/// rows are never rewritten.
	pub fn discard(&mut self, id: BlockId) {
		self.rollback_pending();
		let block = self.block_mut(id);
		assert_eq!(block.state, BlockState::Active, "only active blocks discard");
		if block.emitted == 0 {
			block.commit_rows.clear();
			block.state = BlockState::Committed;
		} else {
			// Only an append-only stream emits while active, and it emits
			// from its rendered rows: those acknowledged are the block.
			block.commit_rows = block.rendered[..block.emitted.min(block.rendered.len())].to_vec();
			block.frozen = true;
			block.state = BlockState::Finalized;
		}
		self.advance_frontier();
	}

	/// Seals a block. Finalization itself never writes history.
	pub fn finalize(&mut self, id: BlockId) {
		self.rollback_pending();
		let width = self.width;
		let ctx = self.ctx.clone();
		let block = self.block_mut(id);
		assert_eq!(block.state, BlockState::Active, "only active blocks finalize");
		if block.mode == Mode::AppendOnly {
			if block.ui.is_none() {
				block.ui = Some(Block::stream_root(width, ctx.clone()));
				Self::render_block(width, block);
			}
			if block.custom_root {
				block.settle_root();
				Self::render_block(width, block);
				block.commit_rows.clone_from(&block.rendered);
			} else {
				block.commit_rows = Self::settled_text_rows(width, block.text.as_str(), ctx);
			}
		}
		block.state = BlockState::Finalized;
		self.advance_frontier();
	}

	/// Changes terminal geometry and applies the configured native-history
	/// policy.
	///
	/// Height-only changes are logically and physically Preserve operations.
	pub fn resize(&mut self, width: u16, viewport_rows: u16) {
		self.rollback_pending();
		let width = width.max(1);
		let viewport_rows = viewport_rows.max(1);
		let width_changed = width != self.width;
		// Rows already in native history keep the wrap they were written with
		// (ADR 0034, Preserve). `render_all` re-wraps every retained block and
		// clamps each delivery cursor, so a partly delivered block is taken
		// first and resumed at the new width afterwards. No width change writes
		// a history reset.
		let partial = if width_changed {
			self.partly_delivered()
		} else {
			Vec::new()
		};
		self.width = width;
		self.viewport_rows = viewport_rows;
		self.render_all();
		if !width_changed {
			return;
		}
		for block in partial {
			self.resume_at_new_width(block);
		}
		if self.policy == ResizePolicy::Preserve {
			return;
		}
		let rows = self.replay_rows();
		self.replay = Some(Replay {
			rows:       rows.into(),
			cursor:     0,
			rebuild:    self.policy == ResizePolicy::Rebuild,
			reset_sent: false,
		});
	}

	/// Stages the next history delivery and the resulting viewport.
	///
	/// Repeated calls before [`Slots::commit`] return the same transaction.
	pub fn plan(&mut self) -> WritePlan {
		if let Some(plan) = &self.pending {
			return plan.clone();
		}
		let viewport = Arc::new(self.viewport());
		let (kind, rows, rebuild) = if let Some(repair) = &self.repair {
			(PlanKind::Repair(repair.block), repair.rows[repair.cursor..].to_vec(), !repair.reset_sent)
		} else if let Some(replay) = &self.replay {
			(
				PlanKind::Replay,
				replay.rows[replay.cursor..].to_vec(),
				replay.rebuild && !replay.reset_sent,
			)
		} else {
			(PlanKind::Normal, self.normal_rows(), false)
		};
		let plan = WritePlan { serial: self.next_serial, kind, rows: rows.into(), viewport, rebuild };
		self.next_serial = self.next_serial.wrapping_add(1).max(1);
		self.pending = Some(plan.clone());
		plan
	}

	/// Commits the acknowledged prefix of a staged terminal delivery.
	///
	/// Undelivered rows remain staged for the next [`Slots::plan`]. A presenter
	/// must not acknowledge more rows than the plan contains.
	pub fn commit(&mut self, plan: WritePlan, delivered: Delivered) {
		let Some(pending) = self.pending.take() else {
			panic!("commit requires a staged write plan");
		};
		assert_eq!(pending.serial, plan.serial, "write plan is stale");
		let count = match delivered {
			Delivered::All => plan.rows.len(),
			Delivered::Partial(rows) => rows,
		};
		assert!(count <= plan.rows.len(), "delivered prefix exceeds the write plan");
		match plan.kind {
			PlanKind::Normal => self.commit_normal(&plan.rows[..count]),
			PlanKind::Replay => self.commit_replay(count),
			PlanKind::Repair(id) => self.commit_repair(id, count),
		}
	}

	/// Whether history rows are still staged for delivery: a resize replay
	/// or repair in progress, or finalized rows queued behind it.
	///
	/// A width resize stages its replay as a transaction of its own, so a
	/// block finalized in the same paint waits for the next [`Slots::plan`].
	/// Presenters keep delivering while this holds (see
	/// [`crate::Renderer::present_slots`]); a finalized block occupies no live
	/// viewport rows, so leaving its rows staged would show it nowhere.
	pub fn has_undelivered_rows(&self) -> bool {
		self.replay.is_some() || self.repair.is_some() || !self.normal_rows().is_empty()
	}

	/// Canonical logical history, in block and row order.
	pub fn logical_history(&self) -> impl Iterator<Item = &Row> {
		self.history.iter()
	}

	/// Current lifecycle of a known block.
	pub fn state(&self, id: BlockId) -> BlockState {
		self.block(id).state
	}

	/// Stable row prefix already acknowledged for a block.
	pub fn emitted(&self, id: BlockId) -> usize {
		self.block(id).emitted
	}

	/// Rows the block's retained root currently renders, acknowledged or
	/// not: a host shows rows `[emitted..stream_rows)` of a mid-stream
	/// append-only block in its live viewport.
	pub fn stream_rows(&self, id: BlockId) -> usize {
		self.block(id).rendered.len()
	}

	/// Geometry a block is painted at in the live viewport right now: the
	/// [`geometry_for`] of the rows it holds there. Finalized and committed
	/// blocks, and active blocks pushed out of the window, are
	/// [`Geometry::Hidden`]. An unknown identity panics, as in [`Slots::state`].
	#[must_use]
	pub fn geometry(&self, id: BlockId) -> Geometry {
		if self.block(id).state != BlockState::Active {
			return Geometry::Hidden;
		}
		self
			.live_allocations()
			.into_iter()
			.find(|(block, _)| *block == id)
			.map_or(Geometry::Hidden, |(_, rows)| geometry_for(rows))
	}

	/// Current terminal width.
	pub const fn width(&self) -> u16 {
		self.width
	}

	/// Current viewport height.
	pub const fn viewport_height(&self) -> u16 {
		self.viewport_rows
	}

	/// Advances renderer-owned effects such as append-only stream reveal.
	///
	/// Returns whether any retained block repainted. Hosts should call this
	/// from their normal frame clock and present a new plan when it returns
	/// `true`.
	pub fn tick(&mut self, now: Duration) -> bool {
		self.rollback_pending();
		let width = self.width;
		let mut changed = false;
		for block in &mut self.blocks {
			if block.state == BlockState::Active && block.ui.as_mut().is_some_and(|ui| ui.tick(now)) {
				Self::render_block(width, block);
				changed = true;
			}
		}
		changed
	}

	fn block(&self, id: BlockId) -> &Block {
		self.blocks.get(id.index()).expect("unknown block identity")
	}

	fn block_mut(&mut self, id: BlockId) -> &mut Block {
		self
			.blocks
			.get_mut(id.index())
			.expect("unknown block identity")
	}

	fn rollback_pending(&mut self) {
		self.pending = None;
	}

	fn render_all(&mut self) {
		let width = self.width;
		for block in &mut self.blocks {
			if let Some(ui) = &mut block.ui {
				ui.resize(width);
			}
			Self::render_block(width, block);
			if !block.frozen
				&& (block.mode == Mode::Mutable
					|| (block.custom_root && block.state != BlockState::Active))
			{
				block.commit_rows.clone_from(&block.rendered);
			} else if !block.frozen && block.state != BlockState::Active {
				block.commit_rows =
					Self::settled_text_rows(width, block.text.as_str(), self.ctx.clone());
			}
			let retained_rows = if block.state == BlockState::Active {
				block.rendered.len()
			} else {
				block.commit_rows.len()
			};
			block.emitted = block.emitted.min(retained_rows);
		}
	}

	fn render_block(width: u16, block: &mut Block) {
		block.rendered.clear();
		let Some(ui) = &block.ui else {
			return;
		};
		block.rendered = Self::rows_from_frame(width, ui.frame());
	}

	fn settled_text_rows(width: u16, text: &str, ctx: UiContext) -> Vec<RenderedRow> {
		let ui = Ui::from_root(Pre::new().text(text), width, ctx);
		Self::rows_from_frame(width, ui.frame())
	}

	fn rows_from_frame(width: u16, frame: &Frame) -> Vec<RenderedRow> {
		let mut rows = Vec::with_capacity(usize::from(frame.size().height));
		for row in 0..frame.size().height {
			let mut one = Frame::new(Size::new(width, 1));
			one.blit(frame, row, 1, 0, 0);
			rows.push(RenderedRow {
				text:         Str::from(frame_text(&one)),
				rich:         Arc::new(Self::styled_row(&one)),
				prompt_start: one.row_mark(0, RowMark::PromptStart),
				prompt_end:   one.row_mark(0, RowMark::PromptEnd),
				frame:        Arc::new(one),
				soft_wrap:    frame.soft_wrap(row),
			});
		}
		rows
	}

	fn normal_rows(&self) -> Vec<PlannedRow> {
		let mut out = Vec::new();
		for index in self.frontier..self.blocks.len() {
			let block = &self.blocks[index];
			let id = Self::id(index);
			match block.state {
				BlockState::Committed => continue,
				BlockState::Finalized => {
					self.extend_rows(&mut out, id, block, &block.commit_rows, block.commit_rows.len());
				},
				BlockState::Active if index == self.frontier && block.mode == Mode::AppendOnly => {
					let demand = self.live_demand();
					if demand > usize::from(self.viewport_rows) {
						let stable = if block.text.ends_with('\n') {
							block.rendered.len()
						} else {
							block.rendered.len().saturating_sub(1)
						};
						let excess = demand - usize::from(self.viewport_rows);
						self.extend_rows(
							&mut out,
							id,
							block,
							&block.rendered,
							stable.min(block.emitted + excess),
						);
					}
					break;
				},
				BlockState::Active => break,
			}
		}
		out
	}

	fn extend_rows(
		&self,
		out: &mut Vec<PlannedRow>,
		id: BlockId,
		block: &Block,
		frames: &[RenderedRow],
		end: usize,
	) {
		for ordinal in block.emitted..end {
			let rendered = &frames[ordinal];
			let frame = Arc::clone(&rendered.frame);
			out.push(PlannedRow { logical: Self::logical_row(id, ordinal, rendered), frame });
		}
	}

	fn logical_row(id: BlockId, ordinal: usize, rendered: &RenderedRow) -> Row {
		Row {
			block:        id,
			ordinal:      u32::try_from(ordinal).unwrap_or(u32::MAX),
			text:         rendered.text.clone(),
			rich:         Arc::clone(&rendered.rich),
			soft_wrap:    rendered.soft_wrap,
			prompt_start: rendered.prompt_start,
			prompt_end:   rendered.prompt_end,
		}
	}

	/// Captures one rendered row as escape-free text plus coalesced
	/// `(Style, Range)` runs. Styled blanks remain meaningful (message fills
	/// and native selection), while terminal-padding blanks are omitted.
	fn styled_row(frame: &Frame) -> RichText {
		let end = (0..frame.size().width)
			.rfind(|&x| {
				let cell = frame.cell(x, 0);
				cell.style() != Style::default()
					|| !matches!(cell.content(), CellContent::Blank | CellContent::Continuation)
			})
			.map_or(0, |x| x + 1);
		let mut rich = RichText::default();
		let mut x = 0;
		while x < end {
			let cell = frame.cell(x, 0);
			match cell.content() {
				CellContent::Blank | CellContent::Image { .. } => {
					rich.run(cell.style(), " ");
					x += 1;
				},
				CellContent::Grapheme { text, width } => {
					rich.run(cell.style(), text);
					x = x.saturating_add(*width);
				},
				CellContent::Continuation => x += 1,
			}
		}
		rich.newline();
		rich
	}

	fn live_demand(&self) -> usize {
		self
			.blocks
			.iter()
			.filter(|block| block.state == BlockState::Active)
			.map(|block| block.rendered.len().saturating_sub(block.emitted).max(1))
			.sum()
	}

	/// Rows each live block holds in the viewport, oldest first: the newest
	/// `viewport_rows` active blocks get one row each, then extra rows (up to
	/// three per block) are granted newest-first while room remains. Shared by
	/// [`Slots::viewport`] and [`Slots::geometry`], so a query always matches
	/// what is painted.
	fn live_allocations(&self) -> Vec<(BlockId, usize)> {
		let active = self
			.blocks
			.iter()
			.enumerate()
			.filter(|(_, block)| block.state == BlockState::Active)
			.collect::<Vec<_>>();
		if active.is_empty() {
			return Vec::new();
		}
		let visible_start = active.len().saturating_sub(usize::from(self.viewport_rows));
		let visible = &active[visible_start..];
		let mut allocations = vec![1_usize; visible.len()];
		let mut room = usize::from(self.viewport_rows).saturating_sub(visible.len());
		for (slot, (_, block)) in visible.iter().enumerate().rev() {
			let target = block
				.rendered
				.len()
				.saturating_sub(block.emitted)
				.clamp(1, 3);
			let extra = target.saturating_sub(1).min(room);
			allocations[slot] += extra;
			room -= extra;
		}
		visible
			.iter()
			.zip(allocations)
			.map(|((index, _), rows)| (Self::id(*index), rows))
			.collect()
	}

	fn viewport(&self) -> Frame {
		let mut viewport = Frame::new(Size::new(self.width, self.viewport_rows));
		let allocations = self.live_allocations();
		let total: usize = allocations.iter().map(|(_, rows)| rows).sum();
		let mut y = usize::from(self.viewport_rows).saturating_sub(total);
		for (id, rows) in allocations {
			let block = self.block(id);
			let available = block.rendered.len().saturating_sub(block.emitted);
			let take = rows.min(available);
			let source = block.rendered.len().saturating_sub(take);
			for row in &block.rendered[source..] {
				viewport.blit(&row.frame, 0, 1, 0, u16::try_from(y).expect("viewport row fits u16"));
				y += 1;
			}
			if take == 0 {
				y += 1;
			}
		}
		viewport
	}

	fn commit_normal(&mut self, rows: &[PlannedRow]) {
		for planned in rows {
			let id = planned.logical.block;
			let expected = self.block(id).emitted;
			assert_eq!(planned.logical.ordinal as usize, expected, "non-contiguous delivery");
			self.history.push(planned.logical.clone());
			self.block_mut(id).emitted += 1;
		}
		self.advance_frontier();
	}

	fn advance_frontier(&mut self) {
		while let Some(block) = self.blocks.get_mut(self.frontier) {
			// A discarded block committed empty ahead of the frontier.
			if block.state == BlockState::Committed {
				self.frontier += 1;
				continue;
			}
			if block.state != BlockState::Finalized || block.emitted != block.commit_rows.len() {
				break;
			}
			block.state = BlockState::Committed;
			self.frontier += 1;
		}
	}

	fn replay_rows(&self) -> Vec<PlannedRow> {
		let mut rows = Vec::new();
		let mut cursor = 0;
		while cursor < self.history.len() {
			let id = self.history[cursor].block;
			let end = cursor
				+ self.history[cursor..]
					.iter()
					.take_while(|row| row.block == id)
					.count();
			let block = self.block(id);
			if block.state == BlockState::Committed && !block.frozen && !block.commit_rows.is_empty() {
				for (ordinal, rendered) in block.commit_rows.iter().enumerate() {
					rows.push(PlannedRow {
						logical: Self::logical_row(id, ordinal, rendered),
						frame:   Arc::clone(&rendered.frame),
					});
				}
			} else {
				let mut logical_cursor = cursor;
				while logical_cursor < end {
					let first = &self.history[logical_cursor];
					let mut source = RichText::default();
					let mut prompt_start = false;
					let mut prompt_end = false;
					loop {
						let logical = &self.history[logical_cursor];
						logical.rich.replay_row(0, &mut source);
						prompt_start |= logical.prompt_start;
						prompt_end |= logical.prompt_end;
						logical_cursor += 1;
						if !logical.soft_wrap || logical_cursor == end {
							break;
						}
					}
					let mut wrapped = RichText::default();
					{
						let mut sink = (&mut wrapped).wrap_chars(self.width);
						source.replay_row(0, &mut sink);
					}
					let count = RichText::rows(&wrapped).max(1);
					for physical in 0..count {
						let mut frame = Frame::new(Size::new(self.width, 1));
						let mut x = 0;
						for (style, text) in wrapped.row_runs(physical) {
							x = frame.put_clipped(x, 0, self.width.saturating_sub(x), text, style);
						}
						if prompt_start && physical == 0 {
							frame.mark_row(0, RowMark::PromptStart);
						}
						if prompt_end && physical + 1 == count {
							frame.mark_row(0, RowMark::PromptEnd);
						}
						rows.push(PlannedRow { logical: first.clone(), frame: Arc::new(frame) });
					}
				}
			}
			cursor = end;
		}
		rows
	}

	fn commit_replay(&mut self, count: usize) {
		let replay = self
			.replay
			.as_mut()
			.expect("replay plan requires replay state");
		replay.cursor += count;
		replay.reset_sent |= replay.rebuild;
		if replay.cursor == replay.rows.len() {
			self.replay = None;
		}
	}

	fn begin_repair(&mut self, id: BlockId) {
		let mut rows = Vec::new();
		for index in 0..id.index() {
			let block_id = Self::id(index);
			let block = &self.blocks[index];
			for (ordinal, rendered) in block.commit_rows.iter().enumerate() {
				rows.push(PlannedRow {
					logical: Self::logical_row(block_id, ordinal, rendered),
					frame:   Arc::clone(&rendered.frame),
				});
			}
		}
		let block = self.block(id);
		for (ordinal, rendered) in block.commit_rows.iter().enumerate() {
			rows.push(PlannedRow {
				logical: Self::logical_row(id, ordinal, rendered),
				frame:   Arc::clone(&rendered.frame),
			});
		}
		self.repair =
			Some(Repair { block: id, rows: rows.into(), cursor: 0, reset_sent: false });
	}

	fn commit_repair(&mut self, id: BlockId, count: usize) {
		let repair = self
			.repair
			.as_mut()
			.expect("repair plan requires repair state");
		assert_eq!(repair.block, id, "repair plan block changed");
		repair.cursor += count;
		repair.reset_sent = true;
		if repair.cursor != repair.rows.len() {
			return;
		}
		let replacement = repair
			.rows
			.iter()
			.map(|planned| planned.logical.clone())
			.collect::<Vec<_>>();
		self.history = replacement;
		let emitted = self.block(id).commit_rows.len();
		let block = self.block_mut(id);
		block.emitted = emitted;
		block.state = BlockState::Committed;
		self.frontier = id.index() + 1;
		self.repair = None;
		self.advance_frontier();
	}

	/// Finalized blocks whose rows were only partly delivered, split into the
	/// rows already written and the rows still owed.
	fn partly_delivered(&self) -> Vec<PartialBlock> {
		self
			.blocks
			.iter()
			.enumerate()
			.filter(|(_, block)| {
				block.state == BlockState::Finalized
					&& block.emitted > 0
					&& block.emitted < block.commit_rows.len()
			})
			.map(|(index, block)| PartialBlock {
				index,
				written: block.commit_rows[..block.emitted].to_vec(),
				unwritten: block.commit_rows[block.emitted..].to_vec(),
			})
			.collect()
	}

	/// Resumes a partly delivered block at the current width.
	///
	/// The written rows stay exactly as they are: native history is never
	/// rewritten. The rows still owed are re-flowed to the new width and
	/// continue on a fresh physical row, so a logical row split by the resize
	/// shows a seam but loses and repeats nothing.
	fn resume_at_new_width(&mut self, partial: PartialBlock) {
		let PartialBlock { index, mut written, unwritten } = partial;
		let emitted = written.len();
		let width = self.width;
		let block = &mut self.blocks[index];
		let tail = Self::continue_rows(width, &written, &unwritten, &block.commit_rows);
		written.extend(tail);
		block.commit_rows = written;
		block.emitted = emitted;
	}

	/// Rows that continue `written` at `width`, given `fresh`: the whole block
	/// rendered at the new width.
	///
	/// The logical commit cursor is the content already written, counted in
	/// non-blank characters, which a width change never adds or drops. The owed
	/// rows are `fresh` from that point on, so they are laid out for the new
	/// width. A row the cursor falls inside continues on a fresh physical row.
	/// When `fresh` holds different content (borders or prefixes that depend on
	/// width) the cursor means nothing, and the owed rows are re-flowed as they
	/// stand instead.
	fn continue_rows(
		width: u16,
		written: &[RenderedRow],
		unwritten: &[RenderedRow],
		fresh: &[RenderedRow],
	) -> Vec<RenderedRow> {
		let content = |row: &RenderedRow| {
			row.text
				.as_str()
				.chars()
				.filter(|ch| !ch.is_whitespace())
				.count()
		};
		let skip = written.iter().map(content).sum::<usize>();
		let owed = unwritten.iter().map(content).sum::<usize>();
		if skip + owed != fresh.iter().map(content).sum::<usize>() {
			return Self::rewrap_rows(width, unwritten);
		}
		let mut seen = 0;
		let mut next = 0;
		while let Some(row) = fresh.get(next) {
			let size = content(row);
			if seen + size > skip {
				break;
			}
			seen += size;
			next += 1;
		}
		if seen == skip {
			// On a row boundary. Blank rows just past the cursor were skipped above;
			// those the written rows did not include are still owed.
			let blanks = written
				.iter()
				.rev()
				.take_while(|row| content(row) == 0)
				.count();
			let gap = fresh[..next]
				.iter()
				.rev()
				.take_while(|row| content(row) == 0)
				.count();
			return fresh[next - gap.saturating_sub(blanks)..].to_vec();
		}
		// The cursor splits `fresh[next]`; what it has not written starts a new row.
		let split = &fresh[next];
		let mut remaining = skip - seen;
		let mut started = false;
		let mut source = RichText::default();
		for (style, text) in split.rich.row_runs(0) {
			let mut kept = String::new();
			for ch in text.chars() {
				if remaining > 0 {
					remaining -= usize::from(!ch.is_whitespace());
				} else if started || !ch.is_whitespace() {
					started = true;
					kept.push(ch);
				}
			}
			if !kept.is_empty() {
				source.run(style, &kept);
			}
		}
		let mut rows = Self::flow(width, vec![(source, false, split.prompt_end)]);
		rows.extend(fresh[next + 1..].iter().cloned());
		rows
	}

	/// Re-flows rows to `width`. Rows chained by soft wraps are one logical
	/// row: their runs rejoin and wrap again, as in [`Slots::replay_rows`].
	fn rewrap_rows(width: u16, rows: &[RenderedRow]) -> Vec<RenderedRow> {
		let mut lines = Vec::new();
		let mut cursor = 0;
		while cursor < rows.len() {
			let mut source = RichText::default();
			let mut prompt_start = false;
			let mut prompt_end = false;
			loop {
				let row = &rows[cursor];
				row.rich.replay_row(0, &mut source);
				prompt_start |= row.prompt_start;
				prompt_end |= row.prompt_end;
				cursor += 1;
				if !row.soft_wrap || cursor == rows.len() {
					break;
				}
			}
			lines.push((source, prompt_start, prompt_end));
		}
		Self::flow(width, lines)
	}

	/// Wraps each `(source, prompt_start, prompt_end)` logical row to `width`;
	/// the first of the resulting rows starts on a fresh physical row.
	fn flow(width: u16, lines: Vec<(RichText, bool, bool)>) -> Vec<RenderedRow> {
		let lines = lines
			.into_iter()
			.map(|(source, prompt_start, prompt_end)| {
				let mut wrapped = RichText::default();
				{
					let mut sink = (&mut wrapped).wrap_chars(width);
					source.replay_row(0, &mut sink);
				}
				(wrapped, prompt_start, prompt_end)
			})
			.collect::<Vec<_>>();
		// One frame for the whole run: a soft-wrap flag needs a following row.
		let total = lines
			.iter()
			.map(|(wrapped, ..)| usize::from(RichText::rows(wrapped).max(1)))
			.sum::<usize>();
		let height = u16::try_from(total).expect("re-flowed rows fit one frame");
		let mut frame = Frame::new(Size::new(width, height));
		let mut y = 0_u16;
		for (wrapped, prompt_start, prompt_end) in &lines {
			let count = RichText::rows(wrapped).max(1);
			for physical in 0..count {
				let mut x = 0;
				for (style, text) in wrapped.row_runs(physical) {
					x = frame.put_clipped(x, y, width.saturating_sub(x), text, style);
				}
				if wrapped.row_soft_wrap(physical) {
					frame.set_soft_wrap(y);
				}
				if *prompt_start && physical == 0 {
					frame.mark_row(y, RowMark::PromptStart);
				}
				if *prompt_end && physical + 1 == count {
					frame.mark_row(y, RowMark::PromptEnd);
				}
				y += 1;
			}
		}
		Self::rows_from_frame(width, &frame)
	}

	fn id(index: usize) -> BlockId {
		let number = u32::try_from(index + 1).expect("slot block identity overflow");
		BlockId(NonZeroU32::new(number).expect("block identities start at one"))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{Color, anim, components::Markdown};

	fn history(slots: &Slots) -> Vec<(u32, String)> {
		slots
			.logical_history()
			.map(|row| (row.block().get(), row.text().to_owned()))
			.collect()
	}

	#[test]
	fn append_only_block_with_markdown_root_streams_stable_rows_and_commits_settled_rows() {
		const SOURCE: &str = "# Title\n\nalpha beta gamma delta epsilon zeta eta theta\n\n- one two \
		                      three\n- four five six\n\n**bold** tail line\n";
		let width = 24;
		let mut slots = Slots::new(width, 2, ResizePolicy::Rebuild);
		let id = slots.open_with(
			Mode::AppendOnly,
			Markdown::new()
				.with(Prop::Id, STREAM_ID)
				.with(Prop::Reveal, "264ms"),
		);
		slots.append(id, &SOURCE[..10]);
		slots.append(id, &SOURCE[10..]);
		assert_eq!(slots.stream_rows(id), 0, "the cursor arms before revealing anything");

		let mut streamed = 0;
		let mut now = Duration::ZERO;
		for _ in 0..400 {
			now += anim::FRAME + Duration::from_millis(1);
			slots.tick(now);
			let plan = slots.plan();
			assert!(!plan.rebuild(), "streaming never resets the history epoch");
			slots.commit(plan, Delivered::All);
			streamed = slots.emitted(id);
			assert!(streamed <= slots.stream_rows(id));
		}
		assert!(streamed > 0, "rows past the viewport are emitted mid-stream");
		let mid_stream = history(&slots);

		slots.finalize(id);
		let plan = slots.plan();
		assert!(!plan.rebuild(), "finalizing a settled stream never rebuilds");
		slots.commit(plan, Delivered::All);
		assert_eq!(slots.state(id), BlockState::Committed);
		let committed = history(&slots);
		assert!(committed.starts_with(&mid_stream), "emitted rows are a prefix of the block");

		let fresh = Ui::from_root(Markdown::text_of(SOURCE), width, UiContext::default());
		let expected = (0..fresh.frame().size().height)
			.map(|row| (id.get(), frame_text(&one_row(width, fresh.frame(), row))))
			.collect::<Vec<_>>();
		assert_eq!(committed, expected, "committed rows equal a fresh full render");
	}

	#[test]
	fn geometry_for_reads_the_spec_levels() {
		// `GeoOf` in docs/adr/0034/ElasticSlots.tla: 0 hidden, 1 pulse, 2 compact, >=3
		// full.
		assert_eq!(geometry_for(0), Geometry::Hidden);
		assert_eq!(geometry_for(1), Geometry::Pulse);
		assert_eq!(geometry_for(2), Geometry::Compact);
		assert_eq!(geometry_for(3), Geometry::Full);
		assert_eq!(geometry_for(usize::MAX), Geometry::Full);
	}

	#[test]
	fn geometry_follows_viewport_rows_and_expands_back() {
		let mut slots = Slots::new(40, 5, ResizePolicy::Rebuild);
		let id = slots.open(Mode::Mutable);
		slots.set(id, Pre::new().text("one\ntwo\nthree\nfour\nfive"));
		assert_eq!(slots.geometry(id), Geometry::Full);
		slots.resize(40, 2);
		assert_eq!(slots.geometry(id), Geometry::Compact);
		slots.resize(40, 1);
		assert_eq!(slots.geometry(id), Geometry::Pulse);
		slots.resize(40, 5);
		assert_eq!(slots.geometry(id), Geometry::Full, "room returns, the card expands back");
	}

	#[test]
	fn overflowed_and_finalized_blocks_are_hidden() {
		let mut slots = Slots::new(20, 2, ResizePolicy::Rebuild);
		let oldest = slots.open(Mode::Mutable);
		slots.set(oldest, Pre::new().text("a"));
		let middle = slots.open(Mode::Mutable);
		slots.set(middle, Pre::new().text("b"));
		let newest = slots.open(Mode::Mutable);
		slots.set(newest, Pre::new().text("c"));
		assert_eq!(slots.geometry(oldest), Geometry::Hidden, "pushed out of a two-row window");
		assert_eq!(slots.geometry(middle), Geometry::Pulse);
		assert_eq!(slots.geometry(newest), Geometry::Pulse);
		slots.finalize(newest);
		assert_eq!(slots.geometry(newest), Geometry::Hidden, "finalized blocks hold no live rows");
	}

	#[test]
	#[should_panic(expected = "unknown block identity")]
	fn geometry_rejects_unknown_identities_like_state() {
		let mut other = Slots::new(10, 2, ResizePolicy::Rebuild);
		let foreign = other.open(Mode::Mutable);
		let slots = Slots::new(10, 2, ResizePolicy::Rebuild);
		let _ = slots.geometry(foreign);
	}

	fn one_row(width: u16, frame: &Frame, row: u16) -> Frame {
		let mut one = Frame::new(Size::new(width, 1));
		one.blit(frame, row, 1, 0, 0);
		one
	}
	const PARAGRAPH: &str = "aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk llll mmmm nnnn \
	                         oooo pppp qqqq rrrr ssss tttt uuuu vvvv wwww xxxx yyyy zzzz\n";
	/// A finalized append-only block with some rows delivered and some owed.
	fn partly_delivered_stream(policy: ResizePolicy) -> (Slots, BlockId) {
		let mut slots = Slots::new(16, 2, policy);
		let id = slots.open_with(
			Mode::AppendOnly,
			Markdown::new()
				.with(Prop::Id, STREAM_ID)
				.with(Prop::Reveal, "264ms"),
		);
		slots.append(id, PARAGRAPH);
		let mut now = Duration::ZERO;
		while slots.emitted(id) == 0 {
			now += anim::FRAME + Duration::from_millis(1);
			assert!(now < Duration::from_secs(5), "rows never left the viewport");
			slots.tick(now);
			let plan = slots.plan();
			slots.commit(plan, Delivered::All);
		}
		slots.finalize(id);
		assert_eq!(slots.state(id), BlockState::Finalized, "rows are still owed");
		(slots, id)
	}
	/// Row text without whitespace, in order: width changes may move breaks but
	/// never add, drop or reorder content.
	fn squeezed(rows: &[(u32, String)]) -> String {
		rows
			.iter()
			.flat_map(|(_, text)| text.chars())
			.filter(|ch| !ch.is_whitespace())
			.collect()
	}
	fn source() -> String {
		PARAGRAPH.chars().filter(|ch| !ch.is_whitespace()).collect()
	}
	/// One logical row per entry, each wrapped to `width`.
	fn flowed(width: u16, lines: &[&str]) -> Vec<RenderedRow> {
		let lines = lines
			.iter()
			.map(|line| {
				let mut source = RichText::default();
				if !line.is_empty() {
					source.run(Style::default(), line);
				}
				(source, false, false)
			})
			.collect();
		Slots::flow(width, lines)
	}
	fn texts_of(rows: &[RenderedRow]) -> Vec<String> {
		rows
			.iter()
			.map(|row| row.text.as_str().trim_end().to_owned())
			.collect()
	}
	#[test]
	fn a_cursor_inside_a_row_continues_on_a_fresh_row_at_the_new_width() {
		let narrow = flowed(8, &["aaaabbbbccccddddeeeeffff"]);
		let wide = flowed(12, &["aaaabbbbccccddddeeeeffff"]);
		assert_eq!(texts_of(&narrow), ["aaaabbbb", "ccccdddd", "eeeeffff"]);
		let tail = Slots::continue_rows(12, &narrow[..1], &narrow[1..], &wide);
		assert_eq!(texts_of(&tail), ["cccc", "ddddeeeeffff"]);
	}
	#[test]
	fn a_cursor_on_a_row_boundary_keeps_the_blank_rows_still_owed() {
		let rows = flowed(16, &["one", "", "two"]);
		assert_eq!(texts_of(&rows), ["one", "", "two"]);
		let tail = Slots::continue_rows(16, &rows[..1], &rows[1..], &rows);
		assert_eq!(texts_of(&tail), ["", "two"], "the blank row was not written yet");
		let tail = Slots::continue_rows(16, &rows[..2], &rows[2..], &rows);
		assert_eq!(texts_of(&tail), ["two"], "the blank row was already written");
	}
	#[test]
	fn content_that_changed_with_the_width_falls_back_to_the_owed_rows() {
		let written = flowed(8, &["head"]);
		let owed = flowed(8, &["tailtail"]);
		let fresh = flowed(12, &["| head | tailtail"]);
		let tail = Slots::continue_rows(4, &written, &owed, &fresh);
		assert_eq!(texts_of(&tail), ["tail", "tail"]);
	}
	#[test]
	fn width_change_resumes_a_partly_delivered_block_without_replaying_history() {
		let (mut slots, id) = partly_delivered_stream(ResizePolicy::Preserve);
		let written = history(&slots);
		let emitted = slots.emitted(id);
		slots.resize(24, 2);
		assert_eq!(slots.emitted(id), emitted, "the delivery cursor survives the re-wrap");
		let plan = slots.plan();
		assert!(!plan.rebuild(), "a width change never resets native history");
		assert!(!plan.rows().is_empty());
		for (offset, row) in plan.rows().iter().enumerate() {
			assert!(row.logical().block() == id, "no earlier block is replayed");
			assert_eq!(
				row.logical().ordinal() as usize,
				emitted + offset,
				"only rows not yet written are staged",
			);
			assert_eq!(row.frame().size().width, 24, "the continuation wraps at the new width");
		}
		slots.commit(plan, Delivered::All);
		assert_eq!(slots.state(id), BlockState::Committed);
		let all = history(&slots);
		assert_eq!(&all[..written.len()], written.as_slice(), "written rows keep their old wrap");
		assert_eq!(squeezed(&all), source(), "nothing is lost or repeated across the seam");
	}
	#[test]
	fn repeated_width_changes_keep_the_written_rows_and_lose_nothing() {
		let (mut slots, id) = partly_delivered_stream(ResizePolicy::Preserve);
		let written = history(&slots);
		slots.resize(24, 2);
		slots.resize(10, 2);
		let plan = slots.plan();
		assert!(!plan.rebuild());
		assert!(plan.rows().iter().all(|row| row.frame().size().width == 10));
		slots.commit(plan, Delivered::All);
		assert_eq!(slots.state(id), BlockState::Committed);
		let all = history(&slots);
		assert_eq!(&all[..written.len()], written.as_slice());
		assert_eq!(squeezed(&all), source());
	}
	#[test]
	fn a_resize_between_partial_deliveries_keeps_every_generation_of_written_rows() {
		let (mut slots, id) = partly_delivered_stream(ResizePolicy::Preserve);
		slots.resize(24, 2);
		let plan = slots.plan();
		assert!(plan.rows().len() > 1, "the continuation spans several rows");
		slots.commit(plan, Delivered::Partial(1));
		assert_eq!(slots.state(id), BlockState::Finalized);
		let written = history(&slots);
		slots.resize(10, 2);
		let plan = slots.plan();
		assert!(!plan.rebuild());
		assert!(plan.rows().iter().all(|row| row.frame().size().width == 10));
		slots.commit(plan, Delivered::All);
		assert_eq!(slots.state(id), BlockState::Committed);
		let all = history(&slots);
		assert_eq!(&all[..written.len()], written.as_slice());
		assert_eq!(squeezed(&all), source());
	}
	#[test]
	fn append_and_rebuild_policies_still_complete_a_partly_delivered_block() {
		for policy in [ResizePolicy::Append, ResizePolicy::Rebuild] {
			let (mut slots, id) = partly_delivered_stream(policy);
			let written = history(&slots);
			slots.resize(24, 2);
			while slots.has_undelivered_rows() {
				let plan = slots.plan();
				slots.commit(plan, Delivered::All);
			}
			assert_eq!(slots.state(id), BlockState::Committed, "{policy}");
			let all = history(&slots);
			assert_eq!(&all[..written.len()], written.as_slice(), "{policy}");
			assert_eq!(squeezed(&all), source(), "{policy}");
		}
	}

	#[test]
	fn height_only_resize_never_rebuilds_partly_emitted_history() {
		let mut slots = Slots::new(16, 2, ResizePolicy::Rebuild);
		let id = slots.open(Mode::AppendOnly);
		slots.append(id, "one\ntwo\nthree\nfour\n");
		let mut now = Duration::ZERO;
		while slots.emitted(id) == 0 {
			now += anim::FRAME + Duration::from_millis(1);
			assert!(now < Duration::from_secs(5), "rows never left the viewport");
			slots.tick(now);
			let plan = slots.plan();
			slots.commit(plan, Delivered::All);
		}
		let before = history(&slots);
		slots.finalize(id);
		slots.resize(16, 6);

		let plan = slots.plan();
		assert!(!plan.rebuild(), "height-only resize preserves the native-history epoch");
		slots.commit(plan, Delivered::All);
		assert!(
			history(&slots).starts_with(&before),
			"already-delivered history remains an exact prefix"
		);
	}

	#[test]
	fn committed_rows_retain_semantic_styles_and_links_across_rebuilds() {
		let foreground = Color::Rgb(0x12, 0x34, 0x56);
		let background = Color::Rgb(0x21, 0x43, 0x65);
		let link = "https://example.test/committed";
		let expected = Style::new()
			.fg(foreground)
			.bg(background)
			.bold()
			.underline()
			.link(link);
		let content = || {
			TextLeaf::new()
				.text("colored")
				.with(Prop::Fg, foreground)
				.with(Prop::Bg, background)
				.with(Prop::Bold, true)
				.with(Prop::Underline, true)
				.with(Prop::Href, link)
		};
		let mut slots = Slots::new(12, 2, ResizePolicy::Rebuild);
		let id = slots.open(Mode::Mutable);
		slots.set(id, content());
		slots.finalize(id);

		let initial = slots.plan();
		let styled = initial
			.rows()
			.iter()
			.find(|row| row.logical().text().contains("colored"))
			.expect("styled row is staged");
		assert_eq!(styled.frame().cell(0, 0).style(), expected);
		assert_eq!(
			styled
				.logical()
				.rich
				.row_runs(0)
				.next()
				.expect("styled run")
				.0,
			expected
		);
		assert!(!styled.logical().text().contains('\x1b'), "cached text remains escape-free");
		slots.commit(initial, Delivered::All);

		for width in [24, 8, 12] {
			slots.resize(width, 2);
			let replay = slots.plan();
			assert!(replay.rebuild());
			let styled = replay
				.rows()
				.iter()
				.find(|row| row.logical().text().contains("colored"))
				.expect("styled row survives replay");
			assert_eq!(
				styled.frame().cell(0, 0).style(),
				expected,
				"semantic style changed at width {width}",
			);
			slots.commit(replay, Delivered::All);
		}
	}

	#[test]
	fn discarded_block_writes_nothing_and_unblocks_the_frontier() {
		let mut slots = Slots::new(16, 2, ResizePolicy::Rebuild);
		let a = slots.open(Mode::AppendOnly);
		let b = slots.open(Mode::AppendOnly);
		let c = slots.open(Mode::AppendOnly);
		slots.append(a, "a-row\n");
		slots.finalize(a);
		slots.append(b, "b-row\n");
		slots.discard(b);
		assert_eq!(slots.state(b), BlockState::Committed);
		slots.append(c, "c-row\n");
		slots.finalize(c);

		let plan = slots.plan();
		assert_eq!(
			plan
				.rows()
				.iter()
				.map(|row| row.logical().text().to_owned())
				.collect::<Vec<_>>(),
			["a-row", "c-row"],
		);
		slots.commit(plan, Delivered::All);
		assert_eq!(history(&slots), [(a.get(), "a-row".to_owned()), (c.get(), "c-row".to_owned())]);
		assert_eq!(slots.state(c), BlockState::Committed);
	}

	#[test]
	fn discarding_a_partly_emitted_stream_keeps_exactly_the_emitted_prefix() {
		let mut slots = Slots::new(16, 2, ResizePolicy::Rebuild);
		let id = slots.open(Mode::AppendOnly);
		slots.append(id, "one\ntwo\nthree\nfour\n");
		let mut now = Duration::ZERO;
		while slots.emitted(id) == 0 {
			now += anim::FRAME + Duration::from_millis(1);
			assert!(now < Duration::from_secs(5), "rows never left the viewport");
			slots.tick(now);
			let plan = slots.plan();
			slots.commit(plan, Delivered::All);
		}
		let emitted = slots.emitted(id);
		let before = history(&slots);
		slots.discard(id);
		assert_eq!(slots.state(id), BlockState::Committed);
		let plan = slots.plan();
		assert!(plan.rows().is_empty(), "a discarded stream stages no more rows");
		slots.commit(plan, Delivered::All);
		assert_eq!(history(&slots), before);
		assert_eq!(slots.emitted(id), emitted);
	}
}
