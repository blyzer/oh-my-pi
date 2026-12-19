//! ACP arg vector gate implementation.

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Validation result for an ACP arg vector.
#[derive(Debug, Serialize, Deserialize)]
pub struct ValidationResult {
    pub allowed: bool,
    pub reason: Option<String>,
}

/// Validates an ACP arg vector against a gate.
pub async fn validate_vector(vector: &crate::AcpArgVector, gate: &crate::AcpGate) -> Result<ValidationResult> {
    let allowed = gate.allows(&vector.command, &vector.args).await;
    Ok(ValidationResult {
        allowed,
        reason: if allowed { None } else { Some("command not allowed".to_string()) },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_validate_vector_allowed() {
        let gate = crate::AcpGate::new();
        gate.add_allowed_command("Generate".to_string()).await;
        let vector = crate::AcpArgVector::new("Generate".to_string(), vec![]);
        let result = validate_vector(&vector, &gate).await.unwrap();
        assert!(result.allowed);
    }

    #[tokio::test]
    async fn test_validate_vector_denied() {
        let gate = crate::AcpGate::new();
        let vector = crate::AcpArgVector::new("Unknown".to_string(), vec![]);
        let result = validate_vector(&vector, &gate).await.unwrap();
        assert!(!result.allowed);
        assert!(result.reason.is_some());
    }
}
