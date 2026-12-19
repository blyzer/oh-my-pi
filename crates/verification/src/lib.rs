//! Verification system for omp-gateway.
//!
//! Implements VerificationIR for independence verification.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// VerificationIR represents an intermediate representation for verification.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerificationIR {
    pub id: String,
    pub context_id: String,
    pub verified: bool,
    pub checks: HashMap<String, bool>,
}

impl VerificationIR {
    pub fn new(id: String, context_id: String) -> Self {
        Self {
            id,
            context_id,
            verified: false,
            checks: HashMap::new(),
        }
    }

    pub fn add_check(&mut self, name: String, passed: bool) {
        self.checks.insert(name, passed);
    }

    pub fn finalize(&mut self) {
        self.verified = self.checks.values().all(|&v| v);
    }

    pub fn is_verified(&self) -> bool {
        self.verified
    }
}

/// Verification manager handles VerificationIR lifecycle.
#[derive(Debug, Default)]
pub struct VerificationManager {
    irs: Arc<RwLock<HashMap<String, VerificationIR>>>,
}

impl VerificationManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register(&self, ir: VerificationIR) {
        self.irs.write().await.insert(ir.id.clone(), ir);
    }

    pub async fn get(&self, id: &str) -> Option<VerificationIR> {
        self.irs.read().await.get(id).cloned()
    }

    pub async fn verify_all(&self) -> Result<()> {
        let mut irs = self.irs.write().await;
        for ir in irs.values_mut() {
            ir.finalize();
        }
        Ok(())
    }

    pub async fn count_verified(&self) -> usize {
        self.irs.read().await.values().filter(|ir| ir.is_verified()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_verification_manager() {
        let manager = VerificationManager::new();
        let mut ir = VerificationIR::new("ir-1".to_string(), "ctx-1".to_string());
        ir.add_check("check-1".to_string(), true);
        ir.add_check("check-2".to_string(), true);
        ir.finalize();
        manager.register(ir).await;
        assert_eq!(manager.count_verified().await, 1);
    }

    #[tokio::test]
    async fn test_not_verified_when_checks_fail() {
        let manager = VerificationManager::new();
        let mut ir = VerificationIR::new("ir-1".to_string(), "ctx-1".to_string());
        ir.add_check("check-1".to_string(), true);
        ir.add_check("check-2".to_string(), false);
        ir.finalize();
        manager.register(ir).await;
        assert_eq!(manager.count_verified().await, 0);
    }
}
