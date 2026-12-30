# Privacy Policy

Last updated: December 21, 2026

Zana is a local-first macOS voice assistant. Voicebot is enabled by default.
Speech recognition and spoken replies use local models by default, but the text
conversation and any information returned by tools can be sent to the model
provider you configure. Zana does not operate a central service that receives
your conversations.

## Voice and transcripts

Voicebot uses the microphone while it is running. A local LiveKit server passes
the audio to the local Parakeet speech-to-text model; microphone audio is not
sent to the chat model. Voicebot writes a transcript of what it hears and says to
`~/Library/Application Support/Zana/voicebot/transcript.md`. Dated lines older
than the configured retention window are pruned when a conversation starts;
the default is 30 days. Preferences > Voicebot lets you change the window or
use Clear Transcript while Voicebot is running.

By default, the wake word is empty, so Voicebot answers each recognized turn.
If you set a wake word in Preferences > Voicebot, speech is still transcribed
and saved while Voicebot is asleep. When it hears the wake word, the unread
transcript text is included in the request to the chat model. This lets it
respond to what you said while it was asleep; it also means nearby speech may
be included in that text.

Replies are spoken with the local VibeVoice model by default. If you configure
`TTS_BASE_URL` in the Voicebot `.env` file, reply text is sent to that speech
endpoint instead. Voicebot can also save a local voice signature if you ask it
to set up a voice print. The signature is used on-device; raw enrollment audio
is not saved as the voice print.

## Information sent to model providers

The API URL and API key in Preferences > Model select the OpenAI-compatible
chat endpoint. Requests can include your recognized speech, recent conversation
text, the Voicebot system prompt, and tool results. If you enable the Terminal
Tool or configure MCP servers, their returned output can also be included in
chat requests. The Terminal Tool is off by default.

When Voicebot uses `see_screen`, it reads the frontmost app and window title;
that text, and any configured screen-history command output, is returned to the
chat model. When Voicebot uses `inspect_ui`, Zana reads the target app's
macOS Accessibility element labels, roles, values (excluding password and
secure text fields, which are never read or listed), and bounds, returning that
list to the chat model so `ui_action` can act on controls directly. When
Voicebot uses `look_at_screen` or `locate_on_screen`, Zana captures a
screenshot, scales it locally, and sends it to the configured Vision Model.
When `auto_screenshot` is enabled (off by default; toggleable via `change_setting`), Zana also
captures a scaled main-display screenshot when you submit a spoken or typed
turn, attaches only that turn's screenshot to the chat model, and deletes the
temporary file immediately; auto-capture automatically pauses whenever a
password or credential field is focused or the focused field cannot be read.
When Voicebot uses `draw_on_screen`,
Zana renders transparent click-through visual annotations locally on top of your
main display; nothing from the overlay is saved to disk or sent over the
network. If
no separate Vision Model is set, the chat model is used. Screen content and UI
labels can contain sensitive information, so only ask Voicebot to inspect a
screen or app when you are comfortable sharing that content with the selected
endpoint.

These requests go to the API URL you choose. It may be a remote provider or a
local server. For a remote provider, its privacy, logging, and retention
policies apply; Zana cannot control what that provider keeps. API keys are
stored in Zana's local settings. You can change the provider or use a local
model endpoint in Preferences > Model.

Preferences > Model also asks OpenRouter which providers serve a model, but only when
the API URL is an OpenRouter address and the model is written as `author/model`.
The request runs when Preferences loads, after a 320 ms pause while you edit the
Model or API URL field, and when you press Refresh. Zana sends an HTTPS GET to
`openrouter.ai` with the author and model name in the URL path (any `:variant`
suffix is removed first) and a fixed User-Agent. It sends no API key, prompt,
transcript or audio. A partly typed `author/model` name can be sent if typing
pauses for 320 ms.

### Background memory pass

When a conversation starts, Voicebot sends the transcript lines written since its
last pass, mostly from earlier conversations, to the same chat model you selected
in Preferences > Model, and asks it to keep only durable facts: preferences,
corrections, decisions, project facts, and open loops. The request also includes
the facts already stored in `memories.md` and a few current settings (the
assistant's name, wake word, voice, chat model name, and whether the terminal
tool is on), so the model can skip known facts and drop outdated ones. This text
is sent when a conversation starts even if you say nothing that needs a reply.

The model's answer is stored locally in `memories.md`, and later conversations
can bring those facts up through recall. The file keeps at most 16,000
characters; past that, the oldest facts are dropped.

The pass is bounded and skipped when little is new: it needs at least 60 unread
transcript lines, reads at most 1,200 lines or 24,000 characters per pass, and
catches up on a large backlog over several conversations. Lines the transcript
retention window removes first are never read, and speech the voice print did not
match or could not check is left out. The pass keeps its cursor in
`.memory-cursor` and writes one line per run to `logs/memory-pass.log`. If the
model call fails, the cursor does not move and the same lines are retried when
the next conversation starts.

