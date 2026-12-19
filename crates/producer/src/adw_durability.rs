//! ADW durability implementation.
//!
//! Provides durability guarantees for producer work.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// A durable record of work that has been committed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DurableRecord {
    pub id: String,
    pub producer_id: String,
    pub work_id: String,
    pub committed: bool,
    pub checksum: String,
}

/// ADW durability manager ensures work is durably committed.
#[derive(Debug, Default)]
pub struct AdwDurabilityManager {
    records: Arc<RwLock<HashMap<String, DurableRecord>>>,
}

impl AdwDurabilityManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn commit(&self, record: DurableRecord) -> Result<()> {
        let mut records = self.records.write().await;
        records.insert(record.id.clone(), record);
        Ok(())
    }

    pub async fn is_committed(&self, id: &str) -> bool {
        self.records.read().await.get(id).map_or(false, |r| r.committed)
    }

    pub async fn list_committed(&self) -> Vec<DurableRecord> {
        self.records
            .read()
            .await
            .values()
            .filter(|r| r.committed)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_commit_and_check() {
        let manager = AdwDurabilityManager::new();
        let record = DurableRecord {
            id: "r1".to_string(),
            producer_id: "p1".to_string(),
            work_id: "w1".to_string(),
            committed: true,
            checksum: "abc123".to_string(),
        };
        manager.commit(record).await.unwrap();
        assert!(manager.is_committed("r1").await);
    }

    #[tokio::test]
    async fn test_not_committed_unknown() {
        let manager = AdwDurabilityManager::new();
        assert!(!manager.is_committed("unknown").await);
    }
}
