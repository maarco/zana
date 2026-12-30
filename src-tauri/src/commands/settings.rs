//! Tauri commands for the live Preferences window.

use crate::state::{normalize_provider_pins, AppState, OpenRouterProviderPin, Settings};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Instant;
use tauri::{AppHandle, Emitter, State};
use tokio::time::{timeout, Duration};

#[derive(Debug, Serialize, Deserialize)]
pub struct SettingsResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiTestResponse {
    pub success: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OpenRouterProviderOption {
    pub slug: String,
    pub name: String,
    pub supports_tools: bool,
    pub supports_caching: bool,
    pub prompt_per_million: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenRouterProvidersResponse {
    pub model: String,
    pub providers: Vec<OpenRouterProviderOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OpenRouterProviderTestResult {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub latency_ms: u64,
    pub pinned_order: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_pin: Option<bool>,
    pub message: String,
}

/// Preferences edited in the live Preferences window.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preferences {
    pub rewrite_api_key: String,
    pub rewrite_model: String,
    pub rewrite_api_url: String,
    #[serde(default = "default_rewrite_timeout_ms")]
    pub rewrite_timeout_ms: u64,
    #[serde(default)]
    pub model_reasoning: String,
    #[serde(default)]
    pub vision_model: String,
    #[serde(default)]
    pub provider_pins: BTreeMap<String, OpenRouterProviderPin>,
}

fn default_rewrite_timeout_ms() -> u64 {
    15_000
}

impl Preferences {
    fn from_settings(settings: &Settings) -> Self {
        Self {
            rewrite_api_key: settings.cloud_rewrite.api_key.clone(),
            rewrite_model: settings.cloud_rewrite.model.clone(),
            rewrite_api_url: settings.cloud_rewrite.api_url.clone(),
            rewrite_timeout_ms: settings.cloud_rewrite.timeout_ms,
            model_reasoning: settings.cloud_rewrite.reasoning.clone(),
            vision_model: settings.cloud_rewrite.vision_model.clone(),
            provider_pins: settings.cloud_rewrite.provider_pins.clone(),
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.rewrite_model.trim().is_empty() {
            return Err("Rewrite model cannot be empty".to_string());
        }

        if !is_allowed_rewrite_url(&self.rewrite_api_url) {
            return Err(
                "Rewrite API URL must use https unless it is localhost or 127.0.0.1".to_string(),
            );
        }

        if !is_local_rewrite_url(&self.rewrite_api_url) && self.rewrite_api_key.trim().is_empty() {
            return Err("Rewrite API key is required for remote providers".to_string());
        }

        if self.rewrite_timeout_ms == 0 {
            return Err("Rewrite timeout must be greater than zero".to_string());
        }

        Ok(())
    }

    fn apply_to_settings(&self, settings: &mut Settings) {
        settings.cloud_rewrite = crate::state::CloudRewriteSettings {
            api_key: self.rewrite_api_key.clone(),
            model: self.rewrite_model.trim().to_string(),
            api_url: self.rewrite_api_url.trim().to_string(),
            timeout_ms: self.rewrite_timeout_ms,
            reasoning: self.model_reasoning.clone(),
            vision_model: self.vision_model.trim().to_string(),
            provider_pins: normalize_provider_pins(&self.provider_pins),
        };
    }

    fn validate_ai_test(&self) -> Result<(), String> {
        self.validate()
    }
}

fn is_local_rewrite_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    parsed.scheme().eq_ignore_ascii_case("http")
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.port().is_some()
        && matches!(
            parsed
                .host_str()
                .map(|host| host.to_ascii_lowercase())
                .as_deref(),
            Some("localhost" | "127.0.0.1" | "[::1]")
        )
}

fn is_allowed_rewrite_url(url: &str) -> bool {
    if is_local_rewrite_url(url) {
        return true;
    }
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    parsed.scheme().eq_ignore_ascii_case("https")
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.host_str().is_some()
}

fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(6))
        .build()
        .map_err(|error| format!("Could not initialize HTTP client: {error}"))
}

