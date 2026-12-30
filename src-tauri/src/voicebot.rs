//! Voicebot: Zana's optional LiveKit voice agent (macOS).
//!
//! Zana supervises three child processes: livekit-server, the speech server
//! (voice_server.py) and the agent (agent.py). Their code ships in the app
//! bundle (`Resources/voicebot`); everything per-user lives in the Voicebot
//! home folder inside Zana's config directory: the Python venv, `.env`,
//! `system_prompt.md`, `config.json`, `mcp.json`, downloaded voices and logs.
//! LiveKit gets fresh random keys and free ports on every start, and Zana mints
//! the join token itself.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const VIBEVOICE_COMMIT: &str = "07cb79feadd2d3fd7f47530d4c964a12857936a0";
const STOCK_VOICES: [&str; 7] = [
    "en-Carter_man",
    "en-Davis_man",
    "en-Emma_woman",
    "en-Frank_man",
    "en-Grace_woman",
    "en-Mike_man",
    "in-Samuel_man",
];
const SETUP_STEPS: u8 = 5;
const RETRY_DELAYS_SECS: [u64; 6] = [1, 2, 4, 8, 15, 30];
#[cfg(unix)]
const GIB: u64 = 1024 * 1024 * 1024;
#[cfg(unix)]
const REQUIRED_FREE_SPACE_BYTES: u64 = 10 * GIB;
// Hugging Face ids, the defaults from voice_server.py. ponytail: env overrides of these ids are not read here.
#[cfg(unix)]
const SPEECH_MODELS: [&str; 2] = [
    "microsoft/VibeVoice-Realtime-0.5B",
    "mlx-community/parakeet-tdt-0.6b-v3",
];
#[cfg(unix)]
const APPLE_SILICON_ARCH: &str = "aarch64";
#[cfg(unix)]
const APPLE_SILICON_REQUIRED: &str = "Voicebot needs a Mac with Apple silicon";

#[cfg(unix)]
fn require_apple_silicon(arch: &str) -> Result<(), &'static str> {
    if arch == APPLE_SILICON_ARCH {
        Ok(())
    } else {
        Err(APPLE_SILICON_REQUIRED)
    }
}

/// Files the bundle ships (tauri.conf.json bundle.resources maps the same list).
/// tool_guidance.md is app-owned; Python reads it from this code directory and
/// never copies it into the user's editable system_prompt.md.
pub const CODE_FILES: [&str; 21] = [
    "agent.py",
    "voice_server.py",
    "generation_health.py",
    "startup_retry.py",
    "port_reporting.py",
    "speech.py",
    "listening.py",
    "jobs.py",
    "recall.py",
    "memory_pass.py",
    "retention.py",
    "fillers.py",
    "orb_state.py",
    "ui_control.py",
    "voiceprint.py",
    "updater.py",
    "prompt_guidance.py",
    "tool_guidance.md",
    "system_prompt.default.md",
    "requirements.txt",
    "requirements-nodeps.txt",
];

/// The Voicebot home folder: `<config dir>/Zana/voicebot`.
pub fn home_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Zana")
        .join("voicebot")
}

/// Cache roots owned by this Voicebot installation. Keeping model and uv
/// caches below the app-owned folder prevents cleanup from guessing which
/// entries in a shared user cache belong to Zana.
pub fn cache_dir(home: &Path) -> PathBuf {
    home.join("cache")
}

pub fn huggingface_cache_dir(home: &Path) -> PathBuf {
    cache_dir(home).join("huggingface")
}

pub fn uv_cache_dir(home: &Path) -> PathBuf {
    cache_dir(home).join("uv")
}

fn set_cache_environment(command: &mut std::process::Command, home: &Path) {
    let cache = cache_dir(home);
    let huggingface = huggingface_cache_dir(home);
    let huggingface_hub = huggingface.join("hub");
    let uv = uv_cache_dir(home);
    command
        .env("XDG_CACHE_HOME", &cache)
        .env("HF_HOME", &huggingface)
        .env("HF_HUB_CACHE", &huggingface_hub)
        .env("UV_CACHE_DIR", &uv);
}

/// Hugging Face model folders Voicebot loads, named as the Hub stores them.
/// Parakeet and VibeVoice come from voice_server.py; the turn detector comes
/// from livekit-plugins-turn-detector (its HG_MODEL).
const MODEL_FOLDERS: [&str; 3] = [
    "models--mlx-community--parakeet-tdt-0.6b-v3",
    "models--microsoft--VibeVoice-Realtime-0.5B",
    "models--livekit--turn-detector",
];

/// One-time move of Voicebot's model folders from the shared Hugging Face cache
/// into `new_hub`, so an upgrade does not download them again. Only the exact
/// names in MODEL_FOLDERS move, and only when `new_hub` lacks them. Symlinks are
/// never followed. Returns the folders moved. A failed move is logged, and that
/// model downloads again.
pub fn migrate_legacy_model_folders(legacy_hf_home: &Path, new_hub: &Path) -> Vec<String> {
    let legacy_hub = legacy_hf_home.join("hub");
    let mut moved = Vec::new();
    if !is_plain_dir(legacy_hf_home) || !is_plain_dir(&legacy_hub) {
        return moved;
    }
    for name in MODEL_FOLDERS {
        let from = legacy_hub.join(name);
        let to = new_hub.join(name);
        if !is_plain_dir(&from) || std::fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        match std::fs::create_dir_all(new_hub).and_then(|()| std::fs::rename(&from, &to)) {
            Ok(()) => {
                log::info!("[Voicebot] moved {name} from the shared Hugging Face cache");
                moved.push(name.to_string());
            }
            Err(error) => {
                log::error!("[Voicebot] could not move {name}; it will download again: {error}")
            }
        }
    }
    moved
}

/// A real directory. A symlink is never treated as one, even when it points at one.
fn is_plain_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Where the agent code lives: `ZANA_VOICEBOT_DIR` for development, else the bundled resources.
pub fn code_dir(resource_dir: Option<PathBuf>) -> PathBuf {
    std::env::var_os("ZANA_VOICEBOT_DIR")
        .map(PathBuf::from)
        .or_else(|| resource_dir.map(|d| d.join("voicebot")))
        .unwrap_or_else(|| PathBuf::from("voicebot"))
}

/// Seed only the user's personal prompt from the shipped default, and only when missing.
/// App-owned tool guidance stays in the bundled code directory and is assembled by Python.
fn ensure_prompt_at(home: &Path, code: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(home)?;
    let prompt = home.join("system_prompt.md");
    if !prompt.exists() {
        std::fs::copy(code.join("system_prompt.default.md"), &prompt)?;
    }
    Ok(prompt)
}

pub fn ensure_prompt(code: &Path) -> std::io::Result<PathBuf> {
    ensure_prompt_at(&home_dir(), code)
}

/// Settings the agent reads at the start of every conversation: its switches and the chat
/// model from Preferences > Model. The file holds the API key, so only the user can read it.
pub fn write_agent_config(settings: &crate::state::Settings) -> std::io::Result<()> {
    write_agent_config_at(&home_dir(), settings)
}

pub fn write_agent_config_at(
    home: &Path,
    settings: &crate::state::Settings,
) -> std::io::Result<()> {
    std::fs::create_dir_all(home)?;
    let path = home.join("config.json");
    // Merge: keys the agent owns (such as its name) stay.
    let mut config: serde_json::Map<String, serde_json::Value> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    config.insert("terminal".into(), settings.voicebot_terminal.into());
    config.insert(
        "wake_word".into(),
        settings.voicebot_wake_word.trim().into(),
    );
    let model = &settings.cloud_rewrite;
    let normalized_pins = crate::state::normalize_provider_pins(&model.provider_pins);
    let extra_body = llm_extra_body_for_model(
        &model.api_url,
        &model.reasoning,
        &model.model,
        &normalized_pins,
        true,
    );
    let mut llm = serde_json::Map::new();
    llm.insert("base_url".into(), llm_base_url(&model.api_url).into());
    llm.insert("model".into(), model.model.trim().into());
    llm.insert("api_key".into(), model.api_key.trim().into());
    llm.insert("extra_body".into(), extra_body);
    llm.insert("vision_model".into(), model.vision_model.trim().into());
    if is_openrouter_url(&model.api_url) && !normalized_pins.is_empty() {
        let mut pins_json = serde_json::Map::new();
        for (pin_model, pin) in &normalized_pins {
            let value = provider_pin_to_json(pin).unwrap_or_else(|| serde_json::json!({}));
            pins_json.insert(pin_model.clone(), value);
        }
        llm.insert("provider_pins".into(), serde_json::Value::Object(pins_json));
    }
    config.insert("llm".into(), serde_json::Value::Object(llm));
    config.insert("voice".into(), settings.voicebot_voice.trim().into());
    config.insert("mood_minutes".into(), settings.voicebot_mood_minutes.into());
    config.insert(
        "transcript_retention_days".into(),
        settings.voicebot_transcript_retention_days.into(),
    );
    config.insert(
        "auto_screenshot".into(),
        settings.voicebot_auto_screenshot.into(),
    );
    config.insert(
        "fillers".into(),
        serde_json::json!({
            "on": settings.voicebot_fillers,
            "phrases": settings.voicebot_filler_phrases,
            "days": settings.voicebot_filler_days,
        }),
    );
    write_private(&path, &serde_json::Value::Object(config).to_string())
}