Clear Transcript does not remove facts already stored in `memories.md`; a pass
running while you clear stores nothing. Use Preferences > Data & Privacy >
Remove All Zana Data, or delete `memories.md`, to clear what the pass has stored.

## Local files and downloads

Voicebot stores its files in `~/Library/Application Support/Zana/voicebot/`.
This includes the transcript, prompt, configuration, optional `.env` and MCP
settings, logs, voice assets, and a conversation-scoped screenshot
`screen-<conversation-id>.jpg` for the active conversation. The screenshot and
that conversation's terminal job logs are removed when the conversation ends. After a
crash, the next start removes any leftover job logs and screenshots.
Zana's other settings and application data are also stored locally under
`~/Library/Application Support/Zana/`. Use Preferences > Voicebot > Open Folder
to inspect the Voicebot files. Operational history is bounded: `logs/debug.jsonl`
keeps at most 20 MB, each terminal job log keeps at most 5 MB, and prompt history
keeps the 20 newest prompt backups. Transcript search reads bounded chunks off the
agent event loop; age pruning removes only dated transcript lines, while Clear
Transcript removes all local transcript text and resets its unread marker.
`memories.md` and `.memory-cursor` hold what the background memory pass distilled
and how far it has read; `logs/memory-pass.log` keeps at most 1 MB.

The complete macOS write inventory is:

- `~/Library/Application Support/Zana/` for Zana settings, the local API key,
  onboarding state, plugins, crash output, and legacy Whisper models.
- `~/Library/Application Support/Zana/voicebot/` for the Voicebot files named
  above, including `venv/`, `voices/`, `fillers/`, `prompt-history/`, `jobs/`,
  `pycache/`, `pids`, and port/update state.
- `~/Library/Application Support/Zana/voicebot/cache/huggingface/` and
  `~/Library/Application Support/Zana/voicebot/cache/uv/` for app-scoped model
  and package caches.
- `~/Library/Application Support/app.zana/` for Tauri/WebView application data,
  `~/Library/Caches/app.zana/` for its cache, and
  `~/Library/Logs/app.zana/` for Rust logs.
- Older versions downloaded models to `~/.cache/huggingface/hub/`. The first
  Voicebot start with this version renames Zana's three exact model folders from
  there into `~/Library/Application Support/Zana/voicebot/cache/huggingface/hub/`
  (a move on the same disk: nothing is copied or sent). The shared
  `~/.cache/huggingface/` and `~/Library/Caches/uv/` roots are otherwise
  untouched; they are not Zana-owned paths.
- macOS's temporary directory for short-lived audio request files; those files
  are deleted after each transcription request.

Preferences > Data & Privacy > Remove All Zana Data requires an explicit
in-product confirmation, stops Voicebot, and moves only the exact app-owned
roots to the recoverable Trash. It never deletes recursively and refuses a
symlinked cleanup root. The shared legacy locations `~/.cache/huggingface/` and
`~/Library/Caches/uv/` are not cleanup targets because their entries may belong
to other applications, and Zana never removes them on its own. If a move fails
partway, Preferences lists the locations already in the Trash.

On first launch, Zana downloads Python packages, local speech models, and voice
assets needed to run Voicebot. The app checks GitHub for release information
soon after startup and every six hours; it asks before installing an update.
These downloads and release checks do not include your microphone audio or
transcript. Zana does not send usage analytics or telemetry to a Zana service.

## macOS permissions

- Microphone: lets Voicebot capture speech for local transcription.
- Accessibility: lets Voicebot inspect app UI elements (excluding password and
  credential values), press/focus/type into controls, paste text, send keyboard
  presses, and perform pointer actions when you use its computer-control tools.
  It is not required for speech recognition.
- Screen Recording: lets Voicebot capture a screenshot when you ask it to look
  at your screen, and automatically on each turn while `auto_screenshot` is
  enabled (auto-capture pauses whenever Secure Event Input or a password /
  credential field is focused, if Accessibility permission is off, or if the focused field cannot be read). It is not
  required for voice conversations. If access is denied, Zana provides a Screen
  Recording Settings recovery path and checks again after you grant access; a
  relaunch is not required.
- Automation: lets Zana use Apple Events through System Events for keyboard
  actions, pasting, frontmost-app context, and AppleScript tools you request.
  macOS may ask on the first action. If access is denied, enable Zana under
  System Settings > Privacy & Security > Automation.

You can review or revoke these permissions in System Settings > Privacy &
Security. If you delete local transcript or screenshot files, that does not
remove information already sent to a model provider; contact that provider for
its data-retention controls.

## Privacy contact

For privacy questions, contact the maintainer through the [repository owner's
GitHub profile](https://github.com/maarco). GitHub private vulnerability
reporting is not currently enabled for this repository; use that profile to
request a private channel before sharing sensitive details.
