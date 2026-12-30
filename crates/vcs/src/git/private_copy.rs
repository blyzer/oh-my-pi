//! Copy hostile Git files through directory descriptors, never through paths
//! resolved a second time. Destinations belong to omp, not the phase.
use std::{ffi::CStr, fs, io::{self, Read}, path::Path};
use rustix::{fd::OwnedFd, fs::{open, openat, Dir, Mode, OFlags}};
use super::{PrivateError, Result, at, UNFINISHED};

const DIRECTORY: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);
const FILE: OFlags = OFlags::RDONLY.union(OFlags::NOFOLLOW).union(OFlags::NONBLOCK).union(OFlags::CLOEXEC);
/// Total copied bytes, including sparse files. No phase may fill the host disk.
const COPY_BYTES: u64 = 512 * 1024 * 1024;
const COPY_ENTRIES: usize = 100_000;

struct Budget { bytes: u64, entries: usize }
impl Budget {
    fn entry(&mut self) -> Result<()> {
        self.entries = self.entries.checked_sub(1).ok_or(PrivateError::Unsupported { what: "the phase left too many Git files" })?;
        Ok(())
    }
}

pub(super) fn snapshot(from: &Path, to: &Path) -> Result<()> {
    let root = open(from, DIRECTORY, Mode::empty()).map_err(|e| at(from)(e.into()))?;
    let mut budget = Budget { bytes: COPY_BYTES, entries: COPY_ENTRIES };
    for step in UNFINISHED {
        match openat(&root, step, FILE, Mode::empty()) {
            Ok(_) => return Err(PrivateError::Unfinished { step }),
            Err(rustix::io::Errno::NOENT) => {},
            Err(e) => return Err(at(from)(e.into())),
        }
    }
    // No paths supplied by the phase ever enter an open() call below this point.
    copy_file(&root, c"HEAD", &to.join("HEAD"), &mut budget)?;
    if let Some(refs) = directory(&root, c"refs", from)? {
        copy_refs(&refs, &to.join("refs"), 0, &mut budget)?;
    }
    for name in [c"packed-refs", c"index"] {
        copy_file(&root, name, &to.join(name.to_str().expect("constant")), &mut budget)?;
    }
    for name in names(&root, from, &mut budget)? {
        if name.to_bytes().starts_with(b"sharedindex.") {
            copy_file(&root, &name, &to.join(name.to_str().map_err(|_| PrivateError::Unreadable)?), &mut budget)?;
        }
    }
    if let Some(lfs) = directory(&root, c"lfs", from)? {
        if let Some(objects) = directory(&lfs, c"objects", from)? {
            if !names(&objects, from, &mut budget)?.is_empty() {
                return Err(PrivateError::Unsupported { what: "the phase stored files for Git LFS" });
            }
        }
    }
    if let Some(objects) = directory(&root, c"objects", from)? {
        // Loose objects first; a pack made concurrently can replace them safely.
        for name in names(&objects, from, &mut budget)? {
            let bytes = name.to_bytes();
            if bytes.len() != 2 || !bytes.iter().all(u8::is_ascii_hexdigit) { continue; }
            if let Some(bucket) = directory(&objects, &name, from)? {
                let into = to.join("objects").join(name.to_str().map_err(|_| PrivateError::Unreadable)?);
                fs::create_dir_all(&into).map_err(at(&into))?;
                for item in names(&bucket, from, &mut budget)? {
                    if item.to_bytes().iter().all(u8::is_ascii_hexdigit) {
                        copy_file(&bucket, &item, &into.join(item.to_str().map_err(|_| PrivateError::Unreadable)?), &mut budget)?;
                    }
                }
            }
        }
        if let Some(pack) = directory(&objects, c"pack", from)? {
            for name in names(&pack, from, &mut budget)? {
                let bytes = name.to_bytes();
                if bytes.starts_with(b"pack-") && (bytes.ends_with(b".pack") || bytes.ends_with(b".idx")) {
                    copy_file(&pack, &name, &to.join("objects/pack").join(name.to_str().map_err(|_| PrivateError::Unreadable)?), &mut budget)?;
                }
            }
        }
    }
    Ok(())
}

fn directory(parent: &OwnedFd, name: &CStr, shown: &Path) -> Result<Option<OwnedFd>> {
    match openat(parent, name, DIRECTORY, Mode::empty()) {
        Ok(fd) => Ok(Some(fd)),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(error) => Err(at(shown)(error.into())),
    }
}

fn names(parent: &OwnedFd, shown: &Path, budget: &mut Budget) -> Result<Vec<std::ffi::CString>> {
    let mut entries = Dir::read_from(parent).map_err(|e| at(shown)(e.into()))?;
    let mut names = Vec::new();
    while let Some(entry) = entries.read() {
        let entry = entry.map_err(|e| at(shown)(e.into()))?;
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." { continue; }
        budget.entry()?;
        names.push(name.to_owned());
    }
    Ok(names)
}

fn copy_refs(parent: &OwnedFd, to: &Path, depth: usize, budget: &mut Budget) -> Result<()> {
    if depth > 256 { return Err(PrivateError::Unreadable); }
    for name in names(parent, to, budget)? {
        if name.to_bytes().ends_with(b".lock") { continue; }
        let into = to.join(name.to_str().map_err(|_| PrivateError::Unreadable)?);
        // Open the child once. A replaced directory cannot redirect this descriptor.
        let fd = match openat(parent, &name, FILE, Mode::empty()) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => continue,
            Err(error) => return Err(at(&into)(error.into())),
        };
        let file = fs::File::from(fd);
        if file.metadata().map_err(at(&into))?.is_dir() {
            fs::create_dir_all(&into).map_err(at(&into))?;
            let fd: OwnedFd = file.into();
            copy_refs(&fd, &into, depth + 1, budget)?;
        } else {
            copy_open(file, &into, budget)?;
        }
    }
    Ok(())
}

fn copy_file(parent: &OwnedFd, name: &CStr, to: &Path, budget: &mut Budget) -> Result<()> {
    match openat(parent, name, FILE, Mode::empty()) {
        Ok(fd) => copy_open(fs::File::from(fd), to, budget),
        Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(at(to)(error.into())),
    }
}

fn copy_open(file: fs::File, to: &Path, budget: &mut Budget) -> Result<()> {
    let metadata = file.metadata().map_err(at(to))?;
    if !metadata.is_file() { return Err(at(to)(io::Error::other("it is not a regular file"))); }
    budget.bytes = budget.bytes.checked_sub(metadata.len()).ok_or(PrivateError::Unsupported { what: "the phase left more than 512 MiB of Git data" })?;
    let mut target = fs::File::create(to).map_err(at(to))?;
    io::copy(&mut file.take(metadata.len()), &mut target).map_err(at(to))?;
    Ok(())
}