/// Write a file only the user can read: a temp file created with mode 0600 (never briefly
/// readable by others) is filled, then renamed over the target in one step.
pub fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        let mut file = options.open(&tmp)?;
        // a temp file left by a crash keeps its old mode; tighten it before the key goes in
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    #[cfg(not(unix))]
    options.open(&tmp)?.write_all(text.as_bytes())?;
    std::fs::rename(&tmp, path)
}

pub const DEEPSEEK_V4_1_FLASH_MODEL: &str = "deepseek/deepseek-v4.1-flash-1214";

/// True only when the URL is HTTPS targeting openrouter.ai (or a subdomain) with no userinfo.
pub fn is_openrouter_url(api_url: &str) -> bool {
    let trimmed = api_url.trim();
    if trimmed.is_empty() {
        return false;
    }
    match reqwest::Url::parse(trimmed) {
        Ok(url) => {
            url.scheme().eq_ignore_ascii_case("https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.host_str().is_some_and(|host| {
                    let host = host.to_ascii_lowercase();
                    host == "openrouter.ai" || host.ends_with(".openrouter.ai")
                })
        }
        Err(_) => false,
    }
}

/// Normalize an OpenRouter provider slug or endpoint tag (trim, lowercase, spaces to hyphens).
pub fn normalize_provider_slug(raw: &str) -> String {
    raw.split('/')
        .map(|segment| {
            segment
                .split_whitespace()
                .collect::<Vec<_>>()
                .join("-")
                .to_ascii_lowercase()
        })
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// Default single-provider OpenRouter pin for models that bounce across unstable hosts.
pub fn default_openrouter_provider_pin(model: &str) -> Option<crate::state::OpenRouterProviderPin> {
    let base = model
        .trim()
        .to_ascii_lowercase()
        .split(':')
        .next()
        .unwrap_or("")
        .to_string();
    if base == DEEPSEEK_V4_1_FLASH_MODEL || base.starts_with("deepseek/deepseek-v4.1-flash") {
        Some(crate::state::OpenRouterProviderPin {
            order: vec!["together".to_string()],
            allow_fallbacks: true,
            sort: "throughput".to_string(),
        })
    } else {
        None
    }
}

/// Serialize a normalized OpenRouter provider pin into OpenRouter's `provider` object.
/// Returns `None` when the pin represents Auto (no `order`, no `sort`, `allow_fallbacks: true`).
pub fn provider_pin_to_json(
    pin: &crate::state::OpenRouterProviderPin,
) -> Option<serde_json::Value> {
    let pin = pin.normalized();
    let mut map = serde_json::Map::new();
    if !pin.order.is_empty() {
        map.insert(
            "order".into(),
            serde_json::Value::Array(
                pin.order
                    .iter()
                    .map(|slug| serde_json::Value::String(slug.clone()))
                    .collect(),
            ),
        );
    }
    if !pin.sort.is_empty() {
        map.insert("sort".into(), serde_json::Value::String(pin.sort.clone()));
    }
    if !map.is_empty() || !pin.allow_fallbacks {
        map.insert(
            "allow_fallbacks".into(),
            serde_json::Value::Bool(pin.allow_fallbacks),
        );
    }
    if map.is_empty() {
        None
    } else {
        Some(serde_json::Value::Object(map))
    }
}

fn find_provider_pin<'a>(
    model: &str,
    pins: &'a std::collections::BTreeMap<String, crate::state::OpenRouterProviderPin>,
) -> Option<&'a crate::state::OpenRouterProviderPin> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(pin) = pins.get(trimmed) {
        return Some(pin);
    }
    let lowered = trimmed.to_ascii_lowercase();
    pins.iter()
        .find(|(key, _)| key.trim().to_ascii_lowercase() == lowered)
        .map(|(_, pin)| pin)
}

/// Extra request fields for the model's reasoning setting. OpenRouter takes a `reasoning`
/// object (an effort, or enabled: false for Off); other OpenAI-compatible servers take
/// `reasoning_effort` and have no Off. "default" sends nothing and leaves it to the model.
pub fn llm_extra_body(api_url: &str, reasoning: &str) -> serde_json::Value {
    let openrouter = is_openrouter_url(api_url);
    match (reasoning.trim(), openrouter) {
        ("off", true) => serde_json::json!({ "reasoning": { "enabled": false } }),
        (effort @ ("low" | "medium" | "high"), true) => {
            serde_json::json!({ "reasoning": { "effort": effort, "exclude": true } })
        }
        (effort @ ("low" | "medium" | "high"), false) => {
            serde_json::json!({ "reasoning_effort": effort })
        }
        _ => serde_json::json!({}),
    }
}

/// Merge reasoning extra_body with the effective OpenRouter `provider` routing block for `model`.
/// When `include_explicit_auto` is true (writing `config.json`), an explicit Auto override for a
/// model that has a built-in default emits `"provider": {}` so Python knows not to re-apply the
/// default. When sending a live HTTP request to OpenRouter, pass `include_explicit_auto = false`.
pub fn llm_extra_body_for_model(
    api_url: &str,
    reasoning: &str,
    model: &str,
    pins: &std::collections::BTreeMap<String, crate::state::OpenRouterProviderPin>,
    include_explicit_auto: bool,
) -> serde_json::Value {
    let mut body = llm_extra_body(api_url, reasoning);
    if !is_openrouter_url(api_url) {
        return body;
    }
    let Some(map) = body.as_object_mut() else {
        return body;
    };
    if let Some(explicit) = find_provider_pin(model, pins) {
        if let Some(provider_json) = provider_pin_to_json(explicit) {
            map.insert("provider".into(), provider_json);
        } else if include_explicit_auto && default_openrouter_provider_pin(model).is_some() {
            map.insert("provider".into(), serde_json::json!({}));
        }
    } else if let Some(default_pin) = default_openrouter_provider_pin(model) {
        if let Some(provider_json) = provider_pin_to_json(&default_pin) {
            map.insert("provider".into(), provider_json);
        }
    }
    body
}

/// Voices the speech server can use: the stock VibeVoice voices plus any `.pt` voice in
/// the Voicebot folder's voices/custom.
pub fn voices() -> Vec<String> {
    let mut names: Vec<String> = STOCK_VOICES.iter().map(|v| v.to_string()).collect();
    if let Ok(entries) = std::fs::read_dir(home_dir().join("voices").join("custom")) {
        for path in entries.flatten().map(|e| e.path()) {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string);
            if let (Some(stem), true) = (stem, path.extension().is_some_and(|e| e == "pt")) {
                if !names.contains(&stem) {
                    names.push(stem);
                }
            }
        }
    }
    names
}

/// The OpenAI-compatible base URL for a chat-completions endpoint: ".../v1/chat/completions"
/// becomes ".../v1", and a bare server root (a local server) gets "/v1".
pub fn llm_base_url(api_url: &str) -> String {
    let url = api_url.trim().trim_end_matches('/');
    let url = url.strip_suffix("/chat/completions").unwrap_or(url);
    match url.split_once("://") {
        Some((_, rest)) if !rest.contains('/') => format!("{url}/v1"),
        _ => url.to_string(),
    }
}

