//! Security system for omp-gateway.
//!
//! Implements ACP arg vector gate for authorization checks.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::RwLock;

/// ACP arg vector that validates argument vectors for RPC calls.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AcpArgVector {
    pub command: String,
    pub args: Vec<String>,
    pub allowed: bool,
}

impl AcpArgVector {
    pub fn new(command: String, args: Vec<String>) -> Self {
        Self {
            command,
            args,
            allowed: false,
        }
    }

    pub async fn validate(&self, gate: &AcpGate) -> bool {
        gate.allows(&self.command, &self.args).await
    }
}

/// ACP gate that defines allowed commands and arguments.
#[derive(Debug, Default)]
pub struct AcpGate {
    allowed_commands: Arc<RwLock<HashSet<String>>>,
    allowed_args: Arc<RwLock<HashSet<String>>>,
}

impl AcpGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn add_allowed_command(&self, command: String) {
        self.allowed_commands.write().await.insert(command);
    }

    pub async fn add_allowed_arg(&self, arg: String) {
        self.allowed_args.write().await.insert(arg);
    }

    pub async fn allows(&self, command: &str, args: &[String]) -> bool {
        let commands = self.allowed_commands.read().await;
        if !commands.contains(command) {
            return false;
        }
        let allowed_args = self.allowed_args.read().await;
        if allowed_args.is_empty() {
            return true;
        }
        args.iter().all(|arg| allowed_args.contains(arg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_acp_gate_allows_known_command() {
        let gate = AcpGate::new();
        gate.add_allowed_command("Generate".to_string()).await;
        let vector = AcpArgVector::new("Generate".to_string(), vec![]);
        assert!(vector.validate(&gate).await);
    }

    #[tokio::test]
    async fn test_acp_gate_denies_unknown_command() {
        let gate = AcpGate::new();
        gate.add_allowed_command("Generate".to_string()).await;
        let vector = AcpArgVector::new("Unknown".to_string(), vec![]);
        assert!(!vector.validate(&gate).await);
    }

    #[tokio::test]
    async fn test_acp_gate_with_args() {
        let gate = AcpGate::new();
        gate.add_allowed_command("Generate".to_string()).await;
        gate.add_allowed_arg("model=gpt-4".to_string()).await;
        let vector = AcpArgVector::new("Generate".to_string(), vec!["model=gpt-4".to_string()]);
        assert!(gate.allows(&vector.command, &vector.args).await);

        let vector2 = AcpArgVector::new("Generate".to_string(), vec!["model=claude".to_string()]);
        assert!(!gate.allows(&vector2.command, &vector2.args).await);
    }
}
