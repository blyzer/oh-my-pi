//! `omp anonymize`: writes the anonymized archive of one session (ADR 0057 A2).

use std::{
	env, fs,
	io::{self, Write as _},
	path::{Path, PathBuf},
};

use clap::Args;
use miette::{IntoDiagnostic as _, miette};
use omp_session::anonymize::REVIEW_NOTE;

/// Anonymized export of one session.
#[derive(Clone, Debug, Args)]
pub struct AnonymizeArgs {
	/// Session journal path or session ID prefix; the most recent session when
	/// omitted.
	#[arg(value_name = "SESSION")]
	pub session: Option<String>,
	/// Directory that receives the archive; the current directory when omitted.
	#[arg(long, short = 'o', value_name = "DIR")]
	pub output:  Option<PathBuf>,
}

/// Writes `omp-anonymized-<session>.zip`, then prints its path and the review
/// note.
///
/// The source journal is only read. The archive is created new: an existing
/// file is refused, never replaced.
pub fn run(args: AnonymizeArgs, data_dir: &Path) -> miette::Result<()> {
	let cwd = env::current_dir().into_diagnostic()?;
	let root = fs::canonicalize(&cwd).into_diagnostic()?;
	let sessions = omp_env::project_state::directory(data_dir, &root)
		.into_diagnostic()?
		.join("sessions");
	let journal = omp_driver::anonymize_export::resolve_session(&sessions, args.session.as_deref())
		.into_diagnostic()?;
	let archive = omp_driver::anonymize_export::export_session(&journal).into_diagnostic()?;
	let id = journal
		.file_stem()
		.and_then(|stem| stem.to_str())
		.ok_or_else(|| miette!("session journal has no readable name: {}", journal.display()))?;
	let directory = args.output.unwrap_or(cwd);
	fs::create_dir_all(&directory).into_diagnostic()?;
	let target = directory.join(format!("omp-anonymized-{id}.zip"));
	write_new(&target, &archive)?;
	let mut stdout = io::stdout().lock();
	writeln!(stdout, "wrote {}", target.display()).into_diagnostic()?;
	writeln!(stdout, "{REVIEW_NOTE}").into_diagnostic()?;
	Ok(())
}

/// Creates `target` and writes `bytes`, refusing to replace an existing file.
fn write_new(target: &Path, bytes: &[u8]) -> miette::Result<()> {
	let mut file = fs::OpenOptions::new()
		.write(true)
		.create_new(true)
		.open(target)
		.map_err(|error| match error.kind() {
			io::ErrorKind::AlreadyExists => {
				miette!("{} already exists; choose another --output directory", target.display())
			},
			_ => miette!("{}: {}", target.display(), error),
		})?;
	if let Err(error) = file.write_all(bytes) {
		drop(file);
		let _ = fs::remove_file(target);
		return Err(miette!("{}: {}", target.display(), error));
	}
	Ok(())
}
