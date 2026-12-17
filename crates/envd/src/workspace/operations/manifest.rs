//! The snapshot manifest, `OMPWS3` (ADR 0073 D2): its layout, its writer and
//! its reader.
//!
//! After the magic comes a `u32` prefix count and the prefixes. Then each entry
//! is a length-prefixed path and a kind byte:
//!
//! - kind 0, a regular file: a `u32` mode masked to `0o7777` and a 32-byte
//!   hash;
//! - kind 1, a directory: no payload (D5);
//! - kind 2, a symbolic link: its raw target, length-prefixed (D3).
//!
//! Files and directories come in walk order, then links in walk order, so one
//! tree has one byte string. The input capture keeps `OMPWS2` and files only
//! (ADR 0040 Part D).

use std::{
	collections::BTreeSet,
	io::{Cursor, Read, Write},
};

use omp_core::{Str, sf};

use super::{
	ISOLATION_OWNER_FILE, MAX_MANIFEST_BYTES, WorkspaceGenerationError, WorkspaceOperationError,
	invalid_manifest, normalize_relative, read_string, read_u32, write_bytes, write_u32,
};

/// Magic of a snapshot manifest. A binary that writes it refuses every other
/// magic, `OMPWS2` included (ADR 0073 D7).
pub(super) const SNAPSHOT_MAGIC: &[u8; 7] = b"OMPWS3\0";
const FILE_KIND: u8 = 0;
const DIRECTORY_KIND: u8 = 1;
const SYMLINK_KIND: u8 = 2;

/// What one manifest entry records (ADR 0073 D2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Kind {
	/// A regular file, with its permission bits and content hash.
	File { mode: u32, hash: [u8; 32] },
	/// A directory with no payload. Only leaves are recorded (D5).
	Directory,
	/// A symbolic link, with its raw target (D3).
	Symlink { target: Vec<u8> },
}

/// One entry of a snapshot manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Entry {
	pub(super) path: Str,
	pub(super) kind: Kind,
}

/// A decoded snapshot manifest: its prefixes and its entries in written order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Tree {
	pub(super) prefixes: Vec<Str>,
	pub(super) entries:  Vec<Entry>,
}

/// Writes manifest bytes and refuses to pass `bound`.
pub(super) struct Writer<W> {
	out:     W,
	written: u64,
	bound:   u64,
}

impl<W: Write> Writer<W> {
	/// Starts a manifest with its magic and its prefixes.
	fn start(out: W, prefixes: &[Str], bound: u64) -> Result<Self, WorkspaceOperationError> {
		let mut writer = Self { out, written: 0, bound };
		writer.put(SNAPSHOT_MAGIC)?;
		let mut count = Vec::new();
		write_u32(&mut count, prefixes.len())?;
		writer.put(&count)?;
		for prefix in prefixes {
			let mut record = Vec::new();
			write_bytes(&mut record, prefix.as_bytes())?;
			writer.put(&record)?;
		}
		Ok(writer)
	}

	fn put(&mut self, bytes: &[u8]) -> Result<(), WorkspaceOperationError> {
		self.written = self.written.saturating_add(bytes.len() as u64);
		if self.written > self.bound {
			return Err(WorkspaceOperationError::InvalidGeneration(
				WorkspaceGenerationError::ManifestTooLarge,
			));
		}
		self.out.write_all(bytes)?;
		Ok(())
	}

	/// Writes one entry: its path, its kind byte and its payload.
	fn entry(&mut self, path: &str, kind: &Kind) -> Result<(), WorkspaceOperationError> {
		let mut record = Vec::new();
		write_bytes(&mut record, path.as_bytes())?;
		match kind {
			Kind::File { mode, hash } => {
				record.push(FILE_KIND);
				record.extend_from_slice(&mode.to_be_bytes());
				record.extend_from_slice(hash);
			},
			Kind::Directory => record.push(DIRECTORY_KIND),
			Kind::Symlink { target } => {
				record.push(SYMLINK_KIND);
				write_bytes(&mut record, target)?;
			},
		}
		self.put(&record)
	}
}

