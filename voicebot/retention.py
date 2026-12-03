"""Small bounded-retention helpers for Voicebot's local logs and prompt snapshots."""
from contextlib import contextmanager
import fnmatch
import json
import os
import re

try:
    import fcntl
except ImportError:  # Windows uses msvcrt for the same sidecar lock.
    fcntl = None
    import msvcrt


@contextmanager
def file_lock(path: str):
    """Hold the sidecar lock shared by Python writers and native cleanup commands."""
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, exist_ok=True)
    with open(path + ".lock", "a+b") as lock_file:
        if fcntl is not None:
            fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX)
        else:
            lock_file.seek(0)
            msvcrt.locking(lock_file.fileno(), msvcrt.LK_LOCK, 1)
        try:
            yield
        finally:
            if fcntl is not None:
                fcntl.flock(lock_file.fileno(), fcntl.LOCK_UN)
            else:
                lock_file.seek(0)
                msvcrt.locking(lock_file.fileno(), msvcrt.LK_UNLCK, 1)


def append_bounded(path: str, data: bytes, max_bytes: int, *, preserve_lines: bool = False,
                   trim_to: int | None = None) -> None:
    """Append bytes while keeping the file at or below ``max_bytes``.

    When a trim is needed, retain the newest part of the file and then append. By default the
    trim leaves 20% headroom so streaming writers do not rewrite the entire log for every chunk.
    """
    if max_bytes <= 0:
        return
    if len(data) > max_bytes:
        data = data[-max_bytes:]
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, exist_ok=True)
    try:
        size = os.path.getsize(path)
    except OSError:
        size = 0
    if size + len(data) <= max_bytes:
        with open(path, "ab") as f:
            f.write(data)
        return

    target_size = max_bytes * 4 // 5 if trim_to is None else trim_to
    target_size = max(0, min(target_size, max_bytes))
    keep = max(0, target_size - len(data))
    tail = b""
    if size and keep:
        with open(path, "rb") as f:
            start = max(0, size - keep)
            f.seek(start)
            if preserve_lines and start:
                f.readline()  # discard the partial oldest line
            tail = f.read()

    temp_path = path + ".tmp"
    with open(temp_path, "wb") as f:
        f.write(tail)
        f.write(data)
    os.replace(temp_path, path)


def append_bounded_jsonl(path: str, event: dict, max_bytes: int) -> None:
    """Append one JSONL event, omitting oversized payloads rather than writing invalid JSON."""
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, exist_ok=True)
    with file_lock(path):
        line = json.dumps(event, default=str, separators=(",", ":")).encode("utf-8")
        if len(line) + 1 > max_bytes:
            line = json.dumps({"t": event.get("t"), "kind": event.get("kind", "event"),
                               "truncated": True}, separators=(",", ":")).encode("utf-8")
        if len(line) + 1 > max_bytes:
            line = b'{"truncated":true}'
        record = line + b"\n"
        try:
            with open(path, "rb") as f:
                f.seek(0, os.SEEK_END)
                if f.tell():
                    f.seek(-1, os.SEEK_END)
                    if f.read(1) != b"\n":
                        record = b"\n" + record
        except FileNotFoundError:
            pass
        append_bounded(path, record, max_bytes, preserve_lines=True)


def prune_prompt_history(directory: str, keep: int = 20) -> int:
    """Keep only the newest ``keep`` system-prompt backups; return the removed count."""
    if keep < 0:
        raise ValueError("keep must not be negative")
    try:
        names = sorted(name for name in os.listdir(directory)
                       if name.startswith("system_prompt-") and name.endswith(".md")
                       and os.path.isfile(os.path.join(directory, name)))
    except FileNotFoundError:
        return 0
    removed = 0
    for name in names[:-keep] if keep else names:
        try:
            os.remove(os.path.join(directory, name))
            removed += 1
        except FileNotFoundError:
            pass
    return removed


# ponytail: assumes one Voicebot per data folder; add a folder lock if two instances can overlap.
def sweep_crash_leftovers(home: str) -> None:
    """Delete the per-conversation job logs and screenshots a crashed run left in the Voicebot folder.

    Exact names only: *-job-*.log and its .tmp under jobs/, screen-*.jpg, and the legacy jobs/<n>.log
    and screen.jpg. Symlinks are never followed, and a file that cannot be deleted does not stop startup.
    """
    for name, path in _plain_files(os.path.join(home, "jobs")):
        job_log = fnmatch.fnmatchcase(name, "*-job-*.log") or fnmatch.fnmatchcase(name, "*-job-*.log.tmp")
        if job_log or re.fullmatch(r"[0-9]+\.log", name):
            _remove_quietly(path)
    for name, path in _plain_files(home):
        if fnmatch.fnmatchcase(name, "screen-*.jpg") or name == "screen.jpg":
            _remove_quietly(path)


def _plain_files(folder: str) -> list[tuple[str, str]]:
    """(name, path) for the regular files directly inside folder; a symlinked folder is skipped whole."""
    if os.path.islink(folder):
        return []
    try:
        with os.scandir(folder) as entries:
            return [(entry.name, entry.path) for entry in entries if entry.is_file(follow_symlinks=False)]
    except OSError:
        return []


def _remove_quietly(path: str) -> None:
    try:
        os.remove(path)
    except OSError:
        pass  # a leftover that cannot be deleted must not stop Voicebot from starting
