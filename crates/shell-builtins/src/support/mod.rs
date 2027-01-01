//! First-party support for GNU quoting, numeric and size parsers, filesystem
//! helpers, mode parsing, checksum engines, and platform probes.
//!
//! Behavior parity is defended by colocated tests.

#[cfg(unix)]
pub(crate) mod atomic_write;
pub(crate) mod backup;
pub(crate) mod basenc;
#[cfg(unix)]
pub(crate) mod bre;
pub(crate) mod checksum;
pub(crate) mod clap_ext;
pub(crate) mod entries;
pub(crate) mod fault;
#[cfg(unix)]
pub(crate) mod file_backup;
pub(crate) mod fsutil;
pub(crate) mod human;
pub(crate) mod line_ending;
#[cfg(unix)]
pub(crate) mod locale;
pub(crate) mod mode;
pub(crate) mod mounts;
pub(crate) mod num;
#[cfg(unix)]
pub(crate) mod openfile;
pub(crate) mod parse;
#[cfg(test)]
pub(crate) mod pause;
pub(crate) mod place;
pub(crate) mod posix;
#[cfg(unix)]
pub(crate) mod progress;
pub(crate) mod quote;
pub(crate) mod ranges;
pub(crate) mod safe_traversal;
pub(crate) mod sys;
pub(crate) mod version_cmp;
pub(crate) mod xattr;
