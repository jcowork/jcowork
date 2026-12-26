//! LLM Router - route to the correct provider based on model string.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

use crate::openai::{OpenAiConfig, OpenAiProvider};
use crate::provider::LlmProvider;

/// Model info for API responses and config.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub context_length: usize,
    /// Whether the model accepts multimodal (image) input.
    #[serde(default)]
    pub vision: bool,
}

/// Provider config entry (loaded from providers.json).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    /// Env var name for API key (empty = no key needed, e.g. local/Ollama).
    pub env_key: String,
    pub base_url: String,
    pub default_model: String,
    pub context_length: usize,
    pub models: Vec<ModelInfo>,
}

/// A provider entry persisted to disk (includes the actual API key).
/// Account entries live outside the workspace in <data>/<user>/llm-providers.json.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderEntry {
    #[serde(default)]
    pub protocol: Protocol,
    pub id: String,
    pub name: String,
    /// The actual API key (stored on disk, never exposed via API responses).
    pub api_key: String,
    pub base_url: String,
    pub default_model: String,
    pub context_length: usize,
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    #[default]
    Auto,
    ChatCompletions,
    Responses,
}

impl ProviderEntry {
    pub fn local_endpoint(&self) -> bool {
        reqwest::Url::parse(&self.base_url)
            .is_ok_and(|url| matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
    }
}

/// Provider info for the /api/providers response.
#[derive(Debug, Clone, Serialize)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    pub models: Vec<ModelInfo>,
}

/// Router that selects the correct LLM provider based on model string.
///
/// Model strings follow the format "provider:model", e.g.,
/// - `deepseek:deepseek-chat`
/// - `qwen:qwen-plus`
/// - `moonshot:kimi-k2.6`
pub struct LlmRouter {
    accounts: HashMap<String, Box<Self>>,
    providers: HashMap<String, Arc<dyn LlmProvider>>,
    /// Full provider configs (from providers.json).
    provider_configs: Vec<ProviderConfig>,
}

impl LlmRouter {
    /// Create a new empty router.
    pub fn new() -> Self {
        Self {
            accounts: HashMap::new(),
            providers: HashMap::new(),
            provider_configs: Vec::new(),
        }
    }

