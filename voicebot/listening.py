"""Voicebot's listening helpers: wake-word matching, the always-on transcript and its
unread mark, and output scrubbing. Standard library only, so CI tests them without
the speech stack."""
import asyncio
import datetime
import difflib
from collections import deque
import json
import os
import re

from retention import file_lock

_ANSI = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\x1b[@-Z\\-_]")
# KEY=value anywhere in a name (API_KEY, GH_TOKEN, db_password), plus long token-like strings.
_SECRETS = [re.compile(r"(?i)\w*(token|key|secret|passw(or)?d|auth)\w*\s*[=:]\s*\S+"), re.compile(r"[A-Za-z0-9_\-]{32,}")]
_TRANSCRIPT_TIMESTAMP = re.compile(r"^\[(\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2})\] ")
_CONVERSATION_ID = re.compile(r"^[0-9a-f]{32}$")
DEFAULT_RETENTION_DAYS = 30
MAX_RETENTION_DAYS = 3650


def normalize_retention_days(value, default: int = DEFAULT_RETENTION_DAYS) -> int:
    """Accept a persisted setting without allowing zero or unbounded retention."""
    try:
        days = int(value)
    except (TypeError, ValueError):
        days = default
    return default if days < 1 else min(days, MAX_RETENTION_DAYS)


def conversation_screenshot_path(home: str, conversation_id: str) -> str:
    """Return the only screenshot path a conversation is allowed to own."""
    if not _CONVERSATION_ID.fullmatch(conversation_id):
        raise ValueError("invalid conversation id")
    return os.path.join(home, f"screen-{conversation_id}.jpg")


def remove_conversation_screenshot(home: str, conversation_id: str) -> None:
    """Remove one conversation's screenshot without scanning or deleting the folder."""
    try:
        os.remove(conversation_screenshot_path(home, conversation_id))
    except FileNotFoundError:
        pass