fn normalize_ai_test_url(url: &str) -> String {
    let trimmed = url.trim();
    if !is_local_rewrite_url(trimmed) {
        return trimmed.to_string();
    }

    match reqwest::Url::parse(trimmed) {
        Ok(mut parsed) if parsed.path() == "/" || parsed.path().is_empty() => {
            parsed.set_path("/v1/chat/completions");
            parsed.to_string()
        }
        _ => trimmed.to_string(),
    }
}

/// Load the provider fields shown in Preferences > Model.
#[tauri::command]
pub async fn get_preferences(state: State<'_, AppState>) -> Result<Preferences, String> {
    let settings = state.settings.read().await;
    Ok(Preferences::from_settings(&settings))
}

/// Persist the provider fields shown in Preferences > Model.
#[tauri::command]
pub async fn save_preferences(
    app: AppHandle,
    state: State<'_, AppState>,
    preferences: Preferences,
) -> Result<SettingsResponse, String> {
    if let Err(error) = preferences.validate() {
        return Ok(SettingsResponse {
            success: false,
            error: Some(error),
        });
    }

    let (settings, model_changed) = {
        let mut settings = state.settings.write().await;
        let before = settings.cloud_rewrite.clone();
        preferences.apply_to_settings(&mut settings);
        let after = &settings.cloud_rewrite;
        let changed = before.api_url != after.api_url
            || before.model != after.model
            || before.api_key != after.api_key
            || before.reasoning != after.reasoning
            || before.vision_model != after.vision_model
            || before.provider_pins != after.provider_pins;
        (settings.clone(), changed)
    };

    if let Err(error) = state.save_settings().await {
        return Ok(SettingsResponse {
            success: false,
            error: Some(error.to_string()),
        });
    }

    if let Err(error) = crate::voicebot::write_agent_config(&settings) {
        log::warn!("Could not update Voicebot's config: {error}");
        return Ok(SettingsResponse {
            success: false,
            error: Some(format!(
                "Saved, but Voicebot's settings file could not be written: {error}"
            )),
        });
    }

    if model_changed {
        let _ = app.emit("voicebot-config-changed", ());
    }
    log::info!("Preferences saved");

    Ok(SettingsResponse {
        success: true,
        error: None,
    })
}

/// Test the configured Voicebot provider using the current Preferences values.
#[tauri::command]
pub async fn test_ai_connection(preferences: Preferences) -> Result<AiTestResponse, String> {
    if let Err(error) = preferences.validate_ai_test() {
        return Ok(AiTestResponse {
            success: false,
            message: error,
        });
    }

    let mut request_body = json!({
        "model": preferences.rewrite_model.trim(),
        "messages": [
            {
                "role": "system",
                "content": "Reply with exactly: Zana AI test ok"
            },
            {
                "role": "user",
                "content": "Zana AI connection test."
            }
        ],
        "max_tokens": 64
    });

    if let (Some(body), serde_json::Value::Object(extra)) = (
        request_body.as_object_mut(),
        crate::voicebot::llm_extra_body_for_model(
            &preferences.rewrite_api_url,
            &preferences.model_reasoning,
            &preferences.rewrite_model,
            &preferences.provider_pins,
            false,
        ),
    ) {
        body.extend(extra);
    }

    let client = match build_http_client() {
        Ok(client) => client,
        Err(error) => {
            return Ok(AiTestResponse {
                success: false,
                message: error,
            });
        }
    };
    let url = normalize_ai_test_url(&preferences.rewrite_api_url);
    let call = async {
        let mut request = client.post(&url).json(&request_body);

        if !preferences.rewrite_api_key.trim().is_empty() {
            request = request.bearer_auth(preferences.rewrite_api_key.trim());
        }

        let response = request
            .send()
            .await
            .map_err(|error| format!("AI test request failed: {error}"))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let detail = extract_error_detail(&body);
            let message = if detail.is_empty() {
                format!("AI test failed with status {status}")
            } else {
                format!("AI test failed with status {status}: {detail}")
            };
            return Err(message);
        }

        response
            .json::<serde_json::Value>()
            .await
            .map_err(|error| format!("AI test response parse failed: {error}"))
    };

    match timeout(Duration::from_millis(preferences.rewrite_timeout_ms), call).await {
        Ok(Ok(payload)) => {
            let message = match payload.get("provider").and_then(serde_json::Value::as_str) {
                Some(provider) if !provider.trim().is_empty() => {
                    format!("AI provider responded ({})", provider.trim())
                }
                _ => "AI provider responded".to_string(),
            };
            Ok(AiTestResponse {
                success: true,
                message,
            })
        }
        Ok(Err(error)) => Ok(AiTestResponse {
            success: false,
            message: error,
        }),
        Err(_) => Ok(AiTestResponse {
            success: false,
            message: "AI test timed out".to_string(),
        }),
    }
}

