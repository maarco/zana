# Voicebot

Zana's voice agent (macOS, Apple Silicon). Zana starts it on launch: it installs
what it needs, starts the processes below and shows a floating orb. Fn dictation
and Whisper are retired.

## How it runs

Zana supervises three processes (code in this folder, bundled into the app):

| Process | What it does |
|---|---|
| `livekit-server` | Local LiveKit room server; random keys and free ports on every start |
| `voice_server.py` | Local speech: Parakeet speech-to-text, VibeVoice text-to-speech |
| `agent.py` | The agent: wake word, transcript, chat model, tools, MCP servers |

The orb joins a fresh room as your mic and speaker. Zana mints the join token
itself and answers the agent's calls: `zana.paste`, `zana.screen`,
`zana.screenshot`, `zana.mute`. After startup, Zana checks all three processes
and the speech server's health. A dead process or a speech generation stalled
for more than 60 seconds starts bounded recovery; after three recovery failures
in ten minutes, the orb shows one error and the loop stops. Quitting Zana stops
all three processes; a crash leaves a `pids` file that the next launch cleans up.

Prerequisites: `brew install uv livekit`. The first start creates a Python 3.12
environment (about 1.5 GB) and downloads the speech models and voices, so keep
at least 10 GB free. Zana checks free space before each download, shows setup
progress, retries transient network failures with capped backoff, and exposes
Retry setup in onboarding and Preferences when a start fails.

## Your files

Everything per-user lives in the Voicebot folder,
`~/Library/Application Support/Zana/voicebot/` (Preferences > Voicebot > Open Folder):

| File | What it is |
|---|---|
| `.env` | Keys and models (never committed; see below) |
| `system_prompt.md` | Your personal instructions (edit them in Preferences); never overwritten after creation |
| `.prompt-migration.json` | App-owned record that the one-time legacy tool-guidance offer was made |
| `config.json` | Terminal switch, wake word, transcript retention and chat model, written by Zana |
| `mcp.json` | MCP servers, Claude Desktop format |
| `transcript.md` | Transcript of everything heard and said; dated lines older than the configured retention window are pruned at conversation start |
| `memories.md` | Durable facts the background memory pass distilled from the transcript; recall reads them, and Voicebot is told to use them without reading them out |
| `.memory-cursor` | How far the background memory pass has read `transcript.md` |
| `logs/` | `debug.jsonl` (most recent 20 MB for the Debug window), plus each process's log |
| `fillers/` | Cached thinking-sound audio and its manifest |
| `venv/`, `voices/` | The Python environment and VibeVoice voices |
| `cache/huggingface/`, `cache/uv/` | Zana-owned model and package caches; scoped here so shared caches are not claimed |
| `prompt-history/` | The 20 newest saved versions of the system prompt |

Current tool help is bundled with the app in `tool_guidance.md` and is placed before your personal prompt at runtime. It is not copied into `system_prompt.md`; edits to your personal instructions therefore never remove current tool guidance. Existing prompts are preserved, with a one-time opt-in offer to remove only exact unchanged stock tool-guide lines.

Each terminal job log is capped at 5 MB, named for its conversation, and removed
when that conversation ends. The default transcript retention is 30 days; set
it or use Clear Transcript in Preferences > Voicebot. Searching the transcript
scans bounded chunks on a worker thread so a large transcript does not delay
Voicebot replies.

Older Zana versions downloaded models to the shared `~/.cache/huggingface/hub/`.
On the first start with this version, Zana moves its three exact model folders
into `cache/huggingface/hub/`; nothing else in the shared caches moves. Zana never
removes `~/.cache/huggingface/` or `~/Library/Caches/uv/` on its own, because other
applications may use them. Check their ownership before removing anything there manually.

Preferences > Model sets the chat model (API key, model, OpenAI-compatible API
URL), its reasoning level and the vision model; Preferences > Voicebot sets the
voice. Zana writes them into `config.json`, readable only by you, and a change
starts a fresh conversation so it applies at once. When the model fails,
Voicebot says why out loud. Test AI sends the request Voicebot sends.

`.env` settings (all optional, for special setups):

```
VISION_BASE_URL=... VISION_API_KEY=...        # vision model on another provider
TTS_BASE_URL=... TTS_MODEL=...                # another OpenAI-compatible speech server
OPENROUTER_API_KEY=... OPENROUTER_MODEL=...   # only used when Preferences > Model has no model
```

## What it does

- **Wake word** (Preferences): Voicebot sleeps until it hears it. Everything you
  say is still written to `transcript.md`; on the wake word it gets the unread
  part, so it knows what you said while it slept.
- **Transcript privacy**: Preferences > Voicebot keeps dated transcript lines for
  30 days by default, prunes older lines when a conversation starts, and has a
  Clear Transcript action that is safe to use while Voicebot is running. Chat
  compaction does not extend or shorten this local retention window.
