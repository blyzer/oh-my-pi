//! Gap 1 producer for ADW durability.
//!
//! Implements producer acceptance and ADW durability implementation.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::RwLock;

/// A Gap 1 producer that produces work for inference tasks.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GapProducer {
    pub id: String,
    pub name: String,
    pub active: bool,
    pub work_produced: u64,
}

impl GapProducer {
    pub fn new(id: String, name: String) -> Self {
        Self {
            id,
            name,
            active: true,
            work_produced: 0,
        }
    }

    pub fn produce_work(&mut self, amount: u64) {
        if self.active {
            self.work_produced += amount;
        }
    }

    pub fn deactivate(&mut self) {
        self.active = false;
    }
}

/// ADW (Advanced Durability Wrapper) manager for producer durability.
#[derive(Debug, Default)]
pub struct AdwManager {
    producers: Arc<RwLock<Vec<GapProducer>>>,
}

impl AdwManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register_producer(&self, producer: GapProducer) {
        self.producers.write().await.push(producer);
    }

    pub async fn list_producers(&self) -> Vec<GapProducer> {
        self.producers.read().await.clone()
    }

    pub async fn deactivate_producer(&self, id: &str) -> Result<()> {
        let mut producers = self.producers.write().await;
        match producers.iter_mut().find(|p| p.id == id) {
            Some(p) => {
                p.deactivate();
                Ok(())
            }
            None => anyhow::bail!("producer not found: {}", id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_register_and_list_producers() {
        let manager = AdwManager::new();
        let producer = GapProducer::new("p1".to_string(), "test-producer".to_string());
        manager.register_producer(producer).await;
        let producers = manager.list_producers().await;
        assert_eq!(producers.len(), 1);
        assert_eq!(producers[0].id, "p1");
    }

    #[tokio::test]
    async fn test_produce_work() {
        let mut producer = GapProducer::new("p1".to_string(), "test".to_string());
        producer.produce_work(100);
        assert_eq!(producer.work_produced, 100);
    }

    #[tokio::test]
    async fn test_deactivate_producer() {
        let manager = AdwManager::new();
        let producer = GapProducer::new("p1".to_string(), "test".to_string());
        manager.register_producer(producer).await;
        manager.deactivate_producer("p1").await.unwrap();
        let producers = manager.list_producers().await;
        assert!(!producers[0].active);
    }

    #[tokio::test]
    async fn test_deactivate_unknown_producer() {
        let manager = AdwManager::new();
        assert!(manager.deactivate_producer("unknown").await.is_err());
    }
}
