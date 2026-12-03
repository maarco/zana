# Zana

**A hands-free Voicebot for macOS, with local speech recognition and playback**

Zana transcribes speech with Parakeet and speaks replies with VibeVoice locally
by default. Recognized text and tool results go to the chat model you configure.
When requested, the front window title or a screenshot can also be sent to your
configured chat or vision model. Fn-key dictation and Whisper are retired.

Sections below that describe Fn-key dictation, Whisper, the old architecture,
installation, usage, status, or troubleshooting are historical. Use
[INSTALL.md](INSTALL.md) for the current Voicebot setup.

## Features

- **Voicebot by default**: Hands-free conversation with an optional wake word;
  leave it empty to have Voicebot answer every recognized turn.
- **Local speech**: Parakeet speech-to-text and VibeVoice text-to-speech run on
  your Mac by default. Microphone audio is not sent to the chat model.
- **Your model provider**: Choose an OpenAI-compatible chat endpoint and model
  in Preferences > Model; a local model endpoint is also supported.
- **On-demand screen tools**: Voicebot can read the front app/window title and,
  when asked, capture a screenshot for the configured vision model.
- **Computer tools**: Voicebot can paste text and press keys. The optional
  Terminal Tool is off by default; MCP servers can be configured separately.
- **Local transcript**: Voicebot saves everything it hears and says in
  `~/Library/Application Support/Zana/voicebot/transcript.md`, including while a
  configured wake word has it asleep. Dated lines older than the 30-day default
  are pruned at conversation start, and Preferences > Voicebot can clear it or
  change retention.
- **No usage analytics**: Settings stay local; transcript text and tool data
  are sent only to the model endpoint when used for a request.

## System Requirements

- **macOS**: 13 Ventura or newer recommended
- **Processor**: Apple silicon only (M-series)
- **RAM**: 8GB minimum (16GB recommended for local speech models)
- **Storage**: at least 10GB free for the first Voicebot setup

## Installation

### Option 1: Download a Release DMG

1. Download the Zana DMG from GitHub Releases once releases are published
2. Open the DMG and drag Zana to Applications
3. Launch Zana from Applications folder
4. Grant accessibility permissions (required for Fn key monitoring)

### Option 2: Build from Source

#### Prerequisites

1. **Rust toolchain** (1.80+)
   ```bash
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source $HOME/.cargo/env
   ```

2. **Xcode Command Line Tools**
   ```bash
   xcode-select --install
   ```

3. **Tauri CLI**
   ```bash
   cargo install tauri-cli
   ```

#### Build Steps

```bash
# Clone the repository
git clone https://github.com/maarco/zana.git
cd zana

# Build the app (debug mode - faster compile)
cargo build -p Zana-app

# Or build optimized release
cargo build -p Zana-app --release

# Run the app
cargo run -p Zana-app
```

The compiled binary will be at:
- Debug: `target/debug/Zana-app`
- Release: `target/release/Zana-app`

## First Run Setup

On first launch, Zana opens a short onboarding window that walks you through the
permissions and model download below. You can revisit any of these later from the
**Preferences** window (tray menu → Preferences...).

### 1. Grant Accessibility Permissions

Zana needs accessibility access to monitor the Fn key globally.

**On first launch, you'll see:**
```
Accessibility permissions not granted - Fn key monitoring disabled
Grant access in System Settings > Privacy & Security > Accessibility
```

**To grant access:**
1. Open **System Settings** > **Privacy & Security** > **Accessibility**
2. Click the **lock icon** and authenticate
3. Find **Zana-app** in the list and toggle it **ON**
4. Restart Zana

The onboarding permission screen also checks Screen Recording and Automation.
Screen Recording is only needed for the Voicebot screen tool; if a screenshot
fails, return to that screen and use its **Open Settings** action, then retry
after allowing Zana. Automation is requested the first time Voicebot types,
pastes, or runs an AppleScript; if it was denied, enable Zana under **System
Settings** > **Privacy & Security** > **Automation** and retry without relaunching.

### 2. Download Whisper Model

On first transcription, Zana will automatically download the Whisper model:
- **Small model** (~500MB) - Default, best balance of speed and accuracy
- **Tiny model** (~75MB) - Faster, less accurate
- **Base/Medium/Large** - Available via settings when downloaded

Models are cached in: `~/Library/Application Support/Zana/models/`

## Usage

### Basic Recording (Hold Mode)

1. **Press and hold Fn key** → Orb appears, recording starts
2. **Speak your message** → Orb pulses with audio level
3. **Release Fn key** → Recording stops, transcription begins
4. **Text auto-pastes** → Transcription appears at cursor

### Hands-Free Recording (Double-Tap Mode)

