//! Billing and meter system for omp-gateway.
//!
//! Implements host-paid peer tokens, budget ceiling and meter,
//! and token lifecycle management.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use zeroize::Zeroize;

/// A peer token issued to a gateway client for host-paid inference.
#[derive(Clone, Debug, Serialize, Deserialize, Zeroize)]
pub struct PeerToken {
    pub token: String,
    pub client_id: String,
    pub budget_usd: f64,
    pub spent_usd: f64,
    pub provider_allow_list: Vec<String>,
    pub model_allow_list: Vec<String>,
}

impl PeerToken {
    pub fn new(client_id: String, budget_usd: f64) -> Self {
        Self {
            token: uuid::Uuid::new_v4().to_string(),
            client_id,
            budget_usd,
            spent_usd: 0.0,
            provider_allow_list: Vec::new(),
            model_allow_list: Vec::new(),
        }
    }

    pub fn remaining_budget(&self) -> f64 {
        self.budget_usd - self.spent_usd
    }

    pub fn can_spend(&self, amount: f64) -> bool {
        self.remaining_budget() >= amount
    }

    pub fn spend(&mut self, amount: f64) -> Result<()> {
        if !self.can_spend(amount) {
            anyhow::bail!("insufficient budget: remaining={}, requested={}", self.remaining_budget(), amount);
        }
        self.spent_usd += amount;
        Ok(())
    }
}

/// Meter tracks spending across all peer tokens.
#[derive(Debug, Default)]
pub struct Meter {
    tokens: BTreeMap<String, PeerToken>,
}

impl Meter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, token: PeerToken) {
        self.tokens.insert(token.token.clone(), token);
    }

    pub fn get(&self, token: &str) -> Option<&PeerToken> {
        self.tokens.get(token)
    }

    pub fn get_mut(&mut self, token: &str) -> Option<&mut PeerToken> {
        self.tokens.get_mut(token)
    }

    pub fn total_spent(&self) -> f64 {
        self.tokens.values().map(|t| t.spent_usd).sum()
    }
}

/// Billing manager handles peer token lifecycle and budget enforcement.
#[derive(Debug, Default)]
pub struct BillingManager {
    meter: Arc<RwLock<Meter>>,
}

impl BillingManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn issue_token(&self, client_id: String, budget_usd: f64) -> Result<String> {
        let token = PeerToken::new(client_id, budget_usd);
        let token_str = token.token.clone();
        self.meter.write().await.register(token);
        Ok(token_str)
    }

    pub async fn check_budget(&self, token: &str, amount: f64) -> Result<bool> {
        let meter = self.meter.read().await;
        match meter.get(token) {
            Some(t) => Ok(t.can_spend(amount)),
            None => anyhow::bail!("token not found"),
        }
    }

    pub async fn spend(&self, token: &str, amount: f64) -> Result<()> {
        let mut meter = self.meter.write().await;
        match meter.get_mut(token) {
            Some(t) => t.spend(amount),
            None => anyhow::bail!("token not found"),
        }
    }

    pub async fn total_spent(&self) -> f64 {
        self.meter.read().await.total_spent()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_issue_and_spend_token() {
        let manager = BillingManager::new();
        let token = manager.issue_token("client-1".to_string(), 10.0).await.unwrap();
        assert!(manager.check_budget(&token, 5.0).await.unwrap());
        manager.spend(&token, 5.0).await.unwrap();
        assert!(!manager.check_budget(&token, 6.0).await.unwrap());
        assert_eq!(manager.total_spent().await, 5.0);
    }

    #[tokio::test]
    async fn test_insufficient_budget() {
        let manager = BillingManager::new();
        let token = manager.issue_token("client-1".to_string(), 1.0).await.unwrap();
        assert!(!manager.check_budget(&token, 2.0).await.unwrap());
    }

    #[tokio::test]
    async fn test_unknown_token() {
        let manager = BillingManager::new();
        assert!(manager.check_budget("unknown", 1.0).await.is_err());
    }
}

pub mod live_proof;
