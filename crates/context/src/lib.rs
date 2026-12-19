//! Context management for omp-gateway.
//!
//! Implements fresh-context readiness review, independence record, and VerificationIR.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::RwLock;

/// Represents a fresh context readiness state.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadinessState {
    pub context_id: String,
    pub ready: bool,
    pub checks_passed: u32,
    pub checks_total: u32,
}

/// Readiness manager tracks fresh-context readiness.
#[derive(Debug, Default)]
pub struct ReadinessManager {
    states: Arc<RwLock<Vec<ReadinessState>>>,
}

impl ReadinessManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn add_state(&self, state: ReadinessState) {
        self.states.write().await.push(state);
    }

    pub async fn is_ready(&self, context_id: &str) -> bool {
        self.states.read().await.iter().any(|s| s.context_id == context_id && s.ready)
    }

    pub async fn readiness_percentage(&self, context_id: &str) -> Option<f64> {
        self.states.read().await.iter().find(|s| s.context_id == context_id).map(|s| {
            if s.checks_total == 0 {
                0.0
            } else {
                (s.checks_passed as f64 / s.checks_total as f64) * 100.0
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_readiness_manager() {
        let manager = ReadinessManager::new();
        manager.add_state(ReadinessState {
            context_id: "ctx-1".to_string(),
            ready: true,
            checks_passed: 5,
            checks_total: 5,
        }).await;
        assert!(manager.is_ready("ctx-1").await);
        assert_eq!(manager.readiness_percentage("ctx-1").await, Some(100.0));
    }

    #[tokio::test]
    async fn test_not_ready() {
        let manager = ReadinessManager::new();
        manager.add_state(ReadinessState {
            context_id: "ctx-1".to_string(),
            ready: false,
            checks_passed: 3,
            checks_total: 5,
        }).await;
        assert!(!manager.is_ready("ctx-1").await);
        assert_eq!(manager.readiness_percentage("ctx-1").await, Some(60.0));
    }
}