fn is_safe_model_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 120
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// Validate an OpenRouter model identifier (`author/slug`, stripping optional `:variant` suffix)
/// before interpolating into the OpenRouter `/models/{author}/{slug}/endpoints` URL.
pub(crate) fn parse_openrouter_model_slug(model: &str) -> Result<(String, String), String> {
    let trimmed = model.trim();
    let base = trimmed.split(':').next().unwrap_or("").trim();
    let mut parts = base.split('/');
    let Some(author) = parts.next() else {
        return Err("Model must be in author/model format".to_string());
    };
    let Some(slug) = parts.next() else {
        return Err("Model must be in author/model format".to_string());
    };
    if parts.next().is_some() || !is_safe_model_segment(author) || !is_safe_model_segment(slug) {
        return Err("Invalid OpenRouter model identifier".to_string());
    }
    Ok((author.to_string(), slug.to_string()))
}

pub(crate) fn parse_openrouter_endpoints_json(
    payload: &serde_json::Value,
) -> Vec<OpenRouterProviderOption> {
    let Some(endpoints) = payload
        .pointer("/data/endpoints")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };

    let mut by_slug: BTreeMap<String, OpenRouterProviderOption> = BTreeMap::new();
    for endpoint in endpoints {
        let status = endpoint
            .get("status")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        if status < 0 {
            continue;
        }
        let provider_name = endpoint
            .get("provider_name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let tag = endpoint
            .get("tag")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let raw_slug = tag.split('/').next().unwrap_or("");
        let slug = if !raw_slug.is_empty() {
            crate::voicebot::normalize_provider_slug(raw_slug)
        } else {
            crate::voicebot::normalize_provider_slug(provider_name)
        };
        if slug.is_empty() {
            continue;
        }
        let name = if provider_name.is_empty() {
            slug.clone()
        } else {
            provider_name.to_string()
        };
        let supports_tools = endpoint
            .get("supported_parameters")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|params| params.iter().any(|p| p.as_str() == Some("tools")));
        let supports_caching = endpoint
            .get("supports_implicit_caching")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let prompt_per_million = endpoint
            .pointer("/pricing/prompt")
            .and_then(|value| {
                value
                    .as_str()
                    .and_then(|s| s.parse::<f64>().ok())
                    .or_else(|| value.as_f64())
            })
            .filter(|price| price.is_finite() && *price >= 0.0)
            .map(|price| price * 1_000_000.0);

        by_slug
            .entry(slug.clone())
            .and_modify(|existing| {
                existing.supports_tools |= supports_tools;
                existing.supports_caching |= supports_caching;
                if let Some(price) = prompt_per_million {
                    existing.prompt_per_million = Some(match existing.prompt_per_million {
                        Some(current) => current.min(price),
                        None => price,
                    });
                }
            })
            .or_insert(OpenRouterProviderOption {
                slug,
                name,
                supports_tools,
                supports_caching,
                prompt_per_million,
            });
    }

    let mut providers: Vec<OpenRouterProviderOption> = by_slug.into_values().collect();
    providers.sort_by(|a, b| {
        b.supports_tools.cmp(&a.supports_tools).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });
    providers
}

