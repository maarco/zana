# Agents Guide

This file gives AI/code agents the local context needed to work safely in this repository.

## Project Snapshot

Zana is a hands-free Voicebot desktop app for macOS. Speech recognition (Parakeet) and speech output (VibeVoice) run locally by default, and recognized text goes to the chat model you configure. The app is primarily a Tauri 2 desktop app with Rust backend code and vanilla HTML/CSS/JS frontend assets.

Privacy is core to the product: do not add cloud transcription, telemetry, uploaded audio, or network-dependent behavior unless the task explicitly asks for it and the privacy docs are updated.

## Repository Map

- `src-tauri/`: active Tauri app crate, Rust backend, commands, state, voicebot, onboarding, panel, and platform integration.
- `src-ui/`: app UI assets loaded by Tauri windows and panels; currently plain HTML/CSS/JS, not a bundled frontend app.
- `voicebot/`: the Python Voicebot agent and local speech server (Parakeet speech-to-text, VibeVoice text-to-speech), bundled into the app.
- `docs/`: architecture, API, plugin, onboarding, migration, and implementation notes. Some docs are plans or roadmaps — treat them as planned direction, not proof that code exists.
- `src-tauri/tests/`: the active integration and contract tests. `app_contracts.rs` asserts that specific Preferences UI markers and Tauri commands stay wired together, so renaming a UI id or dropping a command will fail these tests.
- `tests/` (root): holds only `test_security_policy.py`, a Python unittest for `SECURITY.md` and `PRIVACY.md`. It is not in the Cargo workspace, and CI does not run it. The pre-Tauri `src/` egui tree was removed.
- `scripts/`: macOS build, signing, and notarization helpers.

The root `Cargo.toml` currently declares only `src-tauri` as a workspace member, so default build and test commands exercise the Tauri crate.

## Before Editing

1. Run `git --no-optional-locks status --short --branch` before editing. Identify the active branch and any existing changes; preserve work you did not create.
2. Treat `main` as read-only for implementation. Use a task branch based on `origin/main`, or a dedicated worktree if the current checkout is shared or dirty. If no suitable branch exists and branch creation is not authorized, stop and ask before editing. Do not switch a dirty checkout, stash or move its changes, or reset it without approval.
3. Read the live codepath before changing it; some docs describe planned or migrated designs. Keep edits scoped to the requested behavior.
4. Do not commit generated build outputs, model weights, `.DS_Store`, `target/`, or local app data. Change `Cargo.lock` only when dependencies or the workspace package version change.

## Branch and Pull Request Policy

- Never commit directly to `main`, push directly to `main`, force-push a shared branch, or bypass required checks. Apply changes to `main` through a pull request with passing required CI and maintainer approval.
- Local edits, commits, pushes, opening a PR, and merging are separate actions. Only perform the actions the user authorized. If the task is only to inspect or prepare, leave Git history and GitHub untouched.
- If you discover work started on `main`, stop, report the exact files affected, and ask where to continue. Do not silently revert the edits or carry them into another branch.

## CI/CD and Releases

1. Land changes to release automation in a separate PR from the version bump, unless the maintainer explicitly approves combining them. Verify the trigger, source commit, permissions, skip and failure paths, and artifact checks. Test packaging in a non-publishing run where available. Keep PR CI free of signing secrets and publishing permissions; never run untrusted PR code with those privileges.
2. Prepare a release in a version-bump PR. Keep `Cargo.toml`, `src-tauri/tauri.conf.json`, the workspace version entry in `Cargo.lock`, and `CHANGELOG.md` in sync. Confirm required CI passed on the commit being released. If merging the version bump automatically publishes, tell the maintainer before merge and treat merge approval as release approval.
3. Do not push release tags, dispatch a publishing run, or publish assets without explicit release authorization. Check the current workflow before acting; do not assume an unmerged automation change is live. Never move or reuse a published tag or overwrite release assets to recover from a failure.
4. Before reporting a release shipped, verify the completed release run, its source commit and tag, and the published artifact. Before replacing an installed app, confirm the installation target is authorized, check the DMG checksum, expected Developer ID and notarization, and preserve the previous app for rollback. After installing, verify the bundle version at the target path. Do not treat a green build as proof of publication or installation.

## Common Commands

```bash
# Check the active workspace
cargo check

# Run all tests
cargo test

# Run the contract tests (assert Preferences UI <-> command wiring)
cargo test --test app_contracts

# Run a single focused test by name
cargo test preferences_exposes_rewrite_provider_fields

# Format Rust
cargo fmt

# Lint Rust when available
cargo clippy --all-targets --all-features -- -D warnings

# Run the app
cargo run -p Zana-app

# Run with debug logs
RUST_LOG=debug cargo run -p Zana-app

# Build release binary
cargo build -p Zana-app --release

# Build Tauri app bundle
cargo tauri build
```

For long-running local app tests, the README uses:

```bash
tmux new-session -d -s Zana "cargo run -p Zana-app 2>&1 | tee /tmp/Zana-run.log"
tmux attach -t Zana
```

## Coding Notes

- Prefer existing Rust module boundaries: `commands`, `state`, `voicebot`, `panel` (macOS NSPanel orb window), and `onboarding`.
- Register new Tauri commands in the relevant `commands` module and in the `tauri::generate_handler!` list in `src-tauri/src/main.rs`.
- Keep frontend changes compatible with the current vanilla `src-ui/` setup unless the task explicitly introduces a build pipeline.
- When changing UI-facing command payloads, update Rust types, frontend callers, and docs/tests together.
- The Voicebot System Prompt is the `voicebot-prompt` field in Preferences, saved through `save_voicebot_prompt`. `voicebot/system_prompt.default.md` and `voicebot/tool_guidance.md` ship in the app bundle, and `src-tauri/tests/app_contracts.rs` checks that the bundle lists them.
- Treat macOS-specific code carefully. Accessibility, microphone permission, and NSPanel behavior are user-visible and easy to regress.
- Prefer typed parsing/serialization via `serde`/`toml`/`serde_json` over ad hoc string manipulation.
- Add or update focused tests for nontrivial behavior changes. The project docs expect agents to validate compilation and tests before handing work back.

## Manual QA Triggers

Use manual checks when a change touches:

- Microphone permissions.
- The local speech server (`voicebot/voice_server.py`: Parakeet speech-to-text, VibeVoice text-to-speech) or its transcription flow.
- The Voicebot System Prompt field, or the chat model provider fields in Preferences > Model.
- Auto-paste behavior.
- Floating orb lifecycle, fullscreen overlay behavior, or `src-ui/orb*` assets.
- macOS packaging, entitlements, signing, notarization, or `tauri.conf.json`.

## Documentation Expectations

- Update `README.md`, `INSTALL.md`, `PRIVACY.md`, or files under `docs/` when behavior, setup, privacy posture, or extension APIs change.
- Keep user-facing docs aligned with the actual runtime path, not only design specs.
- When a doc is aspirational or a plan, avoid treating it as proof that code exists.

## Handoff Checklist

Before reporting completion:

1. Summarize the files changed.
2. State exactly which checks ran and their results.
3. Call out checks that could not run, especially macOS permission or hardware-dependent tests.
4. Mention any existing unrelated dirty files that were left untouched.
