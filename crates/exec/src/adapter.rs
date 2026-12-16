//! The build-system adapter contract and the repository pins it plans from.

use omp_core::Str;

use crate::{
	ids::ToolchainId,
	platform::Platform,
	request::{BuildCommand, ExecutionPlan},
};

/// A container image content digest: "sha256:" then 64 lowercase hex digits.
///
/// The digest alone names the image. A registry name, tag, or credential never
/// enters a pin (ADR 0085 D3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageDigest(Str);

impl ImageDigest {
	const HEX_LEN: usize = 64;
	const PREFIX: &'static str = "sha256:";

	/// Parses "sha256:" followed by 64 lowercase hex digits.
	///
	/// # Errors
	///
	/// Returns an `ImageDigestError` for any other spelling.
	pub fn parse(text: &str) -> Result<Self, ImageDigestError> {
		let hex = text
			.strip_prefix(Self::PREFIX)
			.ok_or(ImageDigestError::NotSha256)?;
		if hex.len() != Self::HEX_LEN {
			return Err(ImageDigestError::Malformed);
		}
		if !hex
			.bytes()
			.all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
		{
			return Err(ImageDigestError::Malformed);
		}
		Ok(Self(Str::new(text)))
	}

	/// Takes the digest from a digest-pinned image reference such as
	/// "registry.example/image@sha256:<hex>", dropping the name.
	///
	/// # Errors
	///
	/// Returns `NotPinned` when the reference has no "@", and the parse errors
	/// for a bad digest.
	pub fn from_reference(reference: &str) -> Result<Self, ImageDigestError> {
		let (_, digest) = reference
			.rsplit_once('@')
			.ok_or(ImageDigestError::NotPinned)?;
		Self::parse(digest)
	}

	/// The digest text, "sha256:<hex>".
	#[must_use]
	pub fn as_str(&self) -> &str {
		self.0.as_str()
	}
}

impl std::fmt::Display for ImageDigest {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.as_str())
	}
}

/// Why text is not an `ImageDigest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ImageDigestError {
	/// The image reference has no "@<digest>" part.
	#[error("image reference is not digest-pinned")]
	NotPinned,
	/// The digest does not start with "sha256:".
	#[error("image digest is not sha256")]
	NotSha256,
	/// The digest is not 64 lowercase hex digits.
	#[error("image digest is not 64 lowercase hex digits")]
	Malformed,
}

/// What binds a plan to one toolchain: the toolchain id requests carry, and the
/// digest of the operator-pinned image that id resolves to.
///
/// Pins hold ids and digests only (ADR 0085 D3). No version string, path,
/// registry name, tag or credential enters them. The caller derives them and
/// passes them in as data, so planning stays pure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoPins {
	/// The toolchain id requests carry. An operator map turns it into an image.
	pub toolchain: ToolchainId,
	/// The digest of the image the operator pinned for that toolchain.
	pub image:     ImageDigest,
}

impl RepoPins {
	/// Pins for the operator-pinned image `image`. The toolchain id is the
	/// digest, so one digest names one toolchain.
	#[must_use]
	pub fn for_image(image: ImageDigest) -> Self {
		let toolchain = ToolchainId::new(Str::new(format!("image:{image}")));
		Self { toolchain, image }
	}
}

#[cfg(test)]
mod tests {
	use super::{ImageDigest, ImageDigestError};

	const HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

	#[test]
	fn accepts_a_sha256_digest() {
		let digest = ImageDigest::parse(&format!("sha256:{HEX}")).expect("digest");
		assert_eq!(digest.as_str(), format!("sha256:{HEX}"));
	}

	#[test]
	fn takes_the_digest_from_a_pinned_reference_and_drops_the_name() {
		let reference = format!("registry.example/omp/image@sha256:{HEX}");
		let digest = ImageDigest::from_reference(&reference).expect("digest");
		assert_eq!(digest.to_string(), format!("sha256:{HEX}"));
	}

	#[test]
	fn refuses_unpinned_non_sha256_short_and_upper_case_digests() {
		assert_eq!(
			ImageDigest::from_reference("registry.example/omp/image:latest"),
			Err(ImageDigestError::NotPinned)
		);
		assert_eq!(ImageDigest::parse("md5:abc"), Err(ImageDigestError::NotSha256));
		assert_eq!(ImageDigest::parse("sha256:abc"), Err(ImageDigestError::Malformed));
		let upper = format!("sha256:{}", HEX.to_uppercase());
		assert_eq!(ImageDigest::parse(&upper), Err(ImageDigestError::Malformed));
	}
}

/// Why an adapter could not plan a command.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
	/// The command has no program.
	#[error("command has no program")]
	EmptyArgv,
	/// The program is not one this adapter plans.
	#[error("command is not handled by this build-system adapter")]
	UnsupportedProgram {
		/// The program, `argv[0]`.
		program: Str,
	},
	/// The working directory is absolute or leaves the repository.
	#[error("working directory is not a relative path inside the repository")]
	InvalidCwd {
		/// The rejected working directory.
		cwd: Str,
	},
	/// The command must run on this host, and the caller asked to verify it on
	/// a different platform.
	#[error("command must run on this host and cannot target another platform")]
	HostOnly {
		/// The requested target platform.
		platform: Platform,
	},
}

/// Turns a build command into execution requests using knowledge of one build
/// system. Pure: no I/O, and never names a backend.
pub trait BuildSystemAdapter {
	/// Plans `command` against the repository `pins`.
	///
	/// # Errors
	///
	/// Returns [`PlanError`] when the command is not one this adapter can
	/// plan.
	fn plan(&self, command: &BuildCommand, pins: &RepoPins) -> Result<ExecutionPlan, PlanError>;
}