/// Writes a whole tree in its written order, as the view base is written (D3).
pub(super) fn encode_tree<W: Write>(
	out: W,
	tree: &Tree,
	bound: u64,
) -> Result<W, WorkspaceOperationError> {
	let mut writer = Writer::start(out, &tree.prefixes, bound)?;
	for entry in &tree.entries {
		writer.entry(entry.path.as_str(), &entry.kind)?;
	}
	Ok(writer.out)
}

/// Records one snapshot walk into a manifest (ADR 0073 D2, D5).
///
/// The walk calls [Recorder::enter] for every entry it visits, selected or not.
/// A directory is a leaf exactly when the next visited entry is not beneath it,
/// so the directory waits until that entry arrives. Files are written as the
/// walk visits them. Links wait for [Recorder::finish], so they follow every
/// file and directory, because classifying a link needs every link (D3).
pub(super) struct Recorder<W> {
	writer:  Writer<W>,
	/// The last selected directory, until the walk shows what follows it.
	pending: Option<String>,
	links:   Vec<(String, Vec<u8>)>,
}

impl<W: Write> Recorder<W> {
	/// Starts a recorder with the snapshot's prefixes.
	pub(super) fn start(out: W, prefixes: &[Str]) -> Result<Self, WorkspaceOperationError> {
		Ok(Self {
			writer:  Writer::start(out, prefixes, MAX_MANIFEST_BYTES)?,
			pending: None,
			links:   Vec::new(),
		})
	}

	/// Called for every visited entry, in walk order, before its own record.
	pub(super) fn enter(&mut self, relative: &str) -> Result<(), WorkspaceOperationError> {
		if let Some(directory) = self.pending.take() {
			if !is_beneath(relative, &directory) {
				self.writer.entry(&directory, &Kind::Directory)?;
			}
		}
		Ok(())
	}

	/// Notes a directory. It is recorded only if it is selected and the next
	/// entry is not beneath it.
	pub(super) fn directory(&mut self, relative: &str, selected: bool) {
		if selected {
			self.pending = Some(relative.to_owned());
		}
	}

	/// Records a selected regular file.
	pub(super) fn file(
		&mut self,
		relative: &str,
		mode: u32,
		hash: [u8; 32],
	) -> Result<(), WorkspaceOperationError> {
		self.writer.entry(relative, &Kind::File { mode, hash })
	}

	/// Holds a selected link until the walk ends. An empty target cannot be
	/// represented, so the link is left out.
	pub(super) fn link(&mut self, relative: &str, target: Vec<u8>) {
		if target.is_empty() {
			tracing::warn!(
				path = %relative,
				"symlink has an empty target; leaving it out of the snapshot manifest"
			);
		} else {
			self.links.push((relative.to_owned(), target));
		}
	}

	/// Writes the held directory and the links, and returns the output.
	pub(super) fn finish(mut self) -> Result<W, WorkspaceOperationError> {
		if let Some(directory) = self.pending.take() {
			self.writer.entry(&directory, &Kind::Directory)?;
		}
		for (path, target) in std::mem::take(&mut self.links) {
			self.writer.entry(&path, &Kind::Symlink { target })?;
		}
		Ok(self.writer.out)
	}
}

fn is_beneath(path: &str, directory: &str) -> bool {
	path
		.strip_prefix(directory)
		.is_some_and(|rest| rest.starts_with('/'))
}

/// The base of an isolated view (ADR 0073 D3): the snapshot without the
/// reserved name and without the links the view omits. Where a view does not
/// replay leaf directories and links (D9), it drops those too.
pub(super) fn view_base(tree: &Tree, omitted: &BTreeSet<String>) -> Tree {
	let replayed = cfg!(unix);
	let entries = tree
		.entries
		.iter()
		.filter(|entry| {
			if entry.path.as_str() == ISOLATION_OWNER_FILE {
				return false;
			}
			match entry.kind {
				Kind::File { .. } => true,
				Kind::Directory => replayed,
				Kind::Symlink { .. } => replayed && !omitted.contains(entry.path.as_str()),
			}
		})
		.cloned()
		.collect();
	Tree { prefixes: tree.prefixes.clone(), entries }
}

/// Reads a snapshot manifest, refusing every shape no writer produces (D2, D4).
pub(super) fn parse_tree(bytes: &[u8]) -> Result<Tree, WorkspaceOperationError> {
	parse_tree_within(bytes, MAX_MANIFEST_BYTES)
}