    // Production starts with an empty root. Global providers.json and environment
    // keys have no verifiable owner, so they are never inherited by an account.
    pub fn accounts(data_dir: &str) -> Self {
        let mut result = Self::new();
        if let Ok(dirs) = std::fs::read_dir(data_dir) {
            for dir in dirs
                .flatten()
                .filter(|x| x.file_type().is_ok_and(|t| t.is_dir()))
            {
                let path = dir.path().join("llm-providers.json");
                if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                    continue;
                }
                if let Ok(entries) = Self::load_entries_from_file(&path.to_string_lossy()) {
                    result.set_account(&dir.file_name().to_string_lossy(), &entries);
                }
            }
        }
        result
    }
    pub fn set_account(&mut self, user: &str, entries: &[ProviderEntry]) {
        self.accounts
            .insert(user.into(), Box::new(Self::rebuild_from_entries(entries)));
    }
    pub fn for_user(&self, user: &str) -> &Self {
        self.accounts.get(user).map(Box::as_ref).unwrap_or(self)
    }
    pub fn default_for(&self, preferred: &str) -> String {
        if self
            .providers
            .contains_key(preferred.split_once(':').map_or("openai", |(name, _)| name))
            && (self.provider_configs.is_empty()
                || self.provider_configs.iter().any(|c| {
                    c.models
                        .iter()
                        .any(|m| format!("{}:{}", c.id, m.id) == preferred)
                }))
        {
            return preferred.into();
        }
        self.provider_configs
            .iter()
            .find(|c| self.providers.contains_key(&c.id))
            .map(|c| format!("{}:{}", c.id, c.default_model))
            .unwrap_or_else(|| preferred.into())
    }

    /// Register a provider with a name.
    pub fn register(&mut self, name: impl Into<String>, provider: Arc<dyn LlmProvider>) {
        self.providers.insert(name.into(), provider);
    }

    /// Register a single OpenAI-compatible provider with a custom name.
    pub fn register_openai_compatible(&mut self, name: &str, config: OpenAiConfig) {
        let provider = Arc::new(OpenAiProvider::new(config));
        self.providers.insert(name.to_string(), provider);
    }

    /// Create a router with a mock provider for testing.
    #[cfg(any(test, feature = "test-utils"))]
    pub fn from_mock(provider: Arc<dyn LlmProvider>) -> Self {
        let mut router = Self::new();
        router.register("mock", provider);
        router
    }

    /// Load provider configs from a JSON file and register providers from env vars.
    ///
    /// Reads `providers.json` for provider definitions (base_url, models, etc.).
    /// For each provider with a non-empty `env_key`, checks the env var for an API key.
    /// If the key exists and is non-empty, registers the provider.
    /// Providers with empty `env_key` (like local/Ollama) are always registered.
    ///
    /// Also reads optional base URL overrides: `DEEPSEEK_BASE_URL`, `QWEN_BASE_URL`, etc.
    pub fn from_env() -> Result<Self> {
        Self::from_env_with_config_path(None)
    }

    /// Like `from_env` but allows specifying a custom path to providers.json.
    /// Used by the desktop app to load from the Tauri resource bundle.
    pub fn from_env_with_config_path(config_path: Option<&str>) -> Result<Self> {
        let mut router = Self::new();

        // Load provider configs from JSON file
        let configs = if let Some(path) = config_path {
            Self::load_provider_configs_from_path(path)?
        } else {
            Self::load_provider_configs()?
        };
        router.provider_configs = configs.clone();

        for config in &configs {
            let api_key = if config.env_key.is_empty() {
                // No env key = always register (e.g. local/Ollama)
                String::new()
            } else {
                match std::env::var(&config.env_key) {
                    Ok(key) if !key.is_empty() => key,
                    _ => continue, // Skip providers without a configured API key
                }
            };

            // Check for base URL override from env
            let base_url_env = format!("{}_BASE_URL", config.id.to_uppercase());
            let base_url = std::env::var(&base_url_env).unwrap_or_else(|_| config.base_url.clone());

            let openai_config = OpenAiConfig {
                protocol: Protocol::Auto,
                provider_name: config.id.clone(),
                api_key: if api_key.is_empty() {
                    "unused".to_string()
                } else {
                    api_key
                },
                base_url,
                model: config.default_model.clone(),
                context_length: config.context_length,
                include_usage: true,
            };

            router.register_openai_compatible(&config.id, openai_config);
        }

        Ok(router)
    }

    /// Load provider configs from providers.json.
    /// Returns an empty list if no file is found.
    fn load_provider_configs() -> Result<Vec<ProviderConfig>> {
        // Try multiple paths
        let paths = [
            "providers.json",
            "config/providers.json",
            "/etc/jcowork/providers.json",
        ];

        for path in &paths {
            if let Ok(content) = std::fs::read_to_string(path) {
                match serde_json::from_str(&content) {
                    Ok(configs) => {
                        tracing::info!(path = %path, "Loaded provider configs from file");
                        return Ok(configs);
                    }
                    Err(e) => {
                        return Err(anyhow::anyhow!("Failed to parse {}: {}", path, e));
                    }
                }
            }
        }

        // No providers.json found — return empty list instead of error.
        // The desktop app bundles providers.json as a resource; the caller
        // should also try the Tauri resource path.
        tracing::warn!("providers.json not found, using empty provider list");
        Ok(vec![])
    }

    /// Load provider configs from a specific file path.
    pub fn load_provider_configs_from_path(path: &str) -> Result<Vec<ProviderConfig>> {
        let content = std::fs::read_to_string(path)?;
        let configs: Vec<ProviderConfig> = serde_json::from_str(&content)?;
        tracing::info!(path = %path, "Loaded provider configs from specified path");
        Ok(configs)
    }

    // ─ File-based provider management (for UI add/edit) ──

    /// Default path for persisted provider entries: ~/.jcowork/data/providers.json
    pub fn providers_file_path(data_dir: &str) -> String {
        format!("{}/providers.json", data_dir)
    }

    /// Load provider entries from the persisted file.
    pub fn load_entries_from_file(path: &str) -> Result<Vec<ProviderEntry>> {
        let content = std::fs::read_to_string(path)?;
        let entries: Vec<ProviderEntry> = serde_json::from_str(&content)?;
        tracing::info!(path = %path, count = entries.len(), "Loaded provider entries from file");
        Ok(entries)
    }

    /// Save provider entries to the persisted file.
    pub fn save_entries_to_file(path: &str, entries: &[ProviderEntry]) -> Result<()> {
        if let Some(parent) = std::path::Path::new(path).parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = serde_json::to_string_pretty(entries)?;
        std::fs::write(path, content)?;
        tracing::info!(path = %path, count = entries.len(), "Saved provider entries to file");
        Ok(())
    }

    /// Rebuild the router from a list of persisted provider entries.
    /// Each entry's API key is used directly (no env var lookup).
    pub fn rebuild_from_entries(entries: &[ProviderEntry]) -> Self {
        let mut router = Self::new();
        // Store ProviderConfig versions for providers_info()
        router.provider_configs = entries
            .iter()
            .map(|e| ProviderConfig {
                id: e.id.clone(),
                name: e.name.clone(),
                env_key: String::new(), // not used for file-based entries
                base_url: e.base_url.clone(),
                default_model: e.default_model.clone(),
                context_length: e.context_length,
                models: e.models.clone(),
            })
            .collect();

        for entry in entries {
            // Skip entries without an API key (unless it's a local provider)
            if entry.api_key.is_empty() && !entry.local_endpoint() {
                tracing::warn!(id = %entry.id, "Skipping provider with empty API key");
                continue;
            }

            let openai_config = crate::openai::OpenAiConfig {
                protocol: entry.protocol,
                provider_name: entry.id.clone(),
                api_key: if entry.api_key.is_empty() {
                    "unused".to_string()
                } else {
                    entry.api_key.clone()
                },
                base_url: entry.base_url.clone(),
                model: entry.default_model.clone(),
                context_length: entry.context_length,
                include_usage: true,
            };

            router.register_openai_compatible(&entry.id, openai_config);
        }

        tracing::info!(providers = ?router.available_providers(), "Router rebuilt from file entries");
        router
    }

    /// Get a provider by model string (format: "provider:model" or just "model").
    ///
    /// The model part of the string is applied to the returned provider via
    /// [`LlmProvider::with_model`] — providers are registered with their
    /// default model only, so without this the user's model selection would
    /// be silently ignored and every request would use the default model.
    pub fn get_provider(&self, model: &str) -> Result<Arc<dyn LlmProvider>> {
        let (provider_name, model_name) = match model.find(':') {
            Some(colon_pos) => (&model[..colon_pos], &model[colon_pos + 1..]),
            None => ("openai", model),
        };

        let provider = self.providers.get(provider_name).cloned().ok_or_else(|| {
            anyhow::anyhow!(
                "当前账号未配置服务 {}。请在设置 → LLM Provider 中添加自己的 API Key。可用服务：{}",
                provider_name,
                self.available_providers().join(", ")
            )
        })?;

        if model_name.is_empty() {
            Ok(provider)
        } else {
            Ok(provider.with_model(model_name))
        }
    }

    /// Extract just the model name from a "provider:model" string.
    pub fn extract_model_name(model: &str) -> &str {
        if let Some(colon_pos) = model.find(':') {
            &model[colon_pos + 1..]
        } else {
            model
        }
    }

    /// Check whether a "provider:model" string refers to a vision-capable model
    /// (per the `vision` flag in providers.json).
    pub fn model_supports_vision(&self, model: &str) -> bool {
        let (provider_name, model_name) = match model.find(':') {
            Some(pos) => (&model[..pos], &model[pos + 1..]),
            None => ("openai", model),
        };
        self.provider_configs
            .iter()
            .filter(|c| c.id == provider_name)
            .flat_map(|c| c.models.iter())
            .any(|m| m.id == model_name && m.vision)
    }

    /// Find a vision-capable model among registered providers.
    ///
    /// If `preferred` (a "provider:model" string) is already vision-capable,
    /// it is returned as-is; otherwise the first vision-flagged model of any
    /// registered provider is returned. Returns `None` when no vision model
    /// is available.
    pub fn find_vision_model(&self, preferred: &str) -> Option<String> {
        if self.model_supports_vision(preferred) {
            return Some(preferred.to_string());
        }
        let mut candidates: Vec<&ProviderConfig> = self
            .provider_configs
            .iter()
            .filter(|c| self.providers.contains_key(&c.id))
            .collect();
        candidates.sort_by(|a, b| a.id.cmp(&b.id));
        for config in candidates {
            if let Some(m) = config.models.iter().find(|m| m.vision) {
                return Some(format!("{}:{}", config.id, m.id));
            }
        }
        None
    }

    /// List all registered provider names.
    pub fn available_providers(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.providers.keys().map(|s| s.as_str()).collect();
        names.sort();
        names
    }

    /// Get provider info with models for the API.
    /// Returns only registered (active) providers with their available models.
    pub fn providers_info(&self) -> Vec<ProviderInfo> {
        let mut result: Vec<ProviderInfo> = self
            .providers
            .keys()
            .map(|name| {
                let config = self.provider_configs.iter().find(|c| c.id == *name);
                let (display_name, models) = match config {
                    Some(c) => (c.name.clone(), c.models.clone()),
                    None => (name.clone(), Vec::new()),
                };
                ProviderInfo {
                    id: name.clone(),
                    name: display_name,
                    models,
                }
            })
            .collect();
        result.sort_by(|a, b| a.id.cmp(&b.id));
        result
    }
}

