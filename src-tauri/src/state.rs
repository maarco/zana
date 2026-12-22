//! Application state shared by the live Voicebot and Preferences commands.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tokio::sync::RwLock;

fn default_allow_fallbacks() -> bool {
    true
}

/// Per-model OpenRouter provider routing preferences (`extra_body.provider`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct OpenRouterProviderPin {
    /// Ordered OpenRouter provider slugs to try first (e.g. `["together"]`).
    /// Empty means Auto (no pinned provider).
    pub order: Vec<String>,
    /// Whether OpenRouter may fall back to other healthy providers when `order` fails.
    #[serde(default = "default_allow_fallbacks", alias = "allowFallbacks")]
    pub allow_fallbacks: bool,
    /// Optional routing sort: "", "price", "throughput", or "latency".
    pub sort: String,
}

impl Default for OpenRouterProviderPin {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            allow_fallbacks: true,
            sort: String::new(),
        }
    }
}

impl OpenRouterProviderPin {
    /// Normalize provider slugs (trimmed, lowercase, spaces -> hyphens, deduplicated) and sort.
    pub fn normalized(&self) -> Self {
        let mut order = Vec::new();
        for raw in &self.order {
            let slug = crate::voicebot::normalize_provider_slug(raw);
            if !slug.is_empty() && !order.contains(&slug) {
                order.push(slug);
            }
        }
        let sort = match self.sort.trim().to_ascii_lowercase().as_str() {
            "price" => "price".to_string(),
            "throughput" => "throughput".to_string(),
            "latency" => "latency".to_string(),
            _ => String::new(),
        };
        Self {
            order,
            allow_fallbacks: self.allow_fallbacks,
            sort,
        }
    }
}

/// Normalize a model -> provider-pin map (trim & lowercase keys, drop empty keys, normalize values).
pub fn normalize_provider_pins(
    pins: &BTreeMap<String, OpenRouterProviderPin>,
) -> BTreeMap<String, OpenRouterProviderPin> {
    let mut normalized = BTreeMap::new();
    for (model, pin) in pins {
        let key = model.trim().to_ascii_lowercase();
        if !key.is_empty() {
            normalized.insert(key, pin.normalized());
        }
    }
    normalized
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CloudRewriteSettings {
    /// API key for the chat-completions compatible Voicebot provider.
    pub api_key: String,
    /// Model name sent to the Voicebot provider.
    pub model: String,
    /// HTTPS chat-completions compatible endpoint.
    pub api_url: String,
    /// Timeout used by the Preferences provider connection test.
    pub timeout_ms: u64,
    /// How much the model reasons before answering.
    pub reasoning: String,
    /// Model that reads screenshots; empty means the chat model.
    pub vision_model: String,
    /// Per-model OpenRouter provider pinning configuration (`llm.extra_body.provider`).
    #[serde(default)]
    pub provider_pins: BTreeMap<String, OpenRouterProviderPin>,
}

impl Default for CloudRewriteSettings {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            model: "gpt-4o-mini".to_string(),
            api_url: "https://api.openai.com/v1/chat/completions".to_string(),
            timeout_ms: 15_000,
            reasoning: "low".to_string(),
            vision_model: String::new(),
            provider_pins: BTreeMap::new(),
        }
    }
}

/// User settings used by the live Voicebot application.
pub const DEFAULT_VOICEBOT_TRANSCRIPT_RETENTION_DAYS: u32 = 30;
pub const MIN_VOICEBOT_TRANSCRIPT_RETENTION_DAYS: u32 = 1;
pub const MAX_VOICEBOT_TRANSCRIPT_RETENTION_DAYS: u32 = 3650;

fn default_voicebot_transcript_retention_days() -> u32 {
    DEFAULT_VOICEBOT_TRANSCRIPT_RETENTION_DAYS
}