fn parse_tree_within(bytes: &[u8], bound: u64) -> Result<Tree, WorkspaceOperationError> {
	if bytes.len() as u64 > bound {
		return Err(WorkspaceOperationError::InvalidGeneration(
			WorkspaceGenerationError::ManifestTooLarge,
		));
	}
	let mut input = Cursor::new(bytes);
	let mut magic = [0_u8; SNAPSHOT_MAGIC.len()];
	input.read_exact(&mut magic).map_err(invalid_manifest)?;
	if &magic != SNAPSHOT_MAGIC {
		return Err(WorkspaceOperationError::InvalidGeneration(
			WorkspaceGenerationError::ManifestMagicMismatch,
		));
	}
	let prefix_count = read_u32(&mut input)?;
	if u64::from(prefix_count) > (bytes.len() as u64).saturating_sub(input.position()) / 4 {
		return Err(WorkspaceOperationError::InvalidGeneration(
			WorkspaceGenerationError::ManifestPrefixCountOverflow,
		));
	}
	let mut prefixes = Vec::with_capacity(prefix_count as usize);
	for _ in 0..prefix_count {
		let prefix = Str::from(read_string(&mut input)?);
		if normalize_relative(prefix.as_str())? != prefix {
			return Err(WorkspaceOperationError::InvalidGeneration(
				WorkspaceGenerationError::ManifestPrefixNotCanonical,
			));
		}
		prefixes.push(prefix);
	}
	if !prefixes.windows(2).all(|pair| pair[0] < pair[1]) {
		return Err(WorkspaceOperationError::InvalidGeneration(
			WorkspaceGenerationError::ManifestPrefixesUnsorted,
		));
	}
	let mut entries = Vec::new();
	while input.position() < bytes.len() as u64 {
		let path = Str::from(read_string(&mut input)?);
		if normalize_relative(path.as_str())? != path {
			return Err(WorkspaceOperationError::InvalidGeneration(
				WorkspaceGenerationError::ManifestPathNotCanonical,
			));
		}
		let mut kind = [0_u8; 1];
		input.read_exact(&mut kind).map_err(invalid_manifest)?;
		let kind = match kind[0] {
			FILE_KIND => {
				let mode = read_u32(&mut input)?;
				if mode & !0o7777 != 0 {
					return Err(WorkspaceOperationError::InvalidGeneration(
						WorkspaceGenerationError::ManifestModeInvalid,
					));
				}
				let mut hash = [0_u8; 32];
				input.read_exact(&mut hash).map_err(invalid_manifest)?;
				Kind::File { mode, hash }
			},
			DIRECTORY_KIND => Kind::Directory,
			SYMLINK_KIND => {
				let target = read_field(&mut input)?;
				if target.is_empty() {
					return Err(WorkspaceOperationError::InvalidGeneration(
						WorkspaceGenerationError::ManifestLinkTargetEmpty,
					));
				}
				if target.contains(&0) {
					return Err(WorkspaceOperationError::InvalidGeneration(
						WorkspaceGenerationError::ManifestLinkTargetNul,
					));
				}
				Kind::Symlink { target }
			},
			_ => {
				return Err(WorkspaceOperationError::InvalidGeneration(
					WorkspaceGenerationError::ManifestEntryKindUnknown,
				));
			},
		};
		entries.push(Entry { path, kind });
		if input.position() > bound {
			return Err(WorkspaceOperationError::InvalidGeneration(
				WorkspaceGenerationError::ManifestTooLarge,
			));
		}
	}
	check_tree(&entries)?;
	Ok(Tree { prefixes, entries })
}

/// Rejects a duplicate path, and a file or link with another entry beneath it:
/// no walk can produce either, and a view could not replay them (D4).
fn check_tree(entries: &[Entry]) -> Result<(), WorkspaceOperationError> {
	let paths: BTreeSet<String> = entries.iter().map(|entry| entry.path.to_string()).collect();
	if paths.len() != entries.len() {
		return Err(WorkspaceOperationError::InvalidGeneration(
			WorkspaceGenerationError::DuplicateManifestPath,
		));
	}
	for entry in entries {
		if matches!(entry.kind, Kind::Directory) {
			continue;
		}
		let beneath = format!("{}/", entry.path.as_str());
		if paths
			.range(beneath.clone()..)
			.next()
			.is_some_and(|other| other.starts_with(&beneath))
		{
			return Err(WorkspaceOperationError::InvalidGeneration(
				WorkspaceGenerationError::ManifestEntryBeneath,
			));
		}
	}
	Ok(())
}

