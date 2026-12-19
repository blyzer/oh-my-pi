//! Live proof runner for billing system.
//!
//! Executes a live proof with a specified spend cap.

use crate::BillingManager;
use anyhow::Result;

/// Runs a live proof with the given spend cap in USD.
pub async fn run_live_proof(spend_cap_usd: f64) -> Result<()> {
    let manager = BillingManager::new();
    
    // Issue a token with the spend cap
    let token = manager.issue_token("live-proof-client".to_string(), spend_cap_usd).await?;
    
    // Verify the token can spend up to the cap
    assert!(manager.check_budget(&token, spend_cap_usd).await?);
    
    // Verify the token cannot spend more than the cap
    assert!(!manager.check_budget(&token, spend_cap_usd + 1.0).await?);
    
    // Spend a small amount
    manager.spend(&token, 1.0).await?;
    
    // Verify remaining budget
    assert!(manager.check_budget(&token, spend_cap_usd - 1.0).await?);
    
    let total_spent = manager.total_spent().await;
    println!("Live proof completed: spent ${:.2} of ${:.2} cap", total_spent, spend_cap_usd);
    
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_live_proof_with_usd_5_cap() {
        run_live_proof(5.0).await.unwrap();
    }

    #[tokio::test]
    async fn test_live_proof_enforces_cap() {
        let manager = BillingManager::new();
        let token = manager.issue_token("cap-test".to_string(), 5.0).await.unwrap();
        
        // Can spend exactly 5.0
        assert!(manager.check_budget(&token, 5.0).await.unwrap());
        
        // Cannot spend more than 5.0
        assert!(!manager.check_budget(&token, 5.01).await.unwrap());
        
        // After spending 1.0, can spend 4.0
        manager.spend(&token, 1.0).await.unwrap();
        assert!(manager.check_budget(&token, 4.0).await.unwrap());
        assert!(!manager.check_budget(&token, 4.01).await.unwrap());
    }
}
