//! Independence record for context verification.

use serde::{Deserialize, Serialize};

/// Records independence of a context from external influences.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IndependenceRecord {
    pub context_id: String,
    pub independent: bool,
    pub reasons: Vec<String>,
}

impl IndependenceRecord {
    pub fn new(context_id: String, independent: bool, reasons: Vec<String>) -> Self {
        Self { context_id, independent, reasons }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_independence_record() {
        let record = IndependenceRecord::new(
            "ctx-1".to_string(),
            true,
            vec!["no external dependencies".to_string()],
        );
        assert!(record.independent);
        assert_eq!(record.reasons.len(), 1);
    }

    #[test]
    fn test_not_independent() {
        let record = IndependenceRecord::new(
            "ctx-1".to_string(),
            false,
            vec!["depends on external API".to_string()],
        );
        assert!(!record.independent);
    }
}