fn extract_error_detail(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(message) = parsed
            .pointer("/error/message")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            return message.to_string();
        }
    }
    trimmed.chars().take(240).collect()
}

fn compact_provider_key(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

pub(crate) fn provider_matches_pin(answered: &str, pinned_order: &[String]) -> bool {
    let answered_slug = crate::voicebot::normalize_provider_slug(answered);
    let answered_base = answered_slug.split('/').next().unwrap_or("");
    let answered_compact = compact_provider_key(answered_base);
    if answered_base.is_empty() {
        return false;
    }
    pinned_order.iter().any(|pin| {
        let pin_slug = crate::voicebot::normalize_provider_slug(pin);
        let pin_base = pin_slug.split('/').next().unwrap_or("");
        let pin_compact = compact_provider_key(pin_base);
        !pin_base.is_empty()
            && (pin_slug == answered_slug
                || pin_base == answered_base
                || (!answered_compact.is_empty() && pin_compact == answered_compact)
                || (answered_base == "google" && pin_base == "google-vertex")
                || (answered_base == "bedrock" && pin_base == "amazon-bedrock")
                || pin.trim().eq_ignore_ascii_case(answered.trim()))
    })
}

pub(crate) fn evaluate_openrouter_probe_response(
    payload: &serde_json::Value,
    latency_ms: u64,
    pinned_order: &[String],
) -> OpenRouterProviderTestResult {
    let provider = payload
        .get("provider")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let model = payload
        .get("model")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let matched_pin = match (&provider, pinned_order.is_empty()) {
        (Some(answered), false) => Some(provider_matches_pin(answered, pinned_order)),
        _ => None,
    };

    let message = match (&provider, matched_pin) {
        (Some(answered), Some(true)) => format!("{answered} · {latency_ms} ms (pinned)"),
        (Some(answered), Some(false)) => {
            let expected = pinned_order.first().map(String::as_str).unwrap_or("pinned");
            format!("{answered} · {latency_ms} ms (expected {expected}, fell back)")
        }
        (Some(answered), None) => format!("{answered} · {latency_ms} ms"),
        (None, _) => format!("Responded · {latency_ms} ms (provider not reported)"),
    };

    OpenRouterProviderTestResult {
        success: true,
        provider,
        model,
        latency_ms,
        pinned_order: pinned_order.to_vec(),
        matched_pin,
        message,
    }
}

/// Fetch active OpenRouter providers serving a given model for Preferences > Model.
#[tauri::command]
pub async fn list_openrouter_providers(
    model: String,
    api_url: String,
) -> Result<OpenRouterProvidersResponse, String> {
    let trimmed_model = model.trim().to_string();
    if !crate::voicebot::is_openrouter_url(&api_url) {
        return Ok(OpenRouterProvidersResponse {
            model: trimmed_model,
            providers: Vec::new(),
            error: None,
        });
    }

    let (author, slug) = match parse_openrouter_model_slug(&trimmed_model) {
        Ok(parts) => parts,
        Err(error) => {
            return Ok(OpenRouterProvidersResponse {
                model: trimmed_model,
                providers: Vec::new(),
                error: Some(error),
            });
        }
    };

    let url = format!("https://openrouter.ai/api/v1/models/{author}/{slug}/endpoints");
    let client = match build_http_client() {
        Ok(client) => client,
        Err(error) => {
            return Ok(OpenRouterProvidersResponse {
                model: trimmed_model,
                providers: Vec::new(),
                error: Some(error),
            });
        }
    };
    let call = async {
        let response = client
            .get(&url)
            .header(reqwest::header::USER_AGENT, "Zana/1.0")
            .send()
            .await
            .map_err(|error| format!("Could not reach OpenRouter: {error}"))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let detail = extract_error_detail(&body);
            return Err(if detail.is_empty() {
                format!("OpenRouter returned status {status}")
            } else {
                format!("OpenRouter returned status {status}: {detail}")
            });
        }
        response
            .json::<serde_json::Value>()
            .await
            .map_err(|error| format!("Could not parse OpenRouter provider list: {error}"))
    };

    match timeout(Duration::from_secs(8), call).await {
        Ok(Ok(payload)) => Ok(OpenRouterProvidersResponse {
            model: trimmed_model,
            providers: parse_openrouter_endpoints_json(&payload),
            error: None,
        }),
        Ok(Err(error)) => Ok(OpenRouterProvidersResponse {
            model: trimmed_model,
            providers: Vec::new(),
            error: Some(error),
        }),
        Err(_) => Ok(OpenRouterProvidersResponse {
            model: trimmed_model,
            providers: Vec::new(),
            error: Some("Timed out fetching OpenRouter providers".to_string()),
        }),
    }
}

