//! Opt-in IsoBox adapter for the MicroVM crate.
//!
//! IsoBox ([can1357/isobox](https://github.com/can1357/isobox)) is a host sandbox
//! CLI (Seatbelt, gVisor, or AppContainer). It is not a Firecracker MicroVM and
//! it is not a crate dependency. The operator installs the `isobox` binary and
//! selects this adapter. The default backend does not call it.

use std::path::{Path, PathBuf};
use std::process::Command;

use strum::IntoStaticStr;

/// Which sandbox, if any, the MicroVM crate may launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SandboxAdapter {
    /// In-process scaffold. Does not launch a guest or a host sandbox.
    #[default]
    Scaffold,
    /// Operator-installed `isobox` CLI. Off unless selected.
    IsoBox { profile: IsoBoxProfile },
}

/// IsoBox profiles. Flags on the plan always beat the profile.
///
/// The lowercase variant name is the profile name the `isobox` CLI accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum IsoBoxProfile {
    /// Outbound-only network, credential paths denied, secret-like env scrubbed.
    #[default]
    Agent,
    /// No external network, no writes.
    Tight,
}


impl SandboxAdapter {
    /// `OMP_MICROVM_ADAPTER` unset or empty stays on the scaffold.
    /// `isobox` selects the agent profile. `isobox:tight` selects the tight profile.
    pub fn from_env(value: Option<&str>) -> Result<Self, String> {
        match value.map(str::trim).filter(|s| !s.is_empty()) {
            None => Ok(Self::Scaffold),
            Some("isobox") | Some("isobox:agent") => Ok(Self::IsoBox {
                profile: IsoBoxProfile::Agent,
            }),
            Some("isobox:tight") => Ok(Self::IsoBox {
                profile: IsoBoxProfile::Tight,
            }),
            Some(other) => Err(format!(
                "unknown OMP_MICROVM_ADAPTER {other:?}; use unset, isobox, or isobox:tight"
            )),
        }
    }

    pub fn from_process_env() -> Result<Self, String> {
        Self::from_env(std::env::var("OMP_MICROVM_ADAPTER").ok().as_deref())
    }
}

/// Argv for one opted-in IsoBox run. The binary is resolved separately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoBoxPlan {
    pub profile: IsoBoxProfile,
    pub argv: Vec<String>,
}

impl IsoBoxPlan {
    pub fn new(profile: IsoBoxProfile, command: &[String]) -> Result<Self, String> {
        if command.is_empty() || command.iter().any(|arg| arg.is_empty()) {
            return Err("isobox command must be a non-empty argv".to_string());
        }
        let mut argv = vec![
            "--profile".to_string(),
            <&'static str>::from(profile).to_string(),
            "--".to_string(),
        ];
        argv.extend(command.iter().cloned());
        Ok(Self { profile, argv })
    }
}

/// Look up `isobox` on `PATH`. Absence is a refusal, not a fallback to the scaffold.
pub fn resolve_isobox(path_env: Option<&str>) -> Result<PathBuf, String> {
    let path_env = path_env.unwrap_or("");
    for dir in path_env.split(':').filter(|dir| !dir.is_empty()) {
        let candidate = Path::new(dir).join("isobox");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("isobox is not installed; install github.com/can1357/isobox and select it with OMP_MICROVM_ADAPTER=isobox".to_string())
}

/// Run an opted-in plan. Does not run unless the caller already selected IsoBox.
pub fn run(plan: &IsoBoxPlan, path_env: Option<&str>) -> Result<(i32, String), String> {
    let binary = resolve_isobox(path_env)?;
    let output = Command::new(binary)
        .args(&plan.argv)
        .output()
        .map_err(|_| "isobox failed to start".to_string())?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.stderr.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    let code = output.status.code().unwrap_or(1);
    Ok((code, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_adapter_stays_on_the_scaffold() {
        assert_eq!(SandboxAdapter::from_env(None).unwrap(), SandboxAdapter::Scaffold);
        assert_eq!(SandboxAdapter::from_env(Some("  ")).unwrap(), SandboxAdapter::Scaffold);
    }

    #[test]
    fn isobox_is_opt_in() {
        assert_eq!(
            SandboxAdapter::from_env(Some("isobox")).unwrap(),
            SandboxAdapter::IsoBox { profile: IsoBoxProfile::Agent }
        );
        assert_eq!(
            SandboxAdapter::from_env(Some("isobox:tight")).unwrap(),
            SandboxAdapter::IsoBox { profile: IsoBoxProfile::Tight }
        );
        assert!(SandboxAdapter::from_env(Some("e2b")).is_err());
    }

    #[test]
    fn plan_puts_the_command_after_the_separator() {
        let plan = IsoBoxPlan::new(IsoBoxProfile::Tight, &["echo".into(), "hi".into()]).unwrap();
        assert_eq!(plan.argv, ["--profile", "tight", "--", "echo", "hi"]);
    }

    /// The profile names are passed to the external `isobox` CLI as flags, so a
    /// derive must not change them.
    #[test]
    fn profile_names_are_the_strings_the_isobox_cli_accepts() {
        assert_eq!(<&'static str>::from(IsoBoxProfile::Agent), "agent");
        assert_eq!(<&'static str>::from(IsoBoxProfile::Tight), "tight");
        let plan = IsoBoxPlan::new(IsoBoxProfile::Agent, &["true".into()]).unwrap();
        assert_eq!(plan.argv[..2], ["--profile", "agent"]);
    }
    #[test]
    fn missing_binary_is_a_refusal() {
        let error = resolve_isobox(Some("/tmp/does-not-exist")).unwrap_err();
        assert!(error.contains("isobox is not installed"));
    }
}