1. **Double-tap Fn key** (two quick taps within 300ms) → Recording starts and stays on
2. **Speak your message** → Orb stays visible while recording
3. **Tap Fn once** → Recording stops, transcription begins
4. **Text auto-pastes** → Transcription appears at cursor

### Minimum Hold Duration

Quick taps (<300ms) are ignored to prevent accidental triggers. This is helpful since macOS uses Fn for system functions (emoji picker, dictation, etc.).

### Optional AI Rewrite

Zana can pass a transcript through an AI model to clean it up before pasting.
This is **off by default**. To enable it, open **Preferences** and provide an
API key and endpoint for any OpenAI-compatible chat-completions provider, then
edit the **System** and **User** prompts to shape the output. The User prompt
must include the `{captured}` variable; other supported variables include
`{time}`, `{clipboard}`, `{screen_shot}`, `{dictionary}`, `{history}`,
`{style_memory}`, and `{project_memory}`.

When rewrite is enabled, your transcript (plus any context you include, such as
clipboard or a screenshot) is sent to the provider you configured. Transcription
itself always stays local. See [PRIVACY.md](PRIVACY.md) for details.

### Transcript History

Every transcription is saved locally, whether or not AI rewrite is used. Open
the **Transcriptions** window from the tray menu (or from Preferences) to review
past transcripts. History never leaves your Mac.

## Configuration

### Voicebot (macOS)

Zana is now a hands-free voice agent with a floating orb: local Parakeet
speech-to-text and VibeVoice speech, the chat model you set in Preferences >
Model, and tools to see your screen, type for you, run commands and use MCP
servers. Fn dictation and Whisper are retired. The older Fn/Whisper installation,
usage and troubleshooting notes in this README are historical, not instructions
for the current app. Follow [INSTALL.md](INSTALL.md) to set up Voicebot; see
[voicebot/README.md](voicebot/README.md) for its runtime details.

The Voicebot orb uses Aura and LiveKit activity states: dim idle, green
listening, pulsing teal thinking, blue talking, and orange working while a tool
is executing. Talking takes precedence when speech and tool activity overlap.
Its appearance is separate from the legacy `src-ui/orb_config.json`.

### Legacy Orb Appearance

Edit `src-ui/orb_config.json` to customize the legacy dictation orb:

```json
{
  "style": "nebula-aura",
  "scale": 1.0,
  "colors": {
    "primary": "#00ffff",
    "accent": "#ff00ff"
  }
}
```

See [ORB_CONFIG.md](src-ui/ORB_CONFIG.md) for full options.

### Plugin System

Place plugins in `plugins/` directory:

```
plugins/
├── nebula-aura/
│   └── plugin.toml
└── my-custom-orb/
    └── plugin.toml
```

Plugins are automatically loaded on startup. See [docs/HOOK_HANDLER_GUIDE.md](docs/HOOK_HANDLER_GUIDE.md) for plugin development.

## Architecture

```
Zana
├── src-tauri/          Rust backend (Tauri app)
│   ├── src/
│   │   ├── audio/      Audio capture via cpal
│   │   ├── stt/        Whisper transcription
│   │   ├── hooks/      Event system
│   │   ├── plugins/    Plugin loader
│   │   ├── commands/   Tauri commands (UI <-> backend)
│   │   ├── state/      Settings and writing profile
│   │   ├── panel/      macOS NSPanel orb window
│   │   └── onboarding/ First-run flow
│   └── Cargo.toml
├── src-ui/             Frontend (vanilla HTML/CSS/JS)
│   ├── orb.html            Floating orb interface
│   ├── preferences.html    Settings and rewrite prompts
│   ├── transcriptions.html Local transcript history
│   └── orb_config.json     Orb configuration
└── plugins/            Orb style plugins
```

## Troubleshooting

### "Accessibility permissions not granted"

**Fix:** Grant access in System Settings > Privacy & Security > Accessibility

### Screen capture or AppleScript permission errors

Use the onboarding **Open Settings** action for Screen Recording, or enable Zana
under System Settings > Privacy & Security > Automation for typing, pasting, and
AppleScript actions. Return to the app and retry; a relaunch is not required.

### Fn key not working

1. Check if Fn is mapped to system functions:
   - System Settings > Keyboard > Keyboard Shortcuts > Function Keys
2. Restart Zana after granting accessibility permissions
3. Check logs: `tail -f /tmp/Zana-run.log`

### Orb disappears immediately after double-tap

**Expected behavior.** macOS may be intercepting the Fn key for dictation. Try:
- System Settings > Keyboard > Dictation
- Change shortcut from "Press Fn Key Twice" to something else

### Audio not recording

1. Check microphone permissions:
   - System Settings > Privacy & Security > Microphone
   - Enable for Zana-app
2. Check audio device in logs