fn conversation_artifact_id(id: &str) -> Result<&str, String> {
    if id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(id)
    } else {
        Err("Invalid conversation id".into())
    }
}

/// A fresh screenshot for one conversation's vision tool, scaled down to keep it cheap.
pub fn screenshot(conversation_id: &str) -> Result<PathBuf, String> {
    let conversation_id = conversation_artifact_id(conversation_id)?;
    if !crate::onboarding::check_screen_recording() {
        crate::onboarding::open_screen_recording_settings();
        return Err("Screen Recording permission is off. System Settings is open to Privacy & Security > Screen Recording; allow Zana, then retry. If it is still denied, quit and reopen Zana.".into());
    }

    let path = home_dir().join(format!("screen-{conversation_id}.jpg"));
    let ok = std::process::Command::new("/usr/sbin/screencapture")
        .args(["-x", "-t", "jpg"])
        .arg(&path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok || !path.is_file() {
        return Err("Screen capture failed. Check Screen Recording permission in System Settings, then retry.".into());
    }
    let _ = std::process::Command::new("/usr/bin/sips")
        .args(["-Z", "1600"])
        .arg(&path)
        .output();
    Ok(path)
}

/// Clear only the Voicebot transcript and its unread marker, sharing the sidecar lock with Python.
pub fn clear_transcript_at(home: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(home)?;
    let path = home.join("transcript.md");
    let lock_path = path.with_extension("md.lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    lock.lock()?;
    std::fs::write(&path, b"")?;
    std::fs::write(home.join("transcript.read"), b"0")?;
    Ok(())
}

pub fn clear_transcript() -> Result<(), String> {
    clear_transcript_at(&home_dir()).map_err(|error| error.to_string())
}

/// A command-line tool from PATH or the usual install folders (apps opened from
/// Finder do not get the shell's PATH).
pub fn find_tool(name: &str) -> Option<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        home.join(".local/bin"),
        home.join(".cargo/bin"),
    ]);
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

// ---------------------------------------------------------------------------
// LiveKit join token (HS256 JWT)
// ---------------------------------------------------------------------------

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner_pad: Vec<u8> = block.iter().map(|b| b ^ 0x36).collect();
    let outer_pad: Vec<u8> = block.iter().map(|b| b ^ 0x5c).collect();
    let inner = Sha256::new()
        .chain_update(&inner_pad)
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(&outer_pad)
        .chain_update(inner)
        .finalize()
        .into()
}

/// A LiveKit access token that lets `identity` join `room` for `ttl`.
pub fn mint_token(key: &str, secret: &str, identity: &str, room: &str, ttl: Duration) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
    let claims = serde_json::json!({
        "iss": key,
        "sub": identity,
        "name": identity,
        "nbf": now.saturating_sub(10),
        "attributes": { "client": "zana" },
        "exp": now + ttl.as_secs(),
        "video": {
            "roomJoin": true,
            "room": room,
            "canPublish": true,
            "canSubscribe": true,
            "canPublishData": true,
            "canUpdateOwnMetadata": true
        }
    });
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    let signing_input = format!("{header}.{payload}");
    let signature =
        URL_SAFE_NO_PAD.encode(hmac_sha256(secret.as_bytes(), signing_input.as_bytes()));
    format!("{signing_input}.{signature}")
}

// ---------------------------------------------------------------------------
// Supervisor
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct SetupProgress {
    pub current: u8,
    pub total: u8,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    /// off, installing, starting, loading, ready, error.
    pub stage: String,
    pub detail: String,
    pub progress: Option<SetupProgress>,
    /// A parsed `brew install ...` command for missing Homebrew tools.
    pub install_command: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Join {
    pub url: String,
    pub token: String,
    pub room: String,
}

struct Running {
    url: String,
    key: String,
    secret: String,
    livekit_port: u16,
    voice_port: u16,
}

#[derive(Default)]
struct Inner {
    status: Option<Status>,
    running: Option<Running>,
    children: Vec<(String, std::process::Child)>,
    enabled: bool,
}

fn state() -> &'static Mutex<Inner> {
    static STATE: OnceLock<Mutex<Inner>> = OnceLock::new();
    STATE.get_or_init(Mutex::default)
}

fn lifecycle_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(Mutex::default)
}

fn set_enabled(enabled: bool) {
    state().lock().unwrap().enabled = enabled;
}

fn is_enabled() -> bool {
    state().lock().unwrap().enabled
}

fn set_status(stage: &str, detail: impl Into<String>) {
    set_status_with_progress(stage, detail.into(), None);
}

fn set_progress(stage: &str, current: u8, total: u8, detail: impl Into<String>) {
    set_status_with_progress(stage, detail.into(), Some(SetupProgress { current, total }));
}

fn set_status_with_progress(stage: &str, detail: String, progress: Option<SetupProgress>) {
    let install_command = install_command_from_detail(&detail);
    log::info!("[Voicebot] {stage}: {detail}");
    state().lock().unwrap().status = Some(Status {
        stage: stage.into(),
        detail,
        progress,
        install_command,
    });
}

fn install_command_from_detail(detail: &str) -> Option<String> {
    let command = detail
        .split_once("(brew install ")?
        .1
        .split(')')
        .next()?
        .trim();
    (!command.is_empty()).then(|| format!("brew install {command}"))
}

pub fn status() -> Status {
    state().lock().unwrap().status.clone().unwrap_or(Status {
        stage: "off".into(),
        detail: "Voicebot Mode is off".into(),
        progress: None,
        install_command: None,
    })
}

/// A join token for a fresh room (a new conversation each call).
pub fn join() -> Result<Join, String> {
    let guard = state().lock().unwrap();
    let running = guard
        .running
        .as_ref()
        .filter(|_| guard.status.as_ref().is_some_and(|s| s.stage == "ready"))
        .ok_or_else(|| format!("Voicebot is not ready ({})", status_text(&guard.status)))?;
    let room = format!("zana-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    Ok(Join {
        url: running.url.clone(),
        token: mint_token(
            &running.key,
            &running.secret,
            "zana-user",
            &room,
            Duration::from_secs(12 * 3600),
        ),
        room,
    })
}

fn status_text(status: &Option<Status>) -> String {
    status
        .as_ref()
        .map(|s| s.detail.clone())
        .unwrap_or_else(|| "off".into())
}

/// Start everything on a background thread; progress shows through `status()`.
pub fn start(code: PathBuf) -> Result<(), String> {
    {
        // `enabled` is the lifecycle flag: stop() and a permanent failure clear it, so a
        // stale "ready" status after stop() never blocks a restart.
        let mut guard = state().lock().unwrap();
        if guard.enabled {
            let stage = guard
                .status
                .as_ref()
                .map_or("starting", |s| s.stage.as_str());
            return Err(format!("Voicebot is already {stage}"));
        }
        guard.enabled = true;
    }
    set_status("starting", "Starting Voicebot");
    std::thread::spawn(move || {
        if let Err(e) = run(&code) {
            if !is_enabled() {
                return;
            }
            log::error!("[Voicebot] {e}");
            fail_permanently(e);
            return;
        }
        supervise(&code);
    });
    Ok(())
}