/// Send a tiny probe completion with the current Preferences fields + OpenRouter provider pin
/// and report which provider answered plus round-trip latency in milliseconds.
#[tauri::command]
pub async fn test_openrouter_provider(
    preferences: Preferences,
) -> Result<OpenRouterProviderTestResult, String> {
    if let Err(error) = preferences.validate_ai_test() {
        return Ok(OpenRouterProviderTestResult {
            success: false,
            provider: None,
            model: None,
            latency_ms: 0,
            pinned_order: Vec::new(),
            matched_pin: None,
            message: error,
        });
    }

    if !crate::voicebot::is_openrouter_url(&preferences.rewrite_api_url) {
        return Ok(OpenRouterProviderTestResult {
            success: false,
            provider: None,
            model: None,
            latency_ms: 0,
            pinned_order: Vec::new(),
            matched_pin: None,
            message: "Provider pinning only applies to OpenRouter endpoints".to_string(),
        });
    }

    let extra_body = crate::voicebot::llm_extra_body_for_model(
        &preferences.rewrite_api_url,
        &preferences.model_reasoning,
        &preferences.rewrite_model,
        &preferences.provider_pins,
        false,
    );
    let pinned_order: Vec<String> = extra_body
        .pointer("/provider/order")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut request_body = json!({
        "model": preferences.rewrite_model.trim(),
        "messages": [
            {
                "role": "user",
                "content": "Reply with ok."
            }
        ],
        "max_tokens": 16,
        "temperature": 0
    });
    if let (Some(body), serde_json::Value::Object(extra)) =
        (request_body.as_object_mut(), extra_body)
    {
        body.extend(extra);
    }

    let client = match build_http_client() {
        Ok(client) => client,
        Err(error) => {
            return Ok(OpenRouterProviderTestResult {
                success: false,
                provider: None,
                model: None,
                latency_ms: 0,
                pinned_order,
                matched_pin: None,
                message: error,
            });
        }
    };
    let url = normalize_ai_test_url(&preferences.rewrite_api_url);
    let started = Instant::now();
    let call = async {
        let mut request = client.post(&url).json(&request_body);
        if !preferences.rewrite_api_key.trim().is_empty() {
            request = request.bearer_auth(preferences.rewrite_api_key.trim());
        }
        let response = request
            .send()
            .await
            .map_err(|error| format!("Provider test failed: {error}"))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let detail = extract_error_detail(&body);
            return Err(if detail.is_empty() {
                format!("OpenRouter error {status}")
            } else {
                format!("OpenRouter error {status}: {detail}")
            });
        }
        response
            .json::<serde_json::Value>()
            .await
            .map_err(|error| format!("Provider test response parse failed: {error}"))
    };

    let result = timeout(Duration::from_millis(preferences.rewrite_timeout_ms), call).await;
    let latency_ms = started.elapsed().as_millis() as u64;

    match result {
        Ok(Ok(payload)) => Ok(evaluate_openrouter_probe_response(
            &payload,
            latency_ms,
            &pinned_order,
        )),
        Ok(Err(error)) => Ok(OpenRouterProviderTestResult {
            success: false,
            provider: None,
            model: None,
            latency_ms,
            pinned_order,
            matched_pin: None,
            message: format!("{error} · {latency_ms} ms"),
        }),
        Err(_) => Ok(OpenRouterProviderTestResult {
            success: false,
            provider: None,
            model: None,
            latency_ms,
            pinned_order,
            matched_pin: None,
            message: format!("Provider test timed out after {latency_ms} ms"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::Preferences;

    fn test_preferences() -> Preferences {
        Preferences {
            rewrite_api_key: "sk-test".to_string(),
            rewrite_model: "gpt-4o-mini".to_string(),
            rewrite_api_url: "https://api.openai.com/v1/chat/completions".to_string(),
            rewrite_timeout_ms: 15_000,
            model_reasoning: "low".to_string(),
            vision_model: String::new(),
            provider_pins: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn remote_provider_requires_an_api_key() {
        let mut preferences = test_preferences();
        preferences.rewrite_api_key.clear();

        assert_eq!(
            preferences.validate().unwrap_err(),
            "Rewrite API key is required for remote providers"
        );
    }

    #[test]
    fn local_provider_does_not_require_an_api_key() {
        let mut preferences = test_preferences();
        preferences.rewrite_api_key.clear();
        preferences.rewrite_api_url = "http://localhost:11434/v1/chat/completions".to_string();

        assert!(preferences.validate_ai_test().is_ok());
    }

    #[test]
    fn insecure_remote_url_is_rejected() {
        let mut preferences = test_preferences();
        preferences.rewrite_api_url = "http://example.com/v1/chat/completions".to_string();

        assert_eq!(
            preferences.validate_ai_test().unwrap_err(),
            "Rewrite API URL must use https unless it is localhost or 127.0.0.1"
        );
    }

    #[test]
    fn local_server_root_is_expanded_for_connection_test() {
        assert_eq!(
            super::normalize_ai_test_url("http://localhost:11434"),
            "http://localhost:11434/v1/chat/completions"
        );
    }

    #[test]
    fn openrouter_model_slug_validation_strips_variants_and_blocks_traversal() {
        assert_eq!(
            super::parse_openrouter_model_slug("deepseek/deepseek-v4.1-flash-1214").unwrap(),
            (
                "deepseek".to_string(),
                "deepseek-v4.1-flash-1214".to_string()
            )
        );
        assert_eq!(
            super::parse_openrouter_model_slug("nvidia/nemotron-3.5-super-vl:free").unwrap(),
            ("nvidia".to_string(), "nemotron-3.5-super-vl".to_string())
        );
        for bad in [
            "",
            "gpt-4o-mini",
            "../etc/passwd",
            "deepseek/../other",
            "deepseek/a/b",
            "deepseek/model?evil=1",
            "deepseek/model#frag",
        ] {
            assert!(
                super::parse_openrouter_model_slug(bad).is_err(),
                "expected invalid slug for {bad:?}"
            );
        }
    }

    #[test]
    fn openrouter_endpoints_json_deduplicates_filters_and_sorts() {
        let payload = serde_json::json!({
            "data": {
                "endpoints": [
                    {
                        "provider_name": "Fireworks",
                        "tag": "fireworks/spot",
                        "status": 0,
                        "supported_parameters": ["tools"],
                        "supports_implicit_caching": false,
                        "pricing": { "prompt": "0.00000015" }
                    },
                    {
                        "provider_name": "Fireworks",
                        "tag": "fireworks/us",
                        "status": 0,
                        "supported_parameters": ["tools"],
                        "supports_implicit_caching": true,
                        "pricing": { "prompt": "0.00000008" }
                    },
                    {
                        "provider_name": "Relace",
                        "tag": "relace",
                        "status": -2,
                        "supported_parameters": ["tools"],
                        "pricing": { "prompt": "0.00000002" }
                    },
                    {
                        "provider_name": "StreamLake",
                        "tag": "streamlake/fp8",
                        "status": 0,
                        "supported_parameters": ["reasoning"],
                        "pricing": { "prompt": "0.00000012" }
                    },
                    {
                        "provider_name": "DeepSeek",
                        "tag": "deepseek",
                        "status": 0,
                        "supported_parameters": ["tools", "reasoning"],
                        "supports_implicit_caching": true,
                        "pricing": { "prompt": "0.00000015" }
                    }
                ]
            }
        });

        let providers = super::parse_openrouter_endpoints_json(&payload);
        let slugs: Vec<&str> = providers.iter().map(|p| p.slug.as_str()).collect();
        // Tool-capable sorted alphabetically first, then non-tool providers; status < 0 excluded.
        assert_eq!(slugs, vec!["deepseek", "fireworks", "streamlake"]);
        let fw = providers.iter().find(|p| p.slug == "fireworks").unwrap();
        assert!(fw.supports_tools);
        assert!(fw.supports_caching);
        assert!((fw.prompt_per_million.unwrap() - 0.08).abs() < 1e-6);
    }

    #[test]
    fn evaluate_probe_response_checks_pin_matches_and_fallbacks() {
        let matched = super::evaluate_openrouter_probe_response(
            &serde_json::json!({
                "provider": "Together",
                "model": "deepseek/deepseek-v4.1-flash-1214"
            }),
            342,
            &["together".to_string()],
        );
        assert!(matched.success);
        assert_eq!(matched.provider.as_deref(), Some("Together"));
        assert_eq!(matched.latency_ms, 342);
        assert_eq!(matched.matched_pin, Some(true));
        assert!(matched.message.contains("Together") && matched.message.contains("342 ms"));

        let google = super::evaluate_openrouter_probe_response(
            &serde_json::json!({ "provider": "Google" }),
            210,
            &["google-vertex".to_string()],
        );
        assert_eq!(google.matched_pin, Some(true));

        let moonshot = super::evaluate_openrouter_probe_response(
            &serde_json::json!({ "provider": "Moonshot AI" }),
            280,
            &["moonshotai".to_string()],
        );
        assert_eq!(moonshot.matched_pin, Some(true));

        let fallback = super::evaluate_openrouter_probe_response(
            &serde_json::json!({ "provider": "Hyperbolic" }),
            12400,
            &["together".to_string()],
        );
        assert_eq!(fallback.matched_pin, Some(false));
        assert!(fallback.message.contains("Hyperbolic") && fallback.message.contains("fell back"));

        let auto = super::evaluate_openrouter_probe_response(
            &serde_json::json!({ "provider": "Fireworks" }),
            195,
            &[],
        );
        assert_eq!(auto.matched_pin, None);
        assert_eq!(auto.message, "Fireworks · 195 ms");
    }

    #[test]
    fn userinfo_spoofed_and_plaintext_openrouter_urls_are_rejected() {
        let mut preferences = test_preferences();
        for bad_url in [
            "http://localhost:80@openrouter.ai/api/v1/chat/completions",
            "http://localhost:80@attacker.example/v1/chat/completions",
            "http://openrouter.ai/api/v1/chat/completions",
            "https://user:pass@openrouter.ai/api/v1/chat/completions",
        ] {
            preferences.rewrite_api_url = bad_url.to_string();
            assert!(
                preferences.validate().is_err(),
                "expected URL validation to reject {bad_url}"
            );
            assert!(
                !crate::voicebot::is_openrouter_url(bad_url),
                "expected is_openrouter_url to reject {bad_url}"
            );
        }

        preferences.rewrite_api_url =
            "  HTTPS://openrouter.ai/api/v1/chat/completions  ".to_string();
        assert!(preferences.validate().is_ok());
        assert!(crate::voicebot::is_openrouter_url(
            &preferences.rewrite_api_url
        ));
    }

    #[test]
    fn legacy_settings_json_without_provider_pins_deserializes_cleanly() {
        let legacy = r#"{
            "cloud_rewrite": {
                "api_key": "k",
                "model": "deepseek/deepseek-v4.1-flash-1214",
                "api_url": "https://openrouter.ai/api/v1/chat/completions",
                "timeout_ms": 15000,
                "reasoning": "off",
                "vision_model": ""
            }
        }"#;
        let settings: crate::state::Settings = serde_json::from_str(legacy).unwrap();
        assert!(settings.cloud_rewrite.provider_pins.is_empty());
        assert_eq!(settings.cloud_rewrite.reasoning, "off");
    }
}
