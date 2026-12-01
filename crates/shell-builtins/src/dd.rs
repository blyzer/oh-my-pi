//! `dd` builtin (ADR 0054 slice 5). Red-phase stub: copies nothing yet.

use std::ffi::OsString;

use clap::{Arg, ArgMatches, Command};

use crate::host::{Host, Utility, matches_parser};

/// Parsed `dd` invocation.
pub(crate) struct Dd {
	matches: ArgMatches,
}

matches_parser!(Dd, app);

impl Utility for Dd {
	const NAME: &'static str = "dd";

	fn run(self, _host: &mut Host) -> i32 {
		let _ = self.matches;
		0
	}
}

fn app() -> Command {
	Command::new(Dd::NAME).arg(
		Arg::new("operands")
			.num_args(0..)
			.value_parser(clap::value_parser!(OsString)),
	)
}