#[cfg(unix)]
fn run(code: &Path) -> Result<(), String> {
    let home = home_dir();
    let logs = home.join("logs");
    std::fs::create_dir_all(&logs).map_err(|e| e.to_string())?;
    sweep_orphans(&home);
    ensure_prompt(code).map_err(|e| format!("Could not set up {}: {e}", home.display()))?;
    // Before bootstrap or a server can download anything, move the models already on disk.
    if let Some(legacy) = dirs::home_dir().map(|user_home| user_home.join(".cache/huggingface")) {
        migrate_legacy_model_folders(&legacy, &huggingface_cache_dir(&home).join("hub"));
    }

    set_progress(
        "installing",
        1,
        SETUP_STEPS,
        "Checking Voicebot prerequisites",
    );
    let livekit = find_tool("livekit-server")
        .ok_or("livekit-server is not installed (brew install livekit)")?;
    // Decided before bootstrap installs the venv; the speech-model check below uses it.
    let pending = downloads_pending(
        home.join("venv/bin/python").is_file(),
        &huggingface_cache_dir(&home).join("hub"),
    );
    let python = bootstrap(code, &home, &logs)?;
    fetch_voices(&home)?;

    let path_env = child_path();
    let key = format!("zana{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let secret = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let lk_port = free_tcp_port()?;
    let rtc_tcp = free_tcp_port()?;
    let rtc_udp = free_udp_port()?;
    let url = format!("ws://127.0.0.1:{lk_port}");

    set_progress("starting", 4, SETUP_STEPS, "Starting LiveKit");
    let config = format!(
        "port: {lk_port}\nbind_addresses:\n  - 127.0.0.1\nrtc:\n  tcp_port: {rtc_tcp}\n  udp_port: {rtc_udp}\n  use_external_ip: false\nlogging:\n  level: info\n"
    );
    spawn(
        "livekit",
        std::process::Command::new(&livekit)
            .args(["--node-ip", "127.0.0.1"])
            .env("LIVEKIT_CONFIG", config)
            .env("LIVEKIT_KEYS", format!("{key}: {secret}")),
        &logs,
        &home,
    )?;
    wait_until(Duration::from_secs(20), "LiveKit did not start", || {
        std::net::TcpStream::connect(("127.0.0.1", lk_port)).is_ok()
    })?;

    if pending {
        check_free_space(&home, "the local speech models")?;
    }
    set_progress(
        "loading",
        SETUP_STEPS,
        SETUP_STEPS,
        "Loading speech models (first start can take a few minutes)",
    );
    let common = |cmd: &mut std::process::Command| {
        cmd.current_dir(code)
            .env("PATH", &path_env)
            .env("VOICEBOT_HOME", &home)
            .env("TOKENIZERS_PARALLELISM", "false")
            .env("PYTHONUNBUFFERED", "1")
            // never write bytecode next to the code: in a signed .app that breaks the seal
            .env("PYTHONPYCACHEPREFIX", home.join("pycache"));
        set_cache_environment(cmd, &home);
    };
    let voice_port_file = home.join("voice-server.port");
    let _ = std::fs::remove_file(&voice_port_file);
    let mut voice = std::process::Command::new(&python);
    voice
        .arg("voice_server.py")
        .env("VOICE_SERVER_PORT", "0")
        .env("VOICE_SERVER_PORT_FILE", &voice_port_file);
    common(&mut voice);
    spawn("voice", &mut voice, &logs, &home)?;
    let mut voice_port = None;
    wait_until(
        Duration::from_secs(600),
        "The speech server did not bind; see logs/voice.log",
        || {
            voice_port = read_voice_port(&voice_port_file);
            voice_port.is_some()
        },
    )?;
    let voice_port =
        voice_port.ok_or_else(|| "The speech server did not report its port".to_owned())?;
    let health = format!("http://127.0.0.1:{voice_port}/health");
    wait_until(
        Duration::from_secs(20),
        "The speech server did not become healthy; see logs/voice.log",
        || {
            std::process::Command::new("curl")
                .args(["-sf", "-m", "2", &health])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        },
    )?;

    set_progress("loading", SETUP_STEPS, SETUP_STEPS, "Starting the agent");
    let mut agent = std::process::Command::new(&python);
    agent
        .args(["agent.py", "start"])
        .env("LIVEKIT_URL", &url)
        .env("LIVEKIT_API_KEY", &key)
        .env("LIVEKIT_API_SECRET", &secret)
        .env(
            "VOICE_SERVER_URL",
            format!("http://127.0.0.1:{voice_port}/v1"),
        );
    common(&mut agent);
    spawn("agent", &mut agent, &logs, &home)?;
    let agent_log = logs.join("agent.log");
    wait_until(
        Duration::from_secs(120),
        "The agent did not register; see logs/agent.log",
        || {
            std::fs::read_to_string(&agent_log)
                .map(|t| t.contains("registered worker"))
                .unwrap_or(false)
        },
    )?;

    {
        let _lifecycle = lifecycle_lock().lock().unwrap();
        let mut guard = state().lock().unwrap();
        if !guard.enabled {
            return Err("Voicebot was stopped".into());
        }
        guard.running = Some(Running {
            url,
            key,
            secret,
            livekit_port: lk_port,
            voice_port,
        });
    }
    set_status("ready", "Ready");
    Ok(())
}

#[cfg(not(unix))]
fn run(_code: &Path) -> Result<(), String> {
    Err("Voicebot runs on macOS only".into())
}

/// Build or refresh the venv when the pinned requirements change.
#[cfg(unix)]
fn bootstrap(code: &Path, home: &Path, logs: &Path) -> Result<PathBuf, String> {
    bootstrap_for_arch(code, home, logs, std::env::consts::ARCH)
}

#[cfg(unix)]
fn bootstrap_for_arch(
    code: &Path,
    home: &Path,
    logs: &Path,
    arch: &str,
) -> Result<PathBuf, String> {
    require_apple_silicon(arch).map_err(|message| message.to_string())?;

    let venv = home.join("venv");
    let python = venv.join("bin/python");
    let marker = venv.join(".zana-requirements");
    let reqs = std::fs::read(code.join("requirements.txt")).map_err(|e| e.to_string())?;
    let nodeps = std::fs::read(code.join("requirements-nodeps.txt")).map_err(|e| e.to_string())?;
    let want = format!(
        "{:x}",
        Sha256::new()
            .chain_update(&reqs)
            .chain_update(&nodeps)
            .finalize()
    );
    if python.is_file() && std::fs::read_to_string(&marker).ok().as_deref() == Some(want.as_str()) {
        set_progress("installing", 2, SETUP_STEPS, "Python environment is ready");
        return Ok(python);
    }

    let uv = find_tool("uv").ok_or("uv is not installed (brew install uv)")?;
    let log_path = logs.join("install.log");
    let step = |detail: &str, args: &[&str]| -> Result<(), String> {
        retry_with_backoff(
            || {
                check_free_space(home, detail).map_err(RetryError::Fatal)?;
                set_progress("installing", 2, SETUP_STEPS, detail);
                let log = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path)
                    .map_err(|e| RetryError::Fatal(e.to_string()))?;
                let ok = std::process::Command::new(&uv)
                    .args(args)
                    .current_dir(code)
                    .env("PATH", child_path())
                    .env("XDG_CACHE_HOME", cache_dir(home))
                    .env("HF_HOME", huggingface_cache_dir(home))
                    .env("HF_HUB_CACHE", huggingface_cache_dir(home).join("hub"))
                    .env("UV_CACHE_DIR", uv_cache_dir(home))
                    .stdout(
                        log.try_clone()
                            .map_err(|e| RetryError::Fatal(e.to_string()))?,
                    )
                    .stderr(log)
                    .status()
                    .map_err(|e| RetryError::Transient(e.to_string()))?
                    .success();
                if ok {
                    Ok(())
                } else {
                    Err(RetryError::Transient(format!(
                        "{detail} failed; see logs/install.log"
                    )))
                }
            },
            |delay, attempt, error| {
                set_progress(
                    "installing",
                    2,
                    SETUP_STEPS,
                    format!(
                        "{detail} failed ({error}); retrying in {}s (attempt {attempt})",
                        delay.as_secs()
                    ),
                );
            },
            std::thread::sleep,
        )
    };
    let venv_s = venv.to_string_lossy().to_string();
    let python_s = python.to_string_lossy().to_string();
    step(
        "Creating the Python environment",
        &["venv", "--allow-existing", "--python", "3.12", &venv_s],
    )?;
    step(
        "Installing Voicebot packages (about 1.5 GB the first time)",
        &[
            "pip",
            "install",
            "--python",
            &python_s,
            "-r",
            "requirements.txt",
        ],
    )?;
    step(
        "Installing VibeVoice",
        &[
            "pip",
            "install",
            "--python",
            &python_s,
            "--no-deps",
            "-r",
            "requirements-nodeps.txt",
        ],
    )?;
    retry_with_backoff(
        || {
            check_free_space(home, "the turn-detection model").map_err(RetryError::Fatal)?;
            set_progress(
                "installing",
                3,
                SETUP_STEPS,
                "Downloading the turn-detection model",
            );
            let ok = std::process::Command::new(&python)
                .args(["agent.py", "download-files"])
                .current_dir(code)
                .env("VOICEBOT_HOME", home)
                .env("PYTHONPYCACHEPREFIX", home.join("pycache"))
                .env("XDG_CACHE_HOME", cache_dir(home))
                .env("HF_HOME", huggingface_cache_dir(home))
                .env("HF_HUB_CACHE", huggingface_cache_dir(home).join("hub"))
                .status()
                .map_err(|e| RetryError::Transient(e.to_string()))?
                .success();
            if ok {
                Ok(())
            } else {
                Err(RetryError::Transient(
                    "Downloading the agent's models failed".into(),
                ))
            }
        },
        |delay, attempt, error| {
            set_progress(
                "installing",
                3,
                SETUP_STEPS,
                format!(
                    "Downloading the turn-detection model failed ({error}); retrying in {}s (attempt {attempt})",
                    delay.as_secs()
                ),
            );
        },
        std::thread::sleep,
    )?;
    std::fs::write(&marker, want).map_err(|e| e.to_string())?;
    Ok(python)
}

