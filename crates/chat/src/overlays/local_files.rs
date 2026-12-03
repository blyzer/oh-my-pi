//! `/local` picker: lists the session's regular `local://` files. Enter hands
//! the exact name of the chosen file to the host, which opens it in `$EDITOR`.

use omp_core::{Str, sf};
use omp_tui::{Frame, Key, Size, Ui, UiContext, dom};

use super::{Panel, PanelAnchor, PanelEvent, services::LocalFile};

/// Overlay id reported through `HostCommand::Overlay`.
pub const ID: &str = "local-files";

/// Modal list of the session's `local://` files.
pub struct LocalFiles {
	files:    Vec<LocalFile>,
	selected: usize,
	ui:       Ui,
	ctx:      UiContext,
	width:    u16,
}

impl LocalFiles {
	/// Opens the picker over `files`, listed in display order.
	#[must_use]
	pub fn new(files: Vec<LocalFile>, ctx: &UiContext) -> Self {
		let mut panel = Self {
			files,
			selected: 0,
			ui: Ui::from_root(dom! { <col/> }, 80, ctx.clone()),
			ctx: ctx.clone(),
			width: 80,
		};
		panel.rebuild();
		panel
	}

	fn step(&mut self, delta: isize) {
		let count = self.files.len() as isize;
		if count > 0 {
			self.selected = (self.selected as isize + delta).rem_euclid(count) as usize;
			self.rebuild();
		}
	}

	fn rebuild(&mut self) {
		let rows = self
			.files
			.iter()
			.enumerate()
			.map(|(index, file)| {
				let name = Str::new(file.name.to_string_lossy().into_owned());
				(index == self.selected, name, sf!("{} bytes", file.size))
			})
			.collect::<Vec<_>>();
		let title = Str::new_static("Local files");
		let tree = dom! {
			<box border=round title={title} pad-x=1>
				<col>
					for (selected, name, size) in rows {
						<row>
							if selected { <icon name="cursor" fg=accent/> } else { <pre>{"  "}</pre> }
							<pre fg={if selected { "accent" } else { "fg" }}>{name}</pre>
							<pre fg=muted>{"  "}{size}</pre>
						</row>
					}
					<text fg=muted>{"↑/↓ select · Enter open in $EDITOR · Esc cancel"}</text>
				</col>
			</box>
		};
		self.ui = Ui::from_root(tree, self.width, self.ctx.clone());
	}
}

impl Panel for LocalFiles {
	fn id(&self) -> &'static str {
		ID
	}

	fn anchor(&self) -> PanelAnchor {
		PanelAnchor::Center
	}

	fn key(&mut self, key: Key) -> PanelEvent {
		match key {
			Key::Esc | Key::Ctrl('c') => PanelEvent::Close,
			Key::Up => {
				self.step(-1);
				PanelEvent::Consumed
			},
			Key::Down => {
				self.step(1);
				PanelEvent::Consumed
			},
			// The exact name travels to the host, so a non-UTF-8 file opens by its own bytes.
			Key::Enter => match self.files.get(self.selected) {
				Some(file) => PanelEvent::OpenLocal { name: file.name.clone() },
				None => PanelEvent::Close,
			},
			_ => PanelEvent::Consumed,
		}
	}

	fn paste(&mut self, _text: &str) -> PanelEvent {
		// Modal: a paste must not leak into the hidden composer.
		PanelEvent::Consumed
	}

	fn frame(&mut self, viewport: Size) -> &Frame {
		if self.width != viewport.width {
			self.width = viewport.width;
			self.rebuild();
		}
		self.ui.frame()
	}
}

#[cfg(all(test, unix))]
mod tests {
	use std::{
		ffi::{OsStr, OsString},
		os::unix::ffi::OsStrExt,
	};

	use super::*;

	fn file(name: &[u8], size: u64) -> LocalFile {
		LocalFile { name: OsString::from(OsStr::from_bytes(name)), size }
	}

	#[test]
	fn enter_hands_the_exact_name_of_the_highlighted_file_to_the_host() {
		let files = vec![file(b"a.md", 1), file(b"caf\xff.txt", 2)];
		let mut panel = LocalFiles::new(files, &UiContext::default());
		panel.key(Key::Down);
		assert_eq!(panel.key(Key::Enter), PanelEvent::OpenLocal {
			name: OsString::from(OsStr::from_bytes(b"caf\xff.txt")),
		});
	}

	#[test]
	fn esc_closes_and_an_empty_list_closes_on_enter() {
		let mut panel = LocalFiles::new(Vec::new(), &UiContext::default());
		assert_eq!(panel.key(Key::Enter), PanelEvent::Close);
		assert_eq!(panel.key(Key::Esc), PanelEvent::Close);
	}

	#[test]
	fn selection_wraps_around() {
		let files = vec![file(b"a", 0), file(b"b", 0)];
		let mut panel = LocalFiles::new(files, &UiContext::default());
		panel.key(Key::Up);
		assert_eq!(panel.key(Key::Enter), PanelEvent::OpenLocal { name: OsString::from("b") });
	}
}