impl Default for LlmRouter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entries() -> Vec<ProviderEntry> {
        vec![
            ProviderEntry {
                protocol: Protocol::Auto,
                id: "moonshot".to_string(),
                name: "Moonshot".to_string(),
                api_key: "test-key".to_string(),
                base_url: "https://api.moonshot.cn/v1".to_string(),
                default_model: "kimi-k2.7-code".to_string(),
                context_length: 256000,
                models: vec![
                    ModelInfo {
                        id: "kimi-k2.6".to_string(),
                        name: "Kimi K2.6".to_string(),
                        context_length: 256000,
                        vision: true,
                    },
                    ModelInfo {
                        id: "kimi-k3".to_string(),
                        name: "Kimi K3".to_string(),
                        context_length: 256000,
                        vision: true,
                    },
                    ModelInfo {
                        id: "kimi-k2.7-code".to_string(),
                        name: "Kimi K2.7".to_string(),
                        context_length: 256000,
                        vision: false,
                    },
                ],
            },
            ProviderEntry {
                protocol: Protocol::Auto,
                id: "llamacpp".to_string(),
                name: "Local".to_string(),
                api_key: String::new(),
                base_url: "http://localhost:20261/v1".to_string(),
                default_model: "qwen3.5-35b-a3b".to_string(),
                context_length: 131072,
                models: vec![ModelInfo {
                    id: "qwen3.5-35b-a3b".to_string(),
                    name: "Qwen3.5 35B-A3B".to_string(),
                    context_length: 131072,
                    vision: false,
                }],
            },
        ]
    }

    #[test]
    fn vision_flag_roundtrips_through_file() {
        let dir = std::env::temp_dir().join(format!("jcowork-router-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("providers.json").to_str().unwrap().to_string();

        let entries = sample_entries();
        save_entries_to_file_static(&path, &entries).unwrap();

        let loaded = LlmRouter::load_entries_from_file(&path).unwrap();
        assert!(
            loaded[0].models[0].vision,
            "kimi-k2.6 vision should survive save/load"
        );
        assert!(
            loaded[0].models[1].vision,
            "kimi-k3 vision should survive save/load"
        );
        assert!(!loaded[0].models[2].vision);
        assert!(!loaded[1].models[0].vision);

        std::fs::remove_dir_all(&dir).ok();
    }

    fn save_entries_to_file_static(path: &str, entries: &[ProviderEntry]) -> Result<()> {
        LlmRouter::save_entries_to_file(path, entries)
    }

    #[test]
    fn rebuild_from_entries_enables_vision_lookup() {
        let router = LlmRouter::rebuild_from_entries(&sample_entries());

        assert!(router.model_supports_vision("moonshot:kimi-k2.6"));
        assert!(router.model_supports_vision("moonshot:kimi-k3"));
        assert!(!router.model_supports_vision("moonshot:kimi-k2.7-code"));
        assert!(!router.model_supports_vision("moonshot:nonexistent"));

        // Preferred model is vision-capable → returned as-is
        assert_eq!(
            router.find_vision_model("moonshot:kimi-k2.6"),
            Some("moonshot:kimi-k2.6".to_string())
        );
        // Preferred model is text-only → falls back to the first vision model
        assert_eq!(
            router.find_vision_model("moonshot:kimi-k2.7-code"),
            Some("moonshot:kimi-k2.6".to_string())
        );
    }

    #[test]
    fn find_vision_model_returns_none_when_no_vision_model() {
        let mut entries = sample_entries();
        for e in &mut entries {
            for m in &mut e.models {
                m.vision = false;
            }
        }
        let router = LlmRouter::rebuild_from_entries(&entries);
        assert_eq!(router.find_vision_model("moonshot:kimi-k2.7-code"), None);
    }

    #[test]
    fn legacy_entries_without_vision_field_default_to_false() {
        let legacy = r#"[{
            "id": "moonshot",
            "name": "Moonshot",
            "api_key": "test-key",
            "base_url": "https://api.moonshot.cn/v1",
            "default_model": "kimi-k2.6",
            "context_length": 256000,
            "models": [{
                "id": "kimi-k2.6",
                "name": "Kimi K2.6",
                "context_length": 256000
            }]
        }]"#;
        let entries: Vec<ProviderEntry> = serde_json::from_str(legacy).unwrap();
        assert!(
            !entries[0].models[0].vision,
            "missing vision field must default to false"
        );
    }
}