/// VibeVoice's stock voices, from the same pinned commit as the package.
#[cfg(unix)]
fn fetch_voices(home: &Path) -> Result<(), String> {
    let dir = home.join("voices/stock");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for (index, name) in STOCK_VOICES.into_iter().enumerate() {
        let file = dir.join(format!("{name}.pt"));
        if file.is_file() {
            continue;
        }
        let detail = format!(
            "Downloading voice {name} ({}/{})",
            index + 1,
            STOCK_VOICES.len()
        );
        let url = format!(
            "https://raw.githubusercontent.com/vibevoice-community/VibeVoice/{VIBEVOICE_COMMIT}/demo/voices/streaming_model/{name}.pt"
        );
        let partial = dir.join(format!("{name}.pt.part"));
        retry_with_backoff(
            || {
                check_free_space(home, "the downloaded voices").map_err(RetryError::Fatal)?;
                set_progress("installing", 4, SETUP_STEPS, detail.clone());
                let ok = std::process::Command::new("curl")
                    .args(["-fsSL", "-m", "120", "-o"])
                    .arg(&partial)
                    .arg(&url)
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if !ok {
                    let _ = std::fs::remove_file(&partial);
                    return Err(RetryError::Transient(format!(
                        "Downloading voice {name} failed"
                    )));
                }
                std::fs::rename(&partial, &file).map_err(|e| RetryError::Fatal(e.to_string()))?;
                Ok(())
            },
            |delay, attempt, error| {
                set_progress(
                    "installing",
                    4,
                    SETUP_STEPS,
                    format!(
                        "{detail} failed ({error}); retrying in {}s (attempt {attempt})",
                        delay.as_secs()
                    ),
                );
            },
            std::thread::sleep,
        )?;
    }
    Ok(())
}

enum RetryError {
    Transient(String),
    Fatal(String),
}

fn retry_with_backoff<T, F, R, S>(
    mut operation: F,
    mut report_retry: R,
    mut sleep: S,
) -> Result<T, String>
where
    F: FnMut() -> Result<T, RetryError>,
    R: FnMut(Duration, usize, &str),
    S: FnMut(Duration),
{
    for (attempt, &secs) in RETRY_DELAYS_SECS.iter().enumerate() {
        match operation() {
            Ok(value) => return Ok(value),
            Err(RetryError::Fatal(error)) => return Err(error),
            Err(RetryError::Transient(error)) => {
                let delay = Duration::from_secs(secs);
                report_retry(delay, attempt + 1, &error);
                sleep(delay);
            }
        }
    }
    operation().map_err(|e| match e {
        RetryError::Fatal(error) => error,
        RetryError::Transient(error) => format!(
            "{error} after {}s of retries; press Retry to try again",
            RETRY_DELAYS_SECS.iter().sum::<u64>()
        ),
    })
}

#[cfg(unix)]
fn available_space(path: &Path) -> Result<u64, String> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("Could not check free disk space at {}", path.display()))?;
    let mut stats = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `stats` points to writable storage and `path` is a valid NUL-terminated path.
    let result = unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) };
    if result != 0 {
        return Err(format!(
            "Could not check free disk space: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: statvfs initialized `stats` when it returned success.
    let stats = unsafe { stats.assume_init() };
    // f_bavail is u32 on macOS and u64 on Linux, so the cast is only redundant on Linux.
    #[allow(clippy::unnecessary_cast)]
    let blocks = stats.f_bavail as u64;
    Ok(blocks.saturating_mul(stats.f_frsize))
}

#[cfg(unix)]
fn format_gb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / GIB as f64)
}

#[cfg(unix)]
fn free_space_error(available: u64, required: u64, operation: &str) -> Option<String> {
    (available < required).then(|| {
        format!(
            "Voicebot needs at least {} GB free for {operation}; this Mac has {} GB available. Free space and retry.",
            format_gb(required),
            format_gb(available),
        )
    })
}

#[cfg(unix)]
fn check_free_space(home: &Path, operation: &str) -> Result<(), String> {
    let available = available_space(home)?;
    if let Some(error) = free_space_error(available, REQUIRED_FREE_SPACE_BYTES, operation) {
        return Err(error);
    }
    Ok(())
}

/// A download is pending when the venv is missing or a speech model has no cached snapshot.
#[cfg(unix)]
fn downloads_pending(venv_present: bool, hub: &Path) -> bool {
    let missing = |repo: &&str| {
        !hub.join(format!("models--{}", repo.replace('/', "--")))
            .join("snapshots")
            .is_dir()
    };
    !venv_present || SPEECH_MODELS.iter().any(missing)
}

#[cfg(unix)]
fn spawn(
    name: &str,
    cmd: &mut std::process::Command,
    logs: &Path,
    home: &Path,
) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let _lifecycle = lifecycle_lock().lock().unwrap();
    if !is_enabled() {
        return Err("Voicebot was stopped".into());
    }
    let log = std::fs::File::create(logs.join(format!("{name}.log"))).map_err(|e| e.to_string())?;
    let child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .process_group(0)
        .spawn()
        .map_err(|e| format!("Could not start {name}: {e}"))?;
    log::info!("[Voicebot] started {name} (pid {})", child.id());
    let mut guard = state().lock().unwrap();
    guard.children.push((name.to_string(), child));
    let pids: String = guard
        .children
        .iter()
        .map(|(n, c)| format!("{} {n}\n", c.id()))
        .collect();
    drop(guard);
    std::fs::write(home.join("pids"), pids).map_err(|e| e.to_string())
}

/// Stop every child process group (agent first, LiveKit last).
pub fn stop() {
    set_enabled(false);
    stop_children();
}

fn stop_children() {
    let _lifecycle = lifecycle_lock().lock().unwrap();
    let mut children: Vec<_> = {
        let mut guard = state().lock().unwrap();
        guard.running = None;
        std::mem::take(&mut guard.children)
    };
    terminate_groups(&mut children);
    for (name, mut child) in children.into_iter().rev() {
        let _ = child.wait();
        log::info!("[Voicebot] stopped {name}");
    }
    let _ = std::fs::remove_file(home_dir().join("pids"));
}

fn fail_permanently(detail: String) {
    set_enabled(false);
    stop_children();
    set_status("error", detail);
}

