//! VerificationIR implementation details.

use serde::{Deserialize, Serialize};

/// A single verification check result.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckResult {
    pub name: String,
    pub passed: bool,
    pub evidence: Option<String>,
}

impl CheckResult {
    pub fn passed(name: String) -> Self {
        Self { name, passed: true, evidence: None }
    }

    pub fn failed(name: String, reason: String) -> Self {
        Self { name, passed: false, evidence: Some(reason) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_check_result_passed() {
        let result = CheckResult::passed("check-1".to_string());
        assert!(result.passed);
        assert!(result.evidence.is_none());
    }

    #[test]
    fn test_check_result_failed() {
        let result = CheckResult::failed("check-1".to_string(), "reason".to_string());
        assert!(!result.passed);
        assert_eq!(result.evidence, Some("reason".to_string()));
    }
}