def clean(text: str, limit: int = 2500) -> str:
    """Strip terminal colors and anything that looks like a secret; keep the head and tail of long output."""
    text = _ANSI.sub("", text)
    for pat in _SECRETS:
        text = pat.sub("[hidden]", text)
    return text if len(text) <= limit else text[: limit // 2] + "\n...\n" + text[-limit // 2:]


_TOOL_NAME = re.compile(r"(?:tool_name:\s*|functions\.)([A-Za-z_][\w-]*)")
_DSML_PIPE = r"[|｜]"
_DSML_INVOKE = re.compile(
    rf"<{_DSML_PIPE}DSML{_DSML_PIPE}\s*invoke\s+([^>]+)>(.*?)(?:</{_DSML_PIPE}DSML{_DSML_PIPE}\s*invoke>|$)",
    re.S,
)
_DSML_PARAM = re.compile(
    rf"<{_DSML_PIPE}DSML{_DSML_PIPE}\s*parameter\s+([^>]+)>(.*?)</{_DSML_PIPE}DSML{_DSML_PIPE}\s*parameter>",
    re.S,
)
_DSML_ATTR = re.compile(r'([A-Za-z_][\w-]*)\s*=\s*(?:"([^"]*)"|\'([^\']*)\')')
_DSML_BLOCKS = (
    re.compile(
        rf"<{_DSML_PIPE}DSML{_DSML_PIPE}\s*(?:function_)?calls\b[^>]*>.*?</{_DSML_PIPE}DSML{_DSML_PIPE}\s*(?:function_)?calls>",
        re.S,
    ),
    re.compile(
        rf"<{_DSML_PIPE}DSML{_DSML_PIPE}\s*invoke\b[^>]*>.*?</{_DSML_PIPE}DSML{_DSML_PIPE}\s*invoke>",
        re.S,
    ),
    re.compile(
        rf"<{_DSML_PIPE}DSML{_DSML_PIPE}\s*parameter\b[^>]*>.*?</{_DSML_PIPE}DSML{_DSML_PIPE}\s*parameter>",
        re.S,
    ),
    re.compile(rf"</?{_DSML_PIPE}DSML{_DSML_PIPE}[^>]*>", re.S),
)
TOOL_CALL_MARKERS = ("<|tool_call", "<tool_call", "<function=", "<｜DSML｜", "<|DSML|", "</｜DSML｜", "</|DSML|")
# Where written-out tool calls are complete: the rest of the stream is not read (DeepSeek can loop on
# "</function>" after its DSML block for a minute, and the reply cannot be interrupted meanwhile).
TOOL_CALL_END = re.compile(rf"</{_DSML_PIPE}DSML{_DSML_PIPE}\s*\w*calls>")
MAX_HELD = 20000  # characters of written-out tool calls before the stream is cut off as runaway


def _parse_dsml_attrs(raw: str) -> dict[str, str]:
    return {k.lower(): (dq if dq is not None else sq) for k, dq, sq in _DSML_ATTR.findall(raw)}


def strip_dsml(text: str) -> str:
    """Remove DeepSeek DSML tool-call blocks and stray DSML tags from user-facing text."""
    if not text or "DSML" not in text:
        return text
    cleaned = text
    for pat in _DSML_BLOCKS:
        cleaned = pat.sub("", cleaned)
    cleaned = re.sub(r"</function>", "", cleaned)
    return re.sub(r"[ \t]{2,}", " ", cleaned).strip()


def is_silent_say(text: str) -> bool:
    """True when a tool call's `say` value requests silence (empty, lone '.', or punctuation-only)."""
    return not any(ch.isalnum() for ch in (text or ""))


def _arg_value(text: str):
    text = text.strip()
    try:
        return json.loads(text)
    except ValueError:
        return text


def _json_after(block: str, start: int) -> str:
    start = block.find("{", start)
    if start == -1:
        return "{}"
    try:
        return json.dumps(json.JSONDecoder().raw_decode(block, start)[0])
    except ValueError:
        return "{}"


def parse_text_tool_calls(text: str) -> list[tuple[str, str]]:
    """Tool calls a model wrote out as text instead of making them, as (name, JSON arguments).
    Formats: <|tool_call_begin|>tool_name: X, arguments: {...}<|tool_call_end|>;
    <|tool_call_begin|>functions.X:0<|tool_call_argument_begin|>{...}<|tool_call_end|> (Kimi);
    <tool_call>X<arg_key>k</arg_key><arg_value>v</arg_value></tool_call> (GLM);
    <tool_call>{"name": X, "arguments": {...}}</tool_call> (Hermes, Qwen);
    <function=X>{...} or <parameter=k>v</parameter></function> (Qwen coder);
    <｜DSML｜invoke name="X"><｜DSML｜parameter name="k" string="true">v</｜DSML｜parameter> (DeepSeek)."""
    calls = []
    for block in re.findall(r"<\|tool_call_begin\|>(.*?)(?:<\|tool_call_end\|>|$)", text, re.S):
        name = _TOOL_NAME.search(block)
        if name:
            calls.append((name.group(1), _json_after(block, name.end())))
    for block in re.findall(r"<tool_call>(.*?)(?:</tool_call>|$)", text, re.S):
        block = block.strip()
        if block.startswith("{"):
            try:
                obj = json.JSONDecoder().raw_decode(block)[0]
            except ValueError:
                continue
            args = obj.get("arguments", obj.get("parameters", {}))
            if obj.get("name"):
                calls.append((obj["name"], json.dumps(_arg_value(args) if isinstance(args, str) else args)))
            continue
        name = re.match(r"[A-Za-z_][\w.-]*", block)
        if name:
            pairs = re.findall(r"<arg_key>(.*?)</arg_key>\s*<arg_value>(.*?)</arg_value>", block, re.S)
            calls.append((name.group(0), json.dumps({k.strip(): _arg_value(v) for k, v in pairs})))
    for name, body in re.findall(r"<function=([\w.-]+)>(.*?)(?:</function>|$)", text, re.S):
        params = re.findall(r"<parameter=([\w.-]+)>(.*?)</parameter>", body, re.S)
        calls.append((name, json.dumps({k: _arg_value(v) for k, v in params}) if params else _json_after(body, 0)))
    for raw_attrs, body in _DSML_INVOKE.findall(text):
        invoke_attrs = _parse_dsml_attrs(raw_attrs)
        name = invoke_attrs.get("name", "").strip()
        if not name:
            continue
        parsed_params = {}
        for p_raw_attrs, val in _DSML_PARAM.findall(body):
            p_attrs = _parse_dsml_attrs(p_raw_attrs)
            key = p_attrs.get("name", "").strip()
            if not key:
                continue
            parsed_params[key] = val if p_attrs.get("string", "").lower() == "true" else _arg_value(val)
        calls.append((name, json.dumps(parsed_params)))
    return calls


def split_say(arguments: str) -> tuple[str, str]:
    """The spoken "say" field of a tool call, and the arguments without it (the tool never sees it).
    A single period (".") or punctuation-only value requests dead silence and returns "".
    """
    try:
        args = json.loads(arguments or "{}")
    except ValueError:
        return "", arguments
    if not isinstance(args, dict) or "say" not in args:
        return "", arguments
    say = str(args.pop("say") or "").strip()
    if is_silent_say(say):
        say = ""
    return say, json.dumps(args)


def repeats(say: str, text: str, share: float = 0.6) -> bool:
    """True when what a tool call would say is mostly already in the text spoken in the same step."""
    words = normalize(say).split()
    have = set(normalize(text).split())
    return bool(words) and sum(w in have for w in words) / len(words) >= share


class ToolCallText:
    """Splits a streamed reply into what may be spoken and the tool-call text a model wrote out,
    which is held back from its first marker to the end of the reply. A "<" that may begin a
    marker cut off at a chunk boundary waits for the next chunk."""

    def __init__(self):
        self.held = ""
        self._pending = ""

    def feed(self, text: str) -> str:
        if self.held:
            self.held += text
            return ""
        text, self._pending = self._pending + text, ""
        start = 0
        while (i := text.find("<", start)) != -1:
            rest = text[i:]
            if rest.startswith(TOOL_CALL_MARKERS):
                self.held = rest
                return text[:i]
            if any(marker.startswith(rest) for marker in TOOL_CALL_MARKERS):
                self._pending = rest
                return text[:i]
            start = i + 1
        return text

    @property
    def done(self) -> bool:
        """The written-out tool calls are complete (or runaway): stop reading the stream."""
        return bool(TOOL_CALL_END.search(self.held)) or len(self.held) > MAX_HELD

    def finish(self) -> str:
        """Text held only because it might have begun a marker."""
        out, self._pending = self._pending, ""
        return out


def normalize(text: str) -> str:
    return " ".join(re.sub(r"[^a-z0-9 ]+", " ", text.lower()).split())


def heard_wake_word(text: str, wake: str, threshold: float = 0.8) -> bool:
    """True when the wake word is in what was heard, allowing for small mis-hearings."""
    said, wake_words = normalize(text).split(), normalize(wake).split()
    if not wake_words:
        return True
    target, n = " ".join(wake_words), len(wake_words)
    for i in range(max(1, len(said) - n + 1)):
        if difflib.SequenceMatcher(None, " ".join(said[i:i + n]), target).ratio() >= threshold:
            return True
    return False


GOODBYES = ("goodbye", "good bye", "bye", "bye bye", "stop listening", "that s all", "thats all",
            "good night", "see you later", "talk to you later", "go to sleep")


def is_goodbye(text: str, max_words: int = 5) -> bool:
    """A short sign-off ("goodbye", "stop listening", "that's all"); longer sentences that merely
    mention one ("I said goodbye to her") do not count."""
    words = normalize(text).split()
    if not words or len(words) > max_words:
        return False
    said = " " + " ".join(words) + " "
    return any(f" {phrase} " in said for phrase in GOODBYES)


_VOICEPRINT_VERBS = ("enroll", "set up", "setup", "record", "redo", "train", "start", "make", "create", "do my", "mode",
                     "enable", "turn on", "activate", "use")
_REDO_WORDS = ("redo", "again", "new", "reset", "update", "replace", "rerecord", "re record", "re enroll")


def wants_voiceprint(text: str) -> bool:
    """"Let's enroll my voice", "set up my voice print", "voice print mode" and the like."""
    said = " " + normalize(text) + " "
    if any(p in said for p in (" enroll my voice ", " enrol my voice ", " roll my voice ", " learn my voice ", " enroll me ")):
        return True
    if " voice print " not in said and " voiceprint " not in said:
        return False
    return any(f" {verb} " in said or said.strip().startswith(verb) for verb in _VOICEPRINT_VERBS)


def wants_redo(text: str) -> bool:
    """"Redo my voice print", "record a new one", "do it again"."""
    said = " " + normalize(text) + " "
    return any(f" {word} " in said for word in _REDO_WORDS)


# Words that mean the user is asking about one of Voicebot's own features; the agent
# gets that feature's how-to (with its live state) injected for the turn.
TOPICS = {
    "voiceprint": ("voice print", "voiceprint", "my voice", "enroll", "only answer me", "other voices", "other people"),
    "wake": ("wake word", "wake up word", "wakeword", "asleep", "sleeping", "wake you"),
    "goodbye": ("goodbye", "stop listening", "go to sleep", "mute"),
    "mcp": ("mcp", "tool server", "tool servers", "plugin", "plugins"),
    "terminal": ("terminal", "command", "shell", "run a"),
    "screen": ("screen", "screenshot", "what am i looking at", "window", "app am i",
               "circle", "highlight", "draw", "point at", "overlay", "annotate"),
    "debug": ("debug", "what are you doing", "logs", "why didn t you", "why did you"),
    "transcript": ("transcript", "what did i say", "what was i saying", "earlier", "conversation", "conversations",
                   "last time", "yesterday", "compact", "logs"),
    "prompt": ("system prompt", "your prompt", "the prompt", "your instructions", "instructions", "prompt file"),
    "name": ("your name", "call you", "rename", "who are you", "wake word"),
    "settings": ("setting", "settings", "your voice", "different voice", "change your voice", "which model",
                 "your model", "reasoning", "thinking sounds", "mic check", "microphone", "orb", "your look", "mood"),
}


def topics(text: str) -> list[str]:
    said = " " + normalize(text) + " "
    return [name for name, words in TOPICS.items() if any(f" {w} " in said for w in words)]


class Transcript:
    """Locally retained transcript of everything heard and said, with a read mark."""

    def __init__(self, home: str, unread_limit: int = 6000,
                 retention_days: int = DEFAULT_RETENTION_DAYS, now=None):
        self.path = os.path.join(home, "transcript.md")
        self.mark = os.path.join(home, "transcript.read")
        self.unread_limit = unread_limit
        os.makedirs(home, exist_ok=True)
        self.retention_days = normalize_retention_days(retention_days)
        self._now = now

    @staticmethod
    def _line_timestamp(line: bytes):
        match = _TRANSCRIPT_TIMESTAMP.match(line.decode(errors="replace"))
        if not match:
            return None
        try:
            return datetime.datetime.strptime(match.group(1), "%Y-%m-%d %H:%M:%S")
        except ValueError:
            return None

    def prune_old(self, retention_days: int | None = None, now=None) -> int:
        """Drop only dated lines older than the configured window; preserve unknown lines."""
        days = normalize_retention_days(
            self.retention_days if retention_days is None else retention_days
        )
        cutoff = (now or self._now or datetime.datetime.now()) - datetime.timedelta(days=days)
        if not os.path.isfile(self.path):
            return 0

        try:
            with file_lock(self.path):
                try:
                    with open(self.mark, encoding="utf-8") as f:
                        old_mark = max(0, int(f.read().strip() or 0))
                except (OSError, ValueError):
                    old_mark = 0

                temp_path = self.path + ".tmp"
                removed = 0
                old_position = 0
                new_position = 0
                translated_mark = 0
                with open(self.path, "rb") as source, open(temp_path, "wb") as target:
                    for line in source:
                        old_position += len(line)
                        timestamp = self._line_timestamp(line)
                        if timestamp is not None and timestamp < cutoff:
                            removed += 1
                        else:
                            target.write(line)
                            new_position += len(line)
                        if old_position <= old_mark:
                            translated_mark = new_position

                if not removed:
                    os.remove(temp_path)
                    return 0

                os.replace(temp_path, self.path)
                with open(self.mark, "w", encoding="utf-8") as f:
                    f.write(str(min(translated_mark, new_position)))
                return removed
        except OSError:
            try:
                os.remove(self.path + ".tmp")
            except FileNotFoundError:
                pass
            return 0

    def clear(self) -> None:
        """Remove all transcript text while leaving the app-owned file boundary intact."""
        with file_lock(self.path):
            with open(self.path, "wb"):
                pass
            with open(self.mark, "w", encoding="utf-8") as f:
                f.write("0")

    def record(self, speaker: str, text: str) -> None:
        if not text.strip():
            return
        stamp = datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
        with file_lock(self.path):
            with open(self.path, "a", encoding="utf-8") as f:
                f.write(f"[{stamp}] {speaker}: {' '.join(text.split())}\n")

    def _size(self) -> int:
        try:
            return os.path.getsize(self.path)
        except OSError:
            return 0

    def tail(self, max_chars: int = 3000) -> str:
        """The newest whole lines of the transcript, up to `max_chars`."""
        try:
            with open(self.path, "rb") as f:
                f.seek(max(0, self._size() - max_chars))
                text = f.read().decode(errors="replace")
        except OSError:
            return ""
        if self._size() > max_chars and "\n" in text:
            text = text.split("\n", 1)[1]  # drop the partial first line
        return text.strip()

    def tail_lines(self, count: int) -> str:
        """Read the newest complete transcript lines, including long individual turns."""
        if count <= 0:
            return ""
        chunks = []
        position = self._size()
        newline_count = 0
        try:
            with open(self.path, "rb") as f:
                # Include the newline before the oldest requested line so a long
                # preceding turn is not returned with its speaker header cut off.
                while position > 0 and newline_count <= count:
                    size = min(4096, position)
                    position -= size
                    f.seek(position)
                    chunk = f.read(size)
                    chunks.append(chunk)
                    newline_count += chunk.count(b"\n")
        except OSError:
            return ""
        text = b"".join(reversed(chunks)).decode(errors="replace")
        return "\n".join(text.splitlines()[-count:]).strip()

    def search(self, words: str, limit: int = 12) -> list[str]:
        """Search bounded transcript chunks; return best-matching lines and their replies, newest last."""
        wanted = normalize(words).split()
        if not wanted or limit <= 0:
            return []

        max_wanted = max(map(len, wanted))

        def matching_words(text: str, *, line_start: bool) -> set[int]:
            lowered = text.lower()
            matches = set()
            for word_index, want in enumerate(wanted):
                offset = 0
                while (position := lowered.find(want, offset)) >= 0:
                    boundary = position == 0 and line_start
                    if position > 0:
                        before = lowered[position - 1]
                        boundary = not ("a" <= before <= "z" or "0" <= before <= "9")
                    if boundary:
                        matches.add(word_index)
                        break
                    offset = position + 1
            return matches

        # Keep only the newest result window; never retain a list proportional to transcript size.
        selected = deque()
        selected_indices = set()
        max_lines = 2 * limit

        def add(index: int, line: str) -> None:
            if index in selected_indices:
                return
            while len(selected) >= max_lines:
                old_index, _ = selected.popleft()
                selected_indices.remove(old_index)
            selected.append((index, line))
            selected_indices.add(index)

        try:
            with open(self.path, errors="replace") as f:
                previous = None
                index = 0
                line_started = False
                line_matches: set[int] = set()
                carry = ""
                line_buffer = ""
                line_head = ""
                line_tail = ""
                line_best = [0]

                def current_line() -> str:
                    return line_head + " ... " + line_tail if line_head else line_buffer

                def finish_line() -> None:
                    nonlocal previous, index, line_matches
                    if previous is not None:
                        prev_index, prev_line, prev_matches = previous
                        hits = len(prev_matches)
                        if hits:
                            if hits > line_best[0]:
                                line_best[0] = hits
                                selected.clear()
                                selected_indices.clear()
                            if hits == line_best[0]:
                                add(prev_index, prev_line)
                                add(index, current_line())
                    previous = (index, current_line(), line_matches)
                    index += 1
                    line_matches = set()

                while True:
                    chunk = f.readline(16 * 1024)  # cap memory even if one transcript line is unusually long
                    if not chunk:
                        break
                    display_fragment = chunk.rstrip("\r\n")
                    fragment = display_fragment
                    if not line_started:
                        fragment = fragment.split("] ", 1)[-1]
                        line_started = True
                    searchable = carry + fragment
                    line_matches.update(matching_words(searchable, line_start=not carry and not line_buffer))
                    carry = searchable[-(max_wanted + 1):]

                    if len(line_buffer) + len(display_fragment) <= 16 * 1024 and not line_head:
                        line_buffer += display_fragment
                    else:
                        if line_buffer:
                            line_head = line_buffer[:8 * 1024]
                            line_tail = line_buffer[-8 * 1024:]
                            line_buffer = ""
                        line_tail = (line_tail + display_fragment)[-8 * 1024:]

                    if chunk.endswith("\n"):
                        finish_line()
                        line_started = False
                        carry = ""
                        line_buffer = line_head = line_tail = ""
                if line_started:
                    finish_line()
                if previous is not None:
                    prev_index, prev_line, prev_matches = previous
                    hits = len(prev_matches)
                    if hits:
                        if hits > line_best[0]:
                            line_best[0] = hits
                            selected.clear()
                            selected_indices.clear()
                        if hits == line_best[0]:
                            add(prev_index, prev_line)
        except OSError:
            return []
        return [line for _, line in selected]

    async def search_async(self, words: str, limit: int = 12) -> list[str]:
        """Run disk scanning and scoring outside the caller's asyncio event loop."""
        return await asyncio.to_thread(self.search, words, limit)

    def mark_read(self) -> None:
        with file_lock(self.path):
            with open(self.mark, "w", encoding="utf-8") as f:
                f.write(str(self._size()))

    def take_unread(self) -> str:
        """Lines added since the last read (the newest `unread_limit` characters); marks them read."""
        with file_lock(self.path):
            try:
                with open(self.mark, encoding="utf-8") as f:
                    start = int(f.read().strip() or 0)
            except (OSError, ValueError):
                start = 0
            end = self._size()
            try:
                with open(self.path, "rb") as f:
                    f.seek(min(start, end))
                    unread = f.read(end - min(start, end)).decode(errors="replace")
            except OSError:
                unread = ""
            with open(self.mark, "w", encoding="utf-8") as f:
                f.write(str(end))
            return unread[-self.unread_limit:]