#[cfg(unix)]
fn terminate_groups(children: &mut [(String, std::process::Child)]) {
    // Signal every child group first so the total graceful shutdown budget is shared.
    for (_, child) in children.iter() {
        // SAFETY: each child is started with process_group(0), so this targets its group.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGTERM);
        }
    }

    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        let mut alive = false;
        for (_, child) in children.iter_mut() {
            let _ = child.try_wait(); // Reap an exited leader while descendants drain.
                                      // SAFETY: signal 0 only checks whether this child process group still exists.
            let result = unsafe { libc::kill(-(child.id() as i32), 0) };
            alive |=
                result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        }
        if !alive {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    for (_, child) in children.iter() {
        // SAFETY: as above; this group exceeded the shared SIGTERM grace period.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn terminate_groups(_children: &mut [(String, std::process::Child)]) {}

#[cfg(unix)]
fn terminate_group(pgid: u32) {
    let pgid = pgid as i32;
    // SAFETY: kill(2) on a process group we created; no memory is touched.
    unsafe {
        libc::kill(-pgid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        // SAFETY: signal 0 only checks whether the group still exists.
        if unsafe { libc::kill(-pgid, 0) } != 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // SAFETY: as above; the group ignored SIGTERM.
    unsafe {
        libc::kill(-pgid, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn terminate_group(_pgid: u32) {}

/// Kill process groups left behind by a Zana that crashed or was force-quit.
#[cfg(unix)]
fn sweep_orphans(home: &Path) {
    let Ok(pids) = std::fs::read_to_string(home.join("pids")) else {
        return;
    };
    let home_s = home.to_string_lossy().to_string();
    for line in pids.lines() {
        let Some(pid) = line
            .split_whitespace()
            .next()
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        let command = std::process::Command::new("ps")
            .args(["-o", "command=", "-p", &pid.to_string()])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        // Only our own children: the venv python in the Voicebot home, or livekit-server.
        if command.contains(&home_s) || command.contains("livekit-server") {
            log::info!(
                "[Voicebot] stopping leftover process {pid}: {}",
                command.trim()
            );
            terminate_group(pid);
        }
    }
    let _ = std::fs::remove_file(home.join("pids"));
}

fn child_path() -> String {
    let home = dirs::home_dir().unwrap_or_default();
    let mut dirs = vec![
        home.join(".local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Some(p) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&p));
    }
    dirs.extend([PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
    std::env::join_paths(dirs)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn free_tcp_port() -> Result<u16, String> {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| e.to_string())
}

fn free_udp_port() -> Result<u16, String> {
    std::net::UdpSocket::bind(("127.0.0.1", 0))
        .and_then(|s| s.local_addr())
        .map(|a| a.port())
        .map_err(|e| e.to_string())
}

#[cfg(unix)]
fn read_voice_port(path: &Path) -> Option<u16> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
}

fn wait_until(limit: Duration, error: &str, mut ready: impl FnMut() -> bool) -> Result<(), String> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if ready() {
            return Ok(());
        }
        // Stop early if a child already died.
        if let Some(dead) = dead_child() {
            return Err(format!("{dead} exited; see logs/{dead}.log"));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(error.into())
}

fn dead_child() -> Option<String> {
    let mut guard = state().lock().unwrap();
    dead_child_in(&mut guard.children)
}

fn dead_child_in(children: &mut [(String, std::process::Child)]) -> Option<String> {
    children
        .iter_mut()
        .find_map(|(n, c)| matches!(c.try_wait(), Ok(Some(_))).then(|| n.clone()))
}

const SUPERVISOR_POLL: Duration = Duration::from_secs(1);
const RECOVERY_WINDOW: Duration = Duration::from_secs(10 * 60);
const MAX_RECOVERY_FAILURES: usize = 3;
const RECOVERY_BACKOFF: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

#[derive(Default)]
struct RecoveryBudget {
    failures: VecDeque<Instant>,
}

impl RecoveryBudget {
    fn record_failure(&mut self, now: Instant) -> usize {
        while self
            .failures
            .front()
            .is_some_and(|at| now.duration_since(*at) > RECOVERY_WINDOW)
        {
            self.failures.pop_front();
        }
        self.failures.push_back(now);
        self.failures.len()
    }

    fn backoff(attempt: usize) -> Duration {
        RECOVERY_BACKOFF[attempt
            .saturating_sub(1)
            .min(RECOVERY_BACKOFF.len().saturating_sub(1))]
    }
}

fn supervise(code: &Path) {
    let mut budget = RecoveryBudget::default();
    loop {
        if !is_enabled() {
            return;
        }
        std::thread::sleep(SUPERVISOR_POLL);
        let Some(reason) = failure_reason() else {
            continue;
        };
        if !recover(code, reason, &mut budget) {
            return;
        }
    }
}

fn recover(code: &Path, mut reason: String, budget: &mut RecoveryBudget) -> bool {
    loop {
        if !is_enabled() {
            return false;
        }
        let failure_count = budget.record_failure(Instant::now());
        if failure_count >= MAX_RECOVERY_FAILURES {
            fail_permanently(format!(
                "Voicebot stopped after {MAX_RECOVERY_FAILURES} recovery failures in 10 minutes: {reason}. Check the Voicebot logs before trying again."
            ));
            return false;
        }

        set_status(
            "starting",
            format!("{reason}; restarting Voicebot ({failure_count}/{MAX_RECOVERY_FAILURES})"),
        );
        stop_children();
        if !wait_for_enabled(RecoveryBudget::backoff(failure_count)) {
            return false;
        }
        match run(code) {
            Ok(()) => return true,
            Err(error) if is_enabled() => {
                log::error!("[Voicebot] recovery failed: {error}");
                reason = format!("Voicebot recovery failed: {error}");
            }
            Err(_) => return false,
        }
    }
}

fn wait_for_enabled(duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    while is_enabled() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(100)));
    }
    false
}

fn failure_reason() -> Option<String> {
    let (livekit_port, voice_port) = {
        let mut guard = state().lock().unwrap();
        if !guard.enabled || guard.running.is_none() {
            return None;
        }
        if let Some(dead) = dead_child_in(&mut guard.children) {
            return Some(format!("{dead} exited; see logs/{dead}.log"));
        }
        let running = guard.running.as_ref()?;
        (running.livekit_port, running.voice_port)
    };
    if !tcp_port_is_open(livekit_port) {
        return Some("LiveKit stopped responding; see logs/livekit.log".into());
    }
    if !speech_health_is_ok(voice_port) {
        return Some("The speech server is unhealthy; see logs/voice.log".into());
    }
    None
}

fn tcp_port_is_open(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(2),
    )
    .is_ok()
}

fn speech_health_is_ok(port: u16) -> bool {
    use std::io::{Read, Write};

    let Ok(mut stream) = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(2),
    ) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    if stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut response = [0u8; 64];
    let Ok(size) = stream.read(&mut response) else {
        return false;
    };
    response[..size].starts_with(b"HTTP/1.1 200") || response[..size].starts_with(b"HTTP/1.0 200")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_clear_is_scoped_and_resets_unread_marker() {
        let home = tempfile::tempdir().unwrap();
        let transcript = home.path().join("transcript.md");
        let marker = home.path().join("transcript.read");
        let unrelated = home.path().join("config.json");
        std::fs::write(&transcript, "synthetic transcript").unwrap();
        std::fs::write(&marker, "42").unwrap();
        std::fs::write(&unrelated, "keep").unwrap();

        clear_transcript_at(home.path()).unwrap();

        assert_eq!(std::fs::read_to_string(transcript).unwrap(), "");
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "0");
        assert_eq!(std::fs::read_to_string(unrelated).unwrap(), "keep");
    }

    #[test]
    fn conversation_artifact_ids_are_lowercase_hex_and_fixed_length() {
        let valid = "a".repeat(32);
        assert_eq!(conversation_artifact_id(&valid), Ok(valid.as_str()));
        for invalid in ["A".repeat(32), "a".repeat(31), "../outside".to_string()] {
            assert!(
                conversation_artifact_id(&invalid).is_err(),
                "accepted {invalid}"
            );
        }
    }

    #[test]
    fn legacy_model_folders_move_once_by_exact_name() {
        let temp = tempfile::tempdir().unwrap();
        let legacy_hf = temp.path().join("user/.cache/huggingface");
        let legacy_hub = legacy_hf.join("hub");
        let new_hub = temp.path().join("home/cache/huggingface/hub");
        let parakeet = "models--mlx-community--parakeet-tdt-0.6b-v3";
        let turn = "models--livekit--turn-detector";
        std::fs::create_dir_all(legacy_hub.join(parakeet).join("blobs")).unwrap();
        std::fs::write(legacy_hub.join(parakeet).join("blobs/weights"), "model").unwrap();
        std::fs::create_dir_all(legacy_hub.join(turn)).unwrap();
        std::fs::create_dir_all(new_hub.join(turn)).unwrap();
        std::fs::create_dir_all(legacy_hub.join("models--other--shared")).unwrap();

        assert_eq!(
            migrate_legacy_model_folders(&legacy_hf, &new_hub),
            vec![parakeet]
        );
        assert!(new_hub.join(parakeet).join("blobs/weights").is_file());
        assert!(!legacy_hub.join(parakeet).exists());
        // Already in the new cache, so the old copy stays where it is.
        assert!(legacy_hub.join(turn).is_dir());
        // A folder outside MODEL_FOLDERS is never touched.
        assert!(legacy_hub.join("models--other--shared").is_dir());
        // The next start finds nothing left to move.
        assert!(migrate_legacy_model_folders(&legacy_hf, &new_hub).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn legacy_model_symlinks_are_never_followed() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        let new_hub = temp.path().join("home/cache/huggingface/hub");
        let vibevoice = "models--microsoft--VibeVoice-Realtime-0.5B";
        let parakeet = "models--mlx-community--parakeet-tdt-0.6b-v3";

        let legacy_hf = temp.path().join("user/huggingface");
        std::fs::create_dir_all(legacy_hf.join("hub")).unwrap();
        std::fs::create_dir_all(outside.join(vibevoice)).unwrap();
        std::fs::write(outside.join(vibevoice).join("keep.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(
            outside.join(vibevoice),
            legacy_hf.join("hub").join(vibevoice),
        )
        .unwrap();
        assert!(migrate_legacy_model_folders(&legacy_hf, &new_hub).is_empty());
        assert!(outside.join(vibevoice).join("keep.txt").exists());
        assert!(
            std::fs::symlink_metadata(legacy_hf.join("hub").join(vibevoice))
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // A symlinked cache root is not followed either.
        std::fs::create_dir_all(legacy_hf.join("hub").join(parakeet)).unwrap();
        let linked_hf = temp.path().join("linked-huggingface");
        std::os::unix::fs::symlink(&legacy_hf, &linked_hf).unwrap();
        assert!(migrate_legacy_model_folders(&linked_hf, &new_hub).is_empty());
        assert!(legacy_hf.join("hub").join(parakeet).is_dir());
        assert!(!new_hub.exists());
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_signals_all_groups_before_waiting() {
        use std::os::unix::process::CommandExt;

        let ready_dir = tempfile::tempdir().unwrap();
        let mut children = Vec::new();
        let mut ready_files = Vec::new();
        for (index, name) in ["agent", "voice", "livekit"].into_iter().enumerate() {
            let ready_file = ready_dir.path().join(format!("ready-{index}"));
            let script = format!(
                "import os, signal, time; signal.signal(signal.SIGTERM, lambda *_: (time.sleep(1), os._exit(0))); open({:?}, 'w').close(); time.sleep(30)",
                ready_file.to_string_lossy()
            );
            let child = std::process::Command::new("python3")
                .args(["-c", &script])
                .process_group(0)
                .spawn()
                .unwrap();
            children.push((name.to_string(), child));
            ready_files.push(ready_file);
        }
        let ready_deadline = Instant::now() + Duration::from_secs(5);
        while ready_files.iter().any(|path| !path.exists()) && Instant::now() < ready_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            ready_files.iter().all(|path| path.exists()),
            "children did not become ready"
        );

        let started = Instant::now();
        terminate_groups(&mut children);
        for (_, child) in &mut children {
            let _ = child.wait();
        }
        assert!(
            started.elapsed() < Duration::from_millis(2500),
            "three graceful handlers should finish concurrently, elapsed {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn voice_server_port_file_requires_a_valid_nonzero_port() {
        let temp = tempfile::tempdir().unwrap();
        let port_file = temp.path().join("voice-server.port");
        assert_eq!(read_voice_port(&port_file), None);
        std::fs::write(&port_file, "0\n").unwrap();
        assert_eq!(read_voice_port(&port_file), None);
        std::fs::write(&port_file, "43127\n").unwrap();
        assert_eq!(read_voice_port(&port_file), Some(43127));
    }

    #[test]
    fn missing_tool_detail_exposes_a_copyable_homebrew_command() {
        assert_eq!(
            install_command_from_detail("uv is not installed (brew install uv)"),
            Some("brew install uv".into())
        );
        assert_eq!(install_command_from_detail("setup failed"), None);
    }

    #[test]
    fn recovery_budget_stops_after_the_third_failure_and_expires() {
        let now = Instant::now();
        let mut budget = RecoveryBudget::default();
        assert_eq!(budget.record_failure(now), 1);
        assert_eq!(budget.record_failure(now + Duration::from_secs(1)), 2);
        assert_eq!(budget.record_failure(now + Duration::from_secs(2)), 3);
        assert_eq!(RecoveryBudget::backoff(1), Duration::from_secs(1));
        assert_eq!(RecoveryBudget::backoff(2), Duration::from_secs(2));
        assert_eq!(RecoveryBudget::backoff(99), Duration::from_secs(4));
        assert_eq!(
            budget.record_failure(now + RECOVERY_WINDOW + Duration::from_secs(3)),
            1
        );
    }

    #[cfg(unix)]
    #[test]
    fn low_free_space_error_reports_required_and_available_gb() {
        let error = free_space_error(
            2 * GIB,
            REQUIRED_FREE_SPACE_BYTES,
            "the local speech models",
        )
        .expect("two GB must be below the setup requirement");
        assert!(error.contains("at least 10.0 GB free"));
        assert!(error.contains("2.0 GB available"));
        assert!(error.contains("Free space and retry"));
    }

    #[cfg(unix)]
    #[test]
    fn free_space_is_checked_only_when_a_download_is_pending() {
        let hub = tempfile::tempdir().unwrap();
        let cache = |repo: &str| {
            let snapshots = hub
                .path()
                .join(format!("models--{}", repo.replace('/', "--")))
                .join("snapshots");
            std::fs::create_dir_all(snapshots).unwrap();
        };
        assert!(downloads_pending(false, hub.path()));
        assert!(downloads_pending(true, hub.path()));
        cache(SPEECH_MODELS[0]);
        assert!(downloads_pending(true, hub.path()));
        cache(SPEECH_MODELS[1]);
        assert!(!downloads_pending(true, hub.path()));
    }

    #[test]
    fn transient_setup_failures_retry_with_capped_backoff() {
        let mut attempts = 0;
        let mut delays = Vec::new();
        let result = retry_with_backoff(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(RetryError::Transient("network unavailable".into()))
                } else {
                    Ok(())
                }
            },
            |delay, _, _| delays.push(delay.as_secs()),
            |_| {},
        );

        assert_eq!(result, Ok(()));
        assert_eq!(attempts, 3);
        assert_eq!(delays, vec![1, 2]);
    }

    #[test]
    fn exhausted_retries_say_retry_is_possible() {
        let mut attempts = 0;
        let result: Result<(), String> = retry_with_backoff(
            || {
                attempts += 1;
                Err(RetryError::Transient("network unavailable".into()))
            },
            |_, _, _| {},
            |_| {},
        );
        let total: u64 = RETRY_DELAYS_SECS.iter().sum();
        let error = result.unwrap_err();
        assert_eq!(attempts, RETRY_DELAYS_SECS.len() + 1);
        assert!(error.starts_with("network unavailable"));
        assert!(error.contains(&format!("{total}s of retries")));
        assert!(error.contains("press Retry to try again"));
    }

    #[cfg(unix)]
    #[test]
    fn dead_child_probe_detects_an_isolated_fixture_process() {
        let mut children = vec![(
            "fixture".to_string(),
            std::process::Command::new("/bin/sh")
                .args(["-c", "exit 17"])
                .spawn()
                .unwrap(),
        )];
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut found = None;
        while Instant::now() < deadline {
            found = dead_child_in(&mut children);
            if found.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(found.as_deref(), Some("fixture"));
        let _ = children[0].1.wait();
    }

    #[cfg(unix)]
    #[test]
    fn speech_health_probe_accepts_only_http_success() {
        fn serve(status: &'static str) -> u16 {
            use std::io::Write;
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            std::thread::spawn(move || {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = stream.write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\n\r\nok").as_bytes(),
                );
            });
            port
        }

        assert!(speech_health_is_ok(serve("200 OK")));
        assert!(!speech_health_is_ok(serve("503 Service Unavailable")));
    }

    #[cfg(unix)]
    #[test]
    fn bootstrap_arch_check_accepts_only_apple_silicon() {
        assert_eq!(require_apple_silicon("aarch64"), Ok(()));
        for unsupported in ["x86_64", "arm64", "riscv64"] {
            assert_eq!(
                require_apple_silicon(unsupported),
                Err(APPLE_SILICON_REQUIRED)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn bootstrap_rejects_unsupported_arch_even_with_a_valid_venv() {
        let temp = tempfile::tempdir().unwrap();
        let code = temp.path().join("code");
        let home = temp.path().join("home");
        let venv = home.join("venv");
        let python = venv.join("bin").join("python");
        let reqs = b"package==1.0\n";
        let nodeps = b"other-package==2.0\n";

        std::fs::create_dir_all(&code).unwrap();
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(code.join("requirements.txt"), reqs).unwrap();
        std::fs::write(code.join("requirements-nodeps.txt"), nodeps).unwrap();
        std::fs::write(&python, "existing interpreter").unwrap();
        let marker = format!(
            "{:x}",
            Sha256::new()
                .chain_update(reqs)
                .chain_update(nodeps)
                .finalize()
        );
        std::fs::write(venv.join(".zana-requirements"), marker).unwrap();

        let error =
            bootstrap_for_arch(&code, &home, &temp.path().join("logs"), "x86_64").unwrap_err();
        assert_eq!(error, APPLE_SILICON_REQUIRED);
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_only_readable_by_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("zana-private-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "old").unwrap(); // an existing, world-readable file
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, r#"{"llm":{"api_key":"k"}}"#).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"llm":{"api_key":"k"}}"#
        );
        assert!(!path.with_extension("tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ensure_prompt_seeds_personal_default_once_and_keeps_guidance_bundled() {
        let unique = format!(
            "zana-prompt-seed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        let home = root.join("home");
        let code = root.join("voicebot");
        std::fs::create_dir_all(&code).unwrap();
        std::fs::write(code.join("system_prompt.default.md"), "personal default").unwrap();
        std::fs::write(code.join("tool_guidance.md"), "app-owned guidance").unwrap();

        let prompt = ensure_prompt_at(&home, &code).unwrap();
        assert_eq!(
            std::fs::read_to_string(&prompt).unwrap(),
            "personal default"
        );
        assert!(!home.join("tool_guidance.md").exists());

        std::fs::write(&prompt, "legacy user prompt, kept verbatim").unwrap();
        ensure_prompt_at(&home, &code).unwrap();
        assert_eq!(
            std::fs::read_to_string(&prompt).unwrap(),
            "legacy user prompt, kept verbatim"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reasoning_setting_becomes_the_provider_field() {
        let or = "https://openrouter.ai/api/v1/chat/completions";
        assert_eq!(
            llm_extra_body(or, "low"),
            serde_json::json!({"reasoning": {"effort": "low", "exclude": true}})
        );
        assert_eq!(
            llm_extra_body(or, "off"),
            serde_json::json!({"reasoning": {"enabled": false}})
        );
        assert_eq!(llm_extra_body(or, "default"), serde_json::json!({}));
        assert_eq!(
            llm_extra_body("https://api.openai.com/v1/chat/completions", "high"),
            serde_json::json!({"reasoning_effort": "high"})
        );
        assert_eq!(
            llm_extra_body("http://localhost:1234/v1", "off"),
            serde_json::json!({})
        );
    }

    #[test]
    fn openrouter_provider_pin_merges_with_reasoning_and_defaults_deepseek() {
        let or = "https://openrouter.ai/api/v1/chat/completions";
        let empty = std::collections::BTreeMap::new();

        // DeepSeek V4.1 Flash gets a single-provider default while preserving reasoning.
        assert_eq!(
            llm_extra_body_for_model(or, "off", DEEPSEEK_V4_1_FLASH_MODEL, &empty, true),
            serde_json::json!({
                "reasoning": { "enabled": false },
                "provider": {
                    "order": ["together"],
                    "allow_fallbacks": true,
                    "sort": "throughput"
                }
            })
        );

        // Explicit per-model pin overrides default and normalizes slugs while preserving reasoning.
        let mut pins = std::collections::BTreeMap::new();
        pins.insert(
            DEEPSEEK_V4_1_FLASH_MODEL.to_string(),
            crate::state::OpenRouterProviderPin {
                order: vec!["Fireworks".into(), "fireworks".into()],
                allow_fallbacks: false,
                sort: "Latency".into(),
            },
        );
        assert_eq!(
            llm_extra_body_for_model(or, "low", DEEPSEEK_V4_1_FLASH_MODEL, &pins, false),
            serde_json::json!({
                "reasoning": { "effort": "low", "exclude": true },
                "provider": {
                    "order": ["fireworks"],
                    "allow_fallbacks": false,
                    "sort": "latency"
                }
            })
        );

        // Explicit Auto override for DeepSeek emits {} for config.json and omits provider for HTTP requests.
        let mut auto_pins = std::collections::BTreeMap::new();
        auto_pins.insert(
            DEEPSEEK_V4_1_FLASH_MODEL.to_string(),
            crate::state::OpenRouterProviderPin::default(),
        );
        assert_eq!(
            llm_extra_body_for_model(or, "off", DEEPSEEK_V4_1_FLASH_MODEL, &auto_pins, true),
            serde_json::json!({
                "reasoning": { "enabled": false },
                "provider": {}
            })
        );
        assert_eq!(
            llm_extra_body_for_model(or, "off", DEEPSEEK_V4_1_FLASH_MODEL, &auto_pins, false),
            serde_json::json!({
                "reasoning": { "enabled": false }
            })
        );

        // Non-OpenRouter URLs (including spoofed paths) never receive OpenRouter provider blocks.
        assert_eq!(
            llm_extra_body_for_model(
                "https://evil.example/openrouter.ai/v1/chat/completions",
                "high",
                DEEPSEEK_V4_1_FLASH_MODEL,
                &pins,
                true
            ),
            serde_json::json!({ "reasoning_effort": "high" })
        );
    }

    #[test]
    fn write_agent_config_persists_merged_provider_and_reasoning() {
        let unique = format!(
            "zana-config-provider-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        let mut settings = crate::state::Settings::default();
        settings.cloud_rewrite.api_url =
            "https://openrouter.ai/api/v1/chat/completions".to_string();
        settings.cloud_rewrite.model = DEEPSEEK_V4_1_FLASH_MODEL.to_string();
        settings.cloud_rewrite.api_key = "sk-test".to_string();
        settings.cloud_rewrite.reasoning = "off".to_string();
        settings.cloud_rewrite.provider_pins.insert(
            DEEPSEEK_V4_1_FLASH_MODEL.to_string(),
            crate::state::OpenRouterProviderPin {
                order: vec!["DeepSeek".into()],
                allow_fallbacks: false,
                sort: "latency".into(),
            },
        );

        write_agent_config_at(&dir, &settings).unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(
            written["llm"]["extra_body"],
            serde_json::json!({
                "reasoning": { "enabled": false },
                "provider": {
                    "order": ["deepseek"],
                    "allow_fallbacks": false,
                    "sort": "latency"
                }
            })
        );
        assert_eq!(
            written["llm"]["provider_pins"][DEEPSEEK_V4_1_FLASH_MODEL]["order"],
            serde_json::json!(["deepseek"])
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn chat_completions_urls_become_base_urls() {
        assert_eq!(
            llm_base_url("https://openrouter.ai/api/v1/chat/completions"),
            "https://openrouter.ai/api/v1"
        );
        assert_eq!(
            llm_base_url(" https://api.openai.com/v1/chat/completions/ "),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            llm_base_url("http://localhost:1234"),
            "http://localhost:1234/v1"
        );
        assert_eq!(
            llm_base_url("http://localhost:1234/v1"),
            "http://localhost:1234/v1"
        );
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn hmac_matches_rfc4231_case_2() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn hmac_hashes_long_keys_first() {
        // RFC 4231 test case 6: a 131-byte key.
        let key = [0xaa_u8; 131];
        let mac = hmac_sha256(
            &key,
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        assert_eq!(
            hex(&mac),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn token_has_room_grant_and_valid_signature() {
        let token = mint_token(
            "k",
            "s3cret",
            "zana-user",
            "zana-room",
            Duration::from_secs(60),
        );
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["iss"], "k");
        assert_eq!(claims["sub"], "zana-user");
        assert_eq!(claims["video"]["room"], "zana-room");
        assert_eq!(claims["video"]["roomJoin"], true);
        assert_eq!(claims["attributes"]["client"], "zana");
        let expected = URL_SAFE_NO_PAD.encode(hmac_sha256(
            b"s3cret",
            format!("{}.{}", parts[0], parts[1]).as_bytes(),
        ));
        assert_eq!(parts[2], expected);
    }
}
