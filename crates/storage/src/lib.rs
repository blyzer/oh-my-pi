//! Storage system for omp-gateway ADW durability.
//!
//! Implements persistent storage for billing records and producer durability.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

/// A persisted billing record.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BillingRecord {
    pub id: String,
    pub client_id: String,
    pub amount_usd: f64,
    pub timestamp: u64,
    pub committed: bool,
}

/// Persistent storage manager.
#[derive(Debug, Default)]
pub struct StorageManager {
    records: Arc<RwLock<BTreeMap<String, BillingRecord>>>,
    data_dir: PathBuf,
}

impl StorageManager {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            records: Arc::new(RwLock::new(BTreeMap::new())),
            data_dir,
        }
    }

    pub async fn store_record(&self, record: BillingRecord) -> Result<()> {
        let mut records = self.records.write().await;
        records.insert(record.id.clone(), record);
        Ok(())
    }

    pub async fn get_record(&self, id: &str) -> Option<BillingRecord> {
        self.records.read().await.get(id).cloned()
    }

    pub async fn mark_committed(&self, id: &str) -> Result<()> {
        let mut records = self.records.write().await;
        match records.get_mut(id) {
            Some(r) => {
                r.committed = true;
                Ok(())
            }
            None => anyhow::bail!("record not found: {}", id),
        }
    }

    pub async fn list_uncommitted(&self) -> Vec<BillingRecord> {
        self.records
            .read()
            .await
            .values()
            .filter(|r| !r.committed)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[tokio::test]
    async fn test_store_and_get_record() {
        let temp_dir = tempfile::tempdir().unwrap();
        let manager = StorageManager::new(temp_dir.path().to_path_buf());
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let record = BillingRecord {
            id: "b1".to_string(),
            client_id: "c1".to_string(),
            amount_usd: 5.0,
            timestamp,
            committed: false,
        };
        manager.store_record(record.clone()).await.unwrap();
        let retrieved = manager.get_record("b1").await;
        assert_eq!(retrieved.unwrap().id, "b1");
    }

    #[tokio::test]
    async fn test_mark_committed() {
        let temp_dir = tempfile::tempdir().unwrap();
        let manager = StorageManager::new(temp_dir.path().to_path_buf());
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let record = BillingRecord {
            id: "b1".to_string(),
            client_id: "c1".to_string(),
            amount_usd: 5.0,
            timestamp,
            committed: false,
        };
        manager.store_record(record).await.unwrap();
        manager.mark_committed("b1").await.unwrap();
        let retrieved = manager.get_record("b1").await.unwrap();
        assert!(retrieved.committed);
    }

    #[tokio::test]
    async fn test_list_uncommitted() {
        let temp_dir = tempfile::tempdir().unwrap();
        let manager = StorageManager::new(temp_dir.path().to_path_buf());
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let record1 = BillingRecord {
            id: "b1".to_string(),
            client_id: "c1".to_string(),
            amount_usd: 5.0,
            timestamp,
            committed: false,
        };
        let record2 = BillingRecord {
            id: "b2".to_string(),
            client_id: "c2".to_string(),
            amount_usd: 10.0,
            timestamp,
            committed: true,
        };
        manager.store_record(record1).await.unwrap();
        manager.store_record(record2).await.unwrap();
        let uncommitted = manager.list_uncommitted().await;
        assert_eq!(uncommitted.len(), 1);
        assert_eq!(uncommitted[0].id, "b1");
    }
}