### Transcription is inaccurate

- Default model is "Small" (good balance of speed and accuracy)
- For better accuracy, use Medium or Large model from Preferences
- Ensure good audio quality (quiet environment, close to mic)

### App crashes on hide

**Fixed in v0.1.0** - Panel now moves offscreen instead of hiding to prevent WebKit throttling crash.

## Development

### Running in Development

```bash
# Run with info logs
cargo run -p Zana-app

# Run with debug logs (shows all events)
RUST_LOG=debug cargo run -p Zana-app

# Run in tmux for background operation
tmux new-session -d -s Zana "cargo run -p Zana-app 2>&1 | tee /tmp/Zana-run.log"
tmux attach -t Zana
```

### Running Tests

```bash
# Run all tests
cargo test

# Run specific test
cargo test test_plugin_loading

# Run with output
cargo test -- --nocapture
```

### Building Release

```bash
# Build optimized binary
cargo build -p Zana-app --release

# Build, sign, notarize, and verify an Apple silicon macOS DMG.
# Release DMGs must use the same Developer ID identity so macOS Accessibility
# permissions stay attached across installs.
export APPLE_SIGNING_IDENTITY="Developer ID Application: Your Name (TEAMID)"
export APPLE_ID="you@example.com"
export APPLE_APP_PASSWORD="app-specific-password"
export APPLE_TEAM_ID="TEAMID"
./scripts/release-macos.sh

```

To ship, open a version-bump PR that updates `Cargo.toml`, `Cargo.lock`,
`src-tauri/tauri.conf.json`, and `CHANGELOG.md`. **Merging the PR approves
publication.** After CI passes on `main`, the Release workflow builds, signs,
notarizes, and verifies an Apple silicon DMG and its checksum. Only then does
it create the annotated tag and publish the GitHub release. An already
published version is skipped; existing releases are never overwritten.

To test packaging without signing credentials, tagging, or publishing, run:

```bash
gh workflow run release.yml --ref main -f preview=true
```

Download the ad-hoc sealed DMG from the preview run's Actions artifacts.
For recovery only, if the release failed after creating the tag, rerun the
workflow for that exact existing tag from `main`:

```bash
gh workflow run release.yml --ref main -f tag=v0.1.7
```

Normal releases always use Developer ID signing and notarization. A manual
tagged run with `-f signing=unsigned` publishes an ad-hoc sealed build
instead; use `preview=true` for non-publishing tests.

Repository secrets for `developer-id`:
`APPLE_CERTIFICATE` (base64 .p12), `APPLE_CERTIFICATE_PASSWORD`,
`APPLE_SIGNING_IDENTITY`, `APPLE_TEAM_ID`, plus one notarization login:
`APPLE_API_KEY_ID`, `APPLE_API_ISSUER`, `APPLE_API_PRIVATE_KEY` (App Store
Connect API key, preferred) or `APPLE_ID` and `APPLE_APP_PASSWORD`.

## Project Status

**Current Version:** 0.1.6 (Alpha)

See [CHANGELOG.md](CHANGELOG.md) for release notes.

**Completed:**
- [x] Local Whisper transcription
- [x] Fn key monitoring (hold to record)
- [x] Double-tap toggle mode
- [x] Floating orb with animations
- [x] Plugin system (orb styles)
- [x] Hook event system
- [x] Auto-paste transcription
- [x] Fullscreen support
- [x] Optional AI rewrite (OpenAI-compatible, editable prompts)
- [x] Local transcript history (Transcriptions window)
- [x] First-run onboarding flow
- [x] Single-instance protection

**Roadmap:**
- [x] Model selection UI
- [x] Settings panel
- [ ] Keyboard shortcuts customization
- [ ] Multi-language support
- [ ] GPU acceleration for Whisper
- [x] Signed macOS app bundle
- [ ] Auto-update
- [x] System tray icon
- [x] App menus
- [x] About window

## Contributing

Contributions welcome! Please see [CONTRIBUTING.md](CONTRIBUTING.md) for guidelines.

### Key Areas

- **Audio processing**: Improve noise reduction, audio preprocessing
- **Whisper optimization**: Faster transcription, GPU support
- **Plugins**: Create new orb styles, audio processors, integrations
- **UI/UX**: Improve orb animations, add settings panel
- **Testing**: Add more unit/integration tests

## License

MIT License - see [LICENSE](LICENSE) for details

## Acknowledgments

- **Whisper.cpp** - Fast local transcription by Georgi Gerganov
- **Tauri** - Lightweight desktop app framework
- **cpal** - Cross-platform audio library

## Support

- **Issues**: GitHub Issues
- **Discussions**: GitHub Discussions
- **Support**: use GitHub Issues after the repository is published

---

Made by the Zana team
