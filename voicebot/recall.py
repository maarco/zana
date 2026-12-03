"""Recall: the part of Voicebot's memory that brings up what the user already said or decided while it
listens, the way a person remembers something the moment they hear a related word. It reads the stored
memories (memories.md, written by the background memory pass) and the transcript, and hands the model a
short briefing behind the scenes. It never speaks.

It runs three ways (agent.py): the model calls the recall tool; the first turn after the user was idle;
right after the conversation is compacted."""
import asyncio
import os
import re
from collections.abc import Awaitable, Callable

MEMORIES_FILE = "memories.md"
MAX_MEMORIES = 4000  # characters of memories.md read, newest kept
MAX_LINES = 3000  # characters of transcript lines read
TIMEOUT = 8.0  # seconds before the model's answer is given up on; the turn goes on without it

ROLE = """You are recall, the part of a voice assistant's memory that brings up what it already knows about \
its user while it listens, the way a person suddenly remembers something when they hear a related word. \
You never talk to the user; what you write goes to the assistant behind the scenes, before it answers.

Your job: given what is happening now, pick from the stored memories and past conversation lines only what \
helps the assistant answer or act on it right now: the user's preferences, corrections they gave, decisions, \
names, project facts, unfinished requests, and gotchas. Leave out small talk, background noise, and anything \
unrelated to what is happening now. When two facts disagree, trust the newer one. Never invent anything.

Write at most 6 short lines, each one plain fact starting with "- ". If nothing is relevant, write exactly \
NOTHING."""

STOP = set("about after again could every going really should their there these thing think those where which \
while would yeah right maybe something anything just like know want okay".split())

Ask = Callable[[str, str], Awaitable[str]]  # (system, user) -> reply text


def read_memories(home: str, limit: int = MAX_MEMORIES) -> str:
    try:
        with open(os.path.join(home, MEMORIES_FILE), encoding="utf-8", errors="replace") as f:
            text = f.read().strip()
    except OSError:
        return ""
    return text[-limit:]


def keywords(text: str, n: int = 5) -> list[str]:
    """The longest distinct words, a cheap stand-in for what the talk is about."""
    words = {w for w in re.findall(r"[a-z][a-z0-9'-]{4,}", text.lower()) if w not in STOP}
    return sorted(words, key=lambda w: (-len(w), w))[:n]


async def recall(ask: Ask, now: str, memories: str, search: Callable[[str], Awaitable[list[str]]],
                 timeout: float = TIMEOUT) -> str:
    """A briefing of what bears on `now`, or "" when there is nothing (or recall fails or is slow)."""
    lines: list[str] = []
    for found in await asyncio.gather(*(search(word) for word in keywords(now))):
        lines += [line for line in found if line not in lines]
    past = "\n".join(lines)[-MAX_LINES:]
    if not memories.strip() and not past:
        return ""
    user = (f"What is happening now:\n{now.strip()}\n\nStored memories:\n{memories.strip() or '(none)'}\n\n"
            f"Past conversation lines that share words with it:\n{past or '(none)'}")
    try:
        reply = (await asyncio.wait_for(ask(ROLE, user), timeout)).strip()
    except Exception:  # noqa: BLE001 - recall is a bonus; the turn goes on without it
        return ""
    if not reply or reply.upper().startswith("NOTHING"):
        return ""
    return "\n".join(line for line in reply.splitlines() if line.strip().startswith("-"))[:1500]
