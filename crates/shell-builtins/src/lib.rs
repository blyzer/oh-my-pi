#![allow(
	clippy::style,
	clippy::complexity,
	clippy::perf,
	clippy::pedantic,
	clippy::nursery,
	reason = "shared builtin implementations use deliberate lint exceptions"
)]
//! In-process utility and process builtins for omp-shell.

mod cksum;
mod r#dyn;
mod factory;
pub mod graphics;
mod host;
mod proc_match;
mod proc_snapshot;
mod support;

mod b2sum;
mod base32;
mod base64;
mod basename;
mod cat;
#[cfg(unix)]
mod chmod;
mod cmp;
mod combine;
mod comm;
#[cfg(unix)]
mod cp;
mod cut;
mod date;
#[cfg(unix)]
mod dd;
mod diff;
mod dirname;
#[cfg(unix)]
mod errno;
#[cfg(all(test, unix))]
mod extra_builtin_tests;
mod fd;
mod find;
#[cfg(unix)]
mod fold;
mod grep;
mod head;
mod hostname;
mod ifne;
mod isutf8;
mod jq;
mod ln;
mod ls;
mod md5sum;
mod mkdir;
mod mktemp;
#[cfg(all(test, unix))]
mod mutation_race_tests;
mod mv;
#[cfg(all(test, unix))]
mod new_name_tests;
#[cfg(unix)]
mod nl;
mod nproc;
#[cfg(unix)]
mod od;
mod paste;
mod printenv;
#[cfg(all(test, target_os = "linux"))]
mod process_walk_tests;
#[cfg(test)]
mod read_policy_tests;
#[cfg(all(test, unix))]
mod swap_table_tests;
#[cfg(all(test, unix))]
mod write_seam_tests;

mod readlink;
mod realpath;
mod rg;
mod rm;
#[cfg(unix)]
mod rmdir;
#[cfg(unix)]
mod sd;
mod sed;
mod seq;
mod sha1sum;
mod sha224sum;
mod sha256sum;
mod sha384sum;
mod sha512sum;
mod sort;
mod sponge;
mod stat;
#[cfg(unix)]
mod strings;
mod tac;
mod tail;
#[cfg(all(unix, feature = "cap-shell-archive"))]
mod tar;
mod tee;
mod touch;
mod tr;
mod truncate;
mod ts;
mod uname;
mod uniq;
mod wc;
mod which;
mod whoami;
mod xargs;
mod yes;

mod nohup;
mod pgrep;
mod pidwait;
mod pkill;
mod ps;
mod sleep;
mod timeout;
mod top;

pub use factory::{
	ALL_EXTRAS, ExtraBuiltinError, OFFERED_EXTRAS, dyn_builtin, extra_builtins, process_builtins,
	utility_builtins, validate_extra_names,
};
pub use graphics::{
	ImagePassthrough, encode_image_passthrough, extract_image_passthrough, image_passthrough_ranges,
};
pub use host::{
	DynCallOutput, DynDevice, DynFault, DynFuture, DynHost, DynOutput, DynSchema,
	panic_scope_active, rayon_global_pool_available, set_rayon_global_pool_available,
};
pub use proc_snapshot::{ProcInfo, ProcessStatus};