/// Reads a length-prefixed field of raw bytes, bounded like a path.
fn read_field(input: &mut impl Read) -> Result<Vec<u8>, WorkspaceOperationError> {
	let length = read_u32(input)? as usize;
	if length > MAX_MANIFEST_BYTES as usize {
		return Err(WorkspaceOperationError::InvalidGeneration(
			WorkspaceGenerationError::ManifestFieldTooLarge,
		));
	}
	let mut bytes = vec![0_u8; length];
	input.read_exact(&mut bytes).map_err(invalid_manifest)?;
	Ok(bytes)
}

#[cfg(test)]
mod tests {
	use std::collections::BTreeSet;

	use omp_core::Str;

	use super::{
		Entry, Kind, Recorder, Tree, encode_tree, parse_tree, parse_tree_within, view_base,
	};
	use crate::workspace::operations::MAX_MANIFEST_BYTES;

	fn s(text: &str) -> Str {
		Str::from(text.to_owned())
	}

	fn entry(path: &str, kind: Kind) -> Entry {
		Entry { path: s(path), kind }
	}

	fn file(path: &str) -> Entry {
		entry(path, Kind::File { mode: 0o644, hash: [7; 32] })
	}

	fn tree(entries: Vec<Entry>) -> Tree {
		Tree { prefixes: Vec::new(), entries }
	}

	fn encoded(tree: &Tree) -> Vec<u8> {
		encode_tree(Vec::new(), tree, MAX_MANIFEST_BYTES).expect("encode")
	}

	fn refusal(bytes: &[u8]) -> String {
		parse_tree(bytes)
			.expect_err("the manifest must be refused")
			.to_string()
	}

	#[test]
	fn a_tree_round_trips_through_its_bytes() {
		let sample = Tree {
			prefixes: vec![s("src")],
			entries:  vec![
				file(".gitignore"),
				entry("empty", Kind::Directory),
				entry("link", Kind::Symlink { target: b"src/a.txt".to_vec() }),
			],
		};
		assert_eq!(parse_tree(&encoded(&sample)).expect("round trip"), sample);
	}

	#[test]
	fn a_directory_may_hold_entries_beneath_it() {
		let bytes = encoded(&tree(vec![entry("d", Kind::Directory), file("d/f")]));
		assert!(parse_tree(&bytes).is_ok());
	}

	#[test]
	fn an_ompws2_manifest_is_refused_with_magic_mismatch() {
		let mut bytes = b"OMPWS2\0".to_vec();
		bytes.extend_from_slice(&0_u32.to_be_bytes());
		assert!(refusal(&bytes).contains("manifest magic mismatch"));
	}

	#[test]
	fn a_truncated_manifest_is_refused() {
		let bytes = encoded(&tree(vec![entry("link", Kind::Symlink { target: b"a".to_vec() })]));
		assert!(parse_tree(&bytes[..bytes.len() - 1]).is_err());
		assert!(parse_tree(&bytes[..7]).is_err(), "a magic without a prefix count");
	}

	#[test]
	fn a_manifest_past_the_size_bound_is_refused() {
		let sample = tree(vec![file("a"), file("b")]);
		let bytes = encoded(&sample);
		let writing = encode_tree(Vec::new(), &sample, 16).expect_err("the writer is bounded");
		assert!(writing.to_string().contains("exceeds size bound"));
		let reading =
			parse_tree_within(&bytes, bytes.len() as u64 - 1).expect_err("the reader is bounded");
		assert!(reading.to_string().contains("exceeds size bound"));
	}

	#[test]
	fn an_unknown_kind_is_refused() {
		let mut bytes = b"OMPWS3\0".to_vec();
		bytes.extend_from_slice(&0_u32.to_be_bytes());
		bytes.extend_from_slice(&1_u32.to_be_bytes());
		bytes.extend_from_slice(b"a");
		bytes.push(9);
		assert!(refusal(&bytes).contains("manifest entry kind is unknown"));
	}