- **Memory**: when a conversation starts, a background pass sends the transcript
  lines it has not read yet to the chat model in Preferences and keeps only
  durable facts in `memories.md`; recall brings the relevant ones up later, and
  Voicebot is told to use them without reading them out. The pass needs at least
  60 new lines, reads at most 1,200 lines or 24,000 characters per run, and
  catches up on a large backlog over several conversations. `logs/memory-pass.log` records one line per run.
- **Voice print**: say "set up my voice print" and talk for about ten seconds;
  from then on Voicebot only answers your voice (SpeechBrain ECAPA, run locally;
  only a 192-number voice signature is saved, never audio). Other voices still
  go to the transcript, marked "Other" (while Voicebot is talking they are
  dropped instead). Clear it in Preferences.
- **Only your voice interrupts**: from the first conversation after a voice
  print is set up, other voices (a TV, people in the room) no longer stop
  Voicebot mid-reply or mid-tool-step; your voice does, checked after half a
  second of speech (a one-word "stop" is checked when it ends). "Let anyone
  interrupt you"
  (`change_setting interrupt anyone`) switches back to any voice, and
  `interrupt voice` turns it on again; either applies from the next
  conversation.
- **Goodbye**: "goodbye", "stop listening" or "that's all" puts it to sleep
  (wake word set) or turns the mic off.
- **One sentence at a time**: replies are cut to one sentence (a short opener
  like "I'm listening." is skipped). Numbers are spoken as words; paths, links,
  code and JSON are never read out.
- **Thinking sounds**: short clips are cached in the selected voice and retain
  their quiet endings. When enabled, clips made with older audio processing are
  regenerated in the background when Voicebot starts; the old cache remains
  available until the replacement is ready. Configure them in Preferences > Voicebot.
- **Tools**: `see_screen`, `look_at_screen` (vision model; its
  `screen-<conversation-id>.jpg` is removed when that conversation ends; when
  `auto_screenshot` is on, a fresh main-display screenshot also attaches
  automatically on each turn unless a password field is focused or its focus cannot be read),
  `inspect_ui` (reads the frontmost or named app's Accessibility tree into a
  numbered table; never lists password fields), `ui_action` (presses, focuses,
  clicks, or types into `#N` background-first via Accessibility with stale-target
  checks and irreversible-action confirmation), `locate_on_screen` (vision
  grounding fallback for non-AX controls), `mouse_action` (click, double-click,
  right-click, move, drag, scroll with AX point-safety checks),
  `draw_on_screen` (draws transparent click-through circles, boxes, highlights,
  arrows, numbered steps, floating text, or glass notes directly on screen, or
  clears them),
  `type_up` (pastes at your cursor), `press_keys`, `stop_listening` (also said with "goodbye"),
  `search_conversations` (the locally retained transcript across conversations within the configured retention window), `run_terminal`,
  `run_applescript` and `check_job`/`stop_job`/`list_jobs` (only with the Terminal
  Tool switch), and `list/add/remove/reload_mcp_servers` (adding and removing need
  the Terminal Tool switch). Every tool call carries a required "say" field the
  model writes for that call ("Let me check your Downloads folder"); it is spoken
  while the tool runs and never reaches the tool.
- **Terminal jobs**: a command still running after three seconds keeps going as
  a job; its output streams to `jobs/<conversation-id>-job-<n>.log`, Voicebot gets the job number and
  process id, and it is told when the job ends. Long-job replies warn that the
  named job stops when the conversation closes (including orb close), Voicebot
  settings change, or Voicebot restarts after a service failure; it cannot be
  resumed later. When the conversation closes, its log is removed after the job
  is stopped and its output drain finishes. Jobs also stop after 15 minutes or
  when explicitly stopped.
- **Compaction**: past 24,000 characters (besides the instructions), the older
  part of the conversation is folded into a summary and the last three turns stay
  word for word; the Debug window shows each compaction and every reply shows the
  conversation size. The transcript file is independently bounded by age or
  Clear Transcript.
- **Orb**: drag to move, click to mute, double-click for a new conversation
  (applies prompt, MCP and switch changes), right-click for the Debug window.
- **Debug window**: every step live: what it heard (and whether it ignored it),
  what it said, each tool call with arguments and output, wake and sleep,
  model and errors.
- **Updates**: soon after it starts and every 6 hours, Voicebot looks for a newer
  release on GitHub and asks once per version whether to update (or say "update
  Zana"). `update_zana` downloads the release's disk image, checks its checksum,
  that it is signed by the same developer as the running app and notarized, and
  its version, then quits Zana, swaps the app in place and opens it again; Voicebot
  comes back and says the version. Any failure keeps the old app. The result is
  in `update.json` and `logs/update.log`.

## Tests

```
python -m unittest discover -s voicebot/tests -p "test_*.py"   # CI: no installs needed
"<Voicebot folder>/venv/bin/python" voicebot/tests/e2e_probe.py agent   # live, needs Voicebot running
"<Voicebot folder>/venv/bin/python" voicebot/tests/e2e_probe.py zana    # Zana's handlers, live
```

The live check plays Zana in a fresh room and drives the real agent with typed
turns; it calls the real chat model.
