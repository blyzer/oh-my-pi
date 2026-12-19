//! Provider/model allow-list management.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Allow-list for providers and models.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AllowList {
    pub providers: HashSet<String>,
    pub models: HashSet<String>,
}

impl AllowList {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_provider(&mut self, provider: String) {
        self.providers.insert(provider);
    }

    pub fn add_model(&mut self, model: String) {
        self.models.insert(model);
    }

    pub fn allows_provider(&self, provider: &str) -> bool {
        self.providers.is_empty() || self.providers.contains(provider)
    }

    pub fn allows_model(&self, model: &str) -> bool {
        self.models.is_empty() || self.models.contains(model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_allow_list_empty_allows_all() {
        let list = AllowList::new();
        assert!(list.allows_provider("any-provider"));
        assert!(list.allows_model("any-model"));
    }

    #[test]
    fn test_allow_list_restricts() {
        let mut list = AllowList::new();
        list.add_provider("openai".to_string());
        list.add_model("gpt-4".to_string());
        assert!(list.allows_provider("openai"));
        assert!(!list.allows_provider("anthropic"));
        assert!(list.allows_model("gpt-4"));
        assert!(!list.allows_model("claude-3"));
    }
}