	#[test]
	fn an_empty_or_nul_link_target_is_refused() {
		let empty = encoded(&tree(vec![entry("l", Kind::Symlink { target: Vec::new() })]));
		assert!(refusal(&empty).contains("link target is empty"));
		let nul = encoded(&tree(vec![entry("l", Kind::Symlink { target: b"a\0b".to_vec() })]));
		assert!(refusal(&nul).contains("link target contains NUL"));
	}

	#[test]
	fn a_file_or_link_with_an_entry_beneath_it_is_refused() {
		let file_parent = encoded(&tree(vec![file("a"), file("a/b")]));
		assert!(refusal(&file_parent).contains("another entry beneath it"));
		let link_parent =
			encoded(&tree(vec![entry("l", Kind::Symlink { target: b"x".to_vec() }), file("l/x")]));
		assert!(refusal(&link_parent).contains("another entry beneath it"));
	}

	#[test]
	fn a_duplicate_path_is_refused_whatever_its_kinds() {
		let bytes = encoded(&tree(vec![file("a"), entry("a", Kind::Directory)]));
		assert!(refusal(&bytes).contains("duplicate manifest path"));
	}

	#[test]
	fn a_leaf_directory_is_recorded_and_an_occupied_one_is_not() {
		let mut recorder = Recorder::start(Vec::new(), &[]).expect("start");
		recorder.enter("empty").expect("enter");
		recorder.directory("empty", true);
		recorder.enter("d").expect("enter");
		recorder.directory("d", true);
		recorder.enter("d/f.txt").expect("enter");
		recorder.file("d/f.txt", 0o644, [2; 32]).expect("file");
		let bytes = recorder.finish().expect("finish");
		let recorded = parse_tree(&bytes).expect("parse");
		assert_eq!(recorded.entries, [
			entry("empty", Kind::Directory),
			entry("d/f.txt", Kind::File { mode: 0o644, hash: [2; 32] })
		]);
	}

	#[test]
	fn a_directory_holding_only_an_omitted_link_is_not_a_leaf() {
		let mut recorder = Recorder::start(Vec::new(), &[]).expect("start");
		recorder.enter("d").expect("enter");
		recorder.directory("d", true);
		recorder.enter("d/l").expect("enter");
		recorder.link("d/l", b"/abs".to_vec());
		let recorded = parse_tree(&recorder.finish().expect("finish")).expect("parse");
		assert_eq!(recorded.entries, [entry("d/l", Kind::Symlink { target: b"/abs".to_vec() })]);
	}

	#[test]
	fn links_are_written_after_the_files_and_directories_they_sit_among() {
		let mut recorder = Recorder::start(Vec::new(), &[]).expect("start");
		recorder.enter("a-link").expect("enter");
		recorder.link("a-link", b"b".to_vec());
		recorder.enter("b").expect("enter");
		recorder.file("b", 0o644, [3; 32]).expect("file");
		recorder.enter("c").expect("enter");
		recorder.directory("c", true);
		let recorded = parse_tree(&recorder.finish().expect("finish")).expect("parse");
		let paths: Vec<&str> = recorded
			.entries
			.iter()
			.map(|entry| entry.path.as_str())
			.collect();
		assert_eq!(paths, ["b", "c", "a-link"]);
	}

	#[test]
	fn an_empty_link_target_is_left_out_of_the_recording() {
		let mut recorder = Recorder::start(Vec::new(), &[]).expect("start");
		recorder.enter("e").expect("enter");
		recorder.link("e", Vec::new());
		let recorded = parse_tree(&recorder.finish().expect("finish")).expect("parse");
		assert!(recorded.entries.is_empty());
	}

	#[cfg(unix)]
	#[test]
	fn the_view_base_drops_the_reserved_name_and_the_omitted_links() {
		let sample = tree(vec![
			file("a"),
			file(super::super::ISOLATION_OWNER_FILE),
			entry("d", Kind::Directory),
			entry("kept", Kind::Symlink { target: b"a".to_vec() }),
			entry("gone", Kind::Symlink { target: b"/abs".to_vec() }),
		]);
		let omitted = BTreeSet::from(["gone".to_owned()]);
		let base = view_base(&sample, &omitted);
		let paths: Vec<&str> = base
			.entries
			.iter()
			.map(|entry| entry.path.as_str())
			.collect();
		assert_eq!(paths, ["a", "d", "kept"]);
	}
}