fn default_voicebot_auto_screenshot() -> bool {
    false
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Voicebot's chat model provider configuration.
    pub cloud_rewrite: CloudRewriteSettings,
    /// Give Voicebot's agent a terminal tool.
    pub voicebot_terminal: bool,
    /// Optional zsh command whose output Voicebot gets as screen history.
    pub voicebot_context_command: String,
    /// Wake word; empty means Voicebot always answers.
    pub voicebot_wake_word: String,
    /// Voicebot's voice; empty means the default voice.
    pub voicebot_voice: String,
    /// Thinking sounds while Voicebot works out a reply.
    pub voicebot_fillers: bool,
    /// Thinking sound lines; empty means the agent's built-in set.
    pub voicebot_filler_phrases: Vec<String>,
    /// Days before the thinking sounds are made again.
    pub voicebot_filler_days: u32,
    /// Minutes without microphone sound before the orb pulses red.
    pub voicebot_mic_check_minutes: u32,
    /// The orb's visual design.
    pub voicebot_orb_design: String,
    /// Minutes Voicebot waits between mood changes of its orb.
    pub voicebot_mood_minutes: u32,
    /// Days of Voicebot transcript retained locally; older dated lines are pruned at conversation start
    #[serde(default = "default_voicebot_transcript_retention_days")]
    pub voicebot_transcript_retention_days: u32,
    /// Automatically attach a fresh main-display screenshot on each user turn (off by default; pauses on
    /// password fields or when the focused field cannot be read).
    #[serde(default = "default_voicebot_auto_screenshot")]
    pub voicebot_auto_screenshot: bool,
}

impl Settings {
    /// Load settings from disk or return the live defaults.
    pub fn load() -> Self {
        let path = Self::settings_path();

        if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(content) => match serde_json::from_str::<Settings>(&content) {
                    Ok(mut settings) => {
                        settings.normalize();
                        return settings;
                    }
                    Err(error) => log::warn!("Failed to parse settings: {error}"),
                },
                Err(error) => log::warn!("Failed to read settings: {error}"),
            }
        }

        Self::default()
    }

    /// Keep loaded values inside their supported ranges.
    fn normalize(&mut self) {
        self.voicebot_transcript_retention_days =
            if self.voicebot_transcript_retention_days < MIN_VOICEBOT_TRANSCRIPT_RETENTION_DAYS {
                DEFAULT_VOICEBOT_TRANSCRIPT_RETENTION_DAYS
            } else {
                self.voicebot_transcript_retention_days
                    .min(MAX_VOICEBOT_TRANSCRIPT_RETENTION_DAYS)
            };
        self.cloud_rewrite.provider_pins =
            normalize_provider_pins(&self.cloud_rewrite.provider_pins);
    }

    /// Save settings to the local application settings file.
    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::settings_path();

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let content = serde_json::to_string_pretty(self)?;
        std::fs::write(&path, content)?;
        log::info!("Settings saved to {path:?}");
        Ok(())
    }

    fn settings_path() -> std::path::PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("Zana")
            .join("settings.json")
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            cloud_rewrite: CloudRewriteSettings::default(),
            voicebot_terminal: false,
            voicebot_context_command: String::new(),
            voicebot_wake_word: String::new(),
            voicebot_voice: String::new(),
            voicebot_fillers: true,
            voicebot_filler_phrases: Vec::new(),
            voicebot_filler_days: 7,
            voicebot_mic_check_minutes: 2,
            voicebot_orb_design: "original".to_string(),
            voicebot_mood_minutes: 3,
            voicebot_transcript_retention_days: DEFAULT_VOICEBOT_TRANSCRIPT_RETENTION_DAYS,
            voicebot_auto_screenshot: false,
        }
    }
}

/// Global state for the live Tauri commands.
pub struct AppState {
    pub settings: RwLock<Settings>,
}

impl AppState {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            settings: RwLock::new(Settings::load()),
        })
    }

    pub async fn save_settings(&self) -> anyhow::Result<()> {
        let settings = self.settings.read().await;
        settings.save()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Settings, DEFAULT_VOICEBOT_TRANSCRIPT_RETENTION_DAYS,
        MAX_VOICEBOT_TRANSCRIPT_RETENTION_DAYS,
    };

    #[test]
    fn voicebot_transcript_retention_defaults_and_clamps() {
        assert_eq!(
            Settings::default().voicebot_transcript_retention_days,
            DEFAULT_VOICEBOT_TRANSCRIPT_RETENTION_DAYS
        );
        let mut settings = Settings {
            voicebot_transcript_retention_days: 0,
            ..Default::default()
        };
        settings.normalize();
        assert_eq!(
            settings.voicebot_transcript_retention_days,
            DEFAULT_VOICEBOT_TRANSCRIPT_RETENTION_DAYS
        );
        settings.voicebot_transcript_retention_days = u32::MAX;
        settings.normalize();
        assert_eq!(
            settings.voicebot_transcript_retention_days,
            MAX_VOICEBOT_TRANSCRIPT_RETENTION_DAYS
        );
    }

    #[test]
    fn voicebot_auto_screenshot_is_off_by_default_even_when_the_key_is_missing() {
        assert!(!Settings::default().voicebot_auto_screenshot);
        let upgraded: Settings = serde_json::from_str("{}").unwrap();
        assert!(!upgraded.voicebot_auto_screenshot);
    }
}
