//! Append-only files of events beside a run journal (ADR 0053 D6-G13 item 9).
//!
//! A line is `<version> <digest> <digest of the line before> <json>`. The
//! first digest covers the rest of the line, the run and the kind of file, so a
//! line shows its own damage and does not verify in the file of another run. It
//! shows damage and not forgery.

use std::{
	fs::{File, OpenOptions},
	io::{self, Read as _, Write as _},
	path::PathBuf,
};

use omp_core::{Hash32, Ulid};
use serde::{Serialize, de::DeserializeOwned};
use thiserror::Error;

const VERSION: u32 = 1;
const DOMAIN: &str = "omp.adw.evidence-line.v1";
/// No real file comes near this. It bounds what one read can take.
const MAX_FILE: u64 = 64 << 20;

/// Why a file of events could not be read or extended.
#[derive(Debug, Error)]
pub enum LineError {
	/// The file could not be accessed.
	#[error("an evidence file of the run could not be accessed")]
	Io(#[from] io::Error),
	/// An event could not be written as JSON.
	#[error("an evidence event could not be encoded")]
	Json(#[from] serde_json::Error),
	/// A newer build wrote a line.
	#[error("an evidence file of the run was written by a newer omp")]
	Newer,
}

/// The events of a file.
pub struct Lines<T> {
	/// The events whose own digest matches, in file order.
	pub events:  Vec<T>,
	/// Lines that do not verify, or that do not follow the line before them.
	pub damaged: usize,
	/// Whether the last line verifies.
	pub last_ok: bool,
}

impl<T> Default for Lines<T> {
	fn default() -> Self {
		Self { events: Vec::new(), damaged: 0, last_ok: true }
	}
}

/// One file of events.
pub struct LineFile {
	pub path:   PathBuf,
	pub run:    Ulid,
	/// The kind of file, which the digests cover.
	pub what:   &'static str,
	/// Whether the first line is something else, checked elsewhere.
	pub headed: bool,
}

impl LineFile {
	fn digest(&self, before: &Hash32, json: &[u8]) -> Hash32 {
		let mut bytes = format!("{DOMAIN}\n{}\n{}\n{VERSION}\n", self.what, self.run).into_bytes();
		bytes.extend_from_slice(before.as_bytes());
		bytes.extend_from_slice(json);
		Hash32::sum(bytes)
	}

	/// The bytes of the file, or `None` when there is no file.
	fn bytes(&self) -> io::Result<Option<Vec<u8>>> {
		let mut options = OpenOptions::new();
		options.read(true);
		no_follow(&mut options);
		let file = match options.open(&self.path) {
			Ok(file) => file,
			Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
			Err(error) => return Err(error),
		};
		let mut bytes = Vec::new();
		if file.take(MAX_FILE + 1).read_to_end(&mut bytes)? as u64 > MAX_FILE {
			return Err(io::ErrorKind::FileTooLarge.into());
		}
		Ok(Some(bytes))
	}

	/// Reads the events, or `None` when there is no file.
	pub fn read<T: DeserializeOwned>(&self) -> Result<Option<Lines<T>>, LineError> {
		let Some(bytes) = self.bytes()? else {
			return Ok(None);
		};
		let mut lines = Lines::default();
		let mut before = Hash32::sum([]);
		for (index, raw) in bytes.split_inclusive(|byte| *byte == b'\n').enumerate() {
			if index != 0 || !self.headed {
				lines.last_ok = false;
				if let Some((follows, json)) = self.verify(raw, &before)? {
					// The digest holds, so an event that this build cannot read is no
					// damage: a newer build wrote it.
					let event = serde_json::from_slice(json).map_err(|_| LineError::Newer)?;
					lines.events.push(event);
					lines.last_ok = true;
					lines.damaged += usize::from(!follows);
				} else {
					lines.damaged += 1;
				}
			}
			before = Hash32::sum(raw);
		}
		if bytes.is_empty() {
			lines.last_ok = false;
			lines.damaged = 1;
		}
		Ok(Some(lines))
	}

	/// The JSON of a line whose own digest matches, and whether it follows the
	/// line with the digest `before`.
	fn verify<'a>(
		&self,
		raw: &'a [u8],
		before: &Hash32,
	) -> Result<Option<(bool, &'a [u8])>, LineError> {
		let mut parts = raw.splitn(4, |byte| *byte == b' ');
		let version = parts
			.next()
			.and_then(|text| std::str::from_utf8(text).ok())
			.and_then(|text| text.parse::<u32>().ok());
		if version.is_some_and(|version| version > VERSION) {
			return Err(LineError::Newer);
		}
		let (Some(VERSION), Some(own), Some(named), Some(json)) =
			(version, parts.next().and_then(hash), parts.next().and_then(hash), parts.next())
		else {
			return Ok(None);
		};
		let Some(json) = json.strip_suffix(b"\n") else {
			return Ok(None);
		};
		Ok((own == self.digest(&named, json)).then_some((named == *before, json)))
	}

	/// Appends one event, synchronized to disk. The caller holds the lock of the
	/// run journal. A file without a head is created when it is absent.
	pub fn append<T: Serialize>(&self, event: &T) -> Result<(), LineError> {
		let json = serde_json::to_vec(event)?;
		let bytes = self.bytes()?;
		let mut options = OpenOptions::new();
		options.append(true);
		no_follow(&mut options);
		if bytes.is_none() && !self.headed {
			options.create_new(true);
		}
		let mut file = options.open(&self.path)?;
		let mut out = Vec::new();
		let mut last = bytes
			.as_deref()
			.and_then(|bytes| bytes.split_inclusive(|byte| *byte == b'\n').next_back())
			.unwrap_or_default()
			.to_vec();
		// A crash can leave a line without its end. It stays, as a damaged line.
		if last.last().is_some_and(|byte| *byte != b'\n') {
			last.push(b'\n');
			out.push(b'\n');
		}
		let before = Hash32::sum(&last);
		let own = self.digest(&before, &json);
		out.extend_from_slice(
			format!("{VERSION} {} {} ", own.to_hex().as_str(), before.to_hex().as_str()).as_bytes(),
		);
		out.extend_from_slice(&json);
		out.push(b'\n');
		file.write_all(&out)?;
		file.sync_all()?;
		if bytes.is_none()
			&& let Some(parent) = self.path.parent()
		{
			File::open(parent)?.sync_all()?;
		}
		Ok(())
	}
}

fn hash(hex: &[u8]) -> Option<Hash32> {
	let hex = std::str::from_utf8(hex).ok()?;
	crate::blob::BlobRef::parse_hex(hex, 0)
		.ok()
		.map(|reference| reference.hash)
}

/// Opens no symbolic link, and creates files for their owner only.
fn no_follow(options: &mut OpenOptions) {
	#[cfg(unix)]
	{
		use std::os::unix::fs::OpenOptionsExt as _;
		options
			.mode(0o600)
			.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
	}
	#[cfg(not(unix))]
	let _ = options;
}
