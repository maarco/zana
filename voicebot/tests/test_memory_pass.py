"""The background memory pass: cursor handling, the prompt contract, and reconciliation with settings."""
import asyncio
import datetime
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))

from listening import Transcript  # noqa: E402
from memory_pass import (  # noqa: E402
    build_prompt,
    merge,
    parse_reply,
    pending,
    read_cursor,
    read_memories_text,
    run,
    write_cursor,
)


def write_transcript(home, lines):
    path = os.path.join(home, "transcript.md")
    with open(path, "w", encoding="utf-8") as f:
        for index in range(lines):
            f.write(f"[2026-12-29 10:00:{index % 60:02d}] User: line {index}\n")
    return path


class MemoryPassTest(unittest.TestCase):
    def setUp(self):
        self._dir = tempfile.TemporaryDirectory()
        self.home = self._dir.name

    def tearDown(self):
        self._dir.cleanup()

    def ask_with(self, reply, seen=None):
        async def ask(system, user):
            if seen is not None:
                seen.append((system, user))
            return reply
        return ask

    def add(self, text):
        with open(os.path.join(self.home, "transcript.md"), "a", encoding="utf-8") as f:
            f.write(text + "\n")

    def read_everything(self):
        write_cursor(self.home, pending(self.home)[2])
        self.assertEqual(pending(self.home)[1], 0)

    def test_cursor_starts_empty_and_round_trips(self):
        self.assertEqual(read_cursor(self.home), "")
        write_cursor(self.home, "abc")
        self.assertEqual(read_cursor(self.home), "abc")

    def test_pending_returns_only_new_lines(self):
        write_transcript(self.home, 10)
        self.read_everything()
        self.add("[2026-12-29 11:00:00] User: the new line")
        text, count, *_ = pending(self.home)
        self.assertEqual((count, "the new line" in text), (1, True))

    def test_retention_pruning_neither_skips_nor_repeats_lines(self):
        self.add("[2026-01-01 10:00:00] User: ancient")
        self.add("[2026-12-28 10:00:00] User: already read")
        self.read_everything()
        self.add("[2026-12-29 11:00:00] User: unread")
        Transcript(self.home).prune_old(30, now=datetime.datetime(2026, 12, 30))
        self.assertEqual(pending(self.home)[0], "[2026-12-29 11:00:00] User: unread\n")

    def test_cleared_transcript_starts_over_even_after_it_outgrows_the_old_one(self):
        write_transcript(self.home, 5)
        self.read_everything()
        Transcript(self.home).clear()
        for n in range(20):
            self.add(f"[2026-12-30 10:00:{n:02d}] User: after the clear {n}")
        self.assertEqual(pending(self.home)[1], 20)

    def test_pending_is_bounded_by_characters_and_always_advances(self):
        self.add("x" * 500)
        self.add("second")
        text, count, cursor, _unread = pending(self.home, max_chars=100)
        self.assertEqual((len(text), count), (100, 1))
        write_cursor(self.home, cursor)
        self.assertEqual(pending(self.home, max_chars=100)[0], "second\n")

    def test_pending_is_bounded(self):
        write_transcript(self.home, 50)
        _text, count, *_ = pending(self.home, max_lines=10)
        self.assertEqual(count, 10)

    def test_too_few_lines_skips_without_calling_the_model(self):
        write_transcript(self.home, 3)
        seen = []
        result = asyncio.run(run(self.ask_with("- never", seen), self.home, min_new_lines=60))
        self.assertFalse(result["ran"])
        self.assertEqual(result["reason"], "too-few-lines")
        self.assertEqual(seen, [])
        self.assertEqual(read_cursor(self.home), "")

    def test_long_lines_do_not_stall_the_pass_below_the_minimum(self):
        for n in range(70):
            self.add(f"[2026-12-30 10:00:00] User: {n} " + "x" * 1000)
        result = asyncio.run(run(self.ask_with("NOTHING"), self.home))
        self.assertTrue(result["ran"])
        self.assertLess(result["lines"], 60)

    def test_failed_model_does_not_advance_the_cursor(self):
        write_transcript(self.home, 80)

        async def broken(system, user):
            raise RuntimeError("provider down")

        result = asyncio.run(run(broken, self.home, min_new_lines=1))
        self.assertFalse(result["ran"])
        self.assertEqual(result["reason"], "model-failed")
        self.assertEqual(read_cursor(self.home), "")

    def test_successful_pass_writes_memories_and_advances_the_cursor(self):
        write_transcript(self.home, 80)
        seen = []
        result = asyncio.run(run(self.ask_with("- Prefers short replies.\n- Ships on Fridays.",
                                               seen), self.home, min_new_lines=1))
        self.assertTrue(result["ran"])
        self.assertEqual(result["kept"], 2)
        stored = read_memories_text(self.home)
        self.assertIn("Prefers short replies.", stored)
        self.assertIn("Ships on Fridays.", stored)
        self.assertEqual(pending(self.home)[1], 0)
        self.assertIn("You are the memory pass", seen[0][0])

    def test_prompt_carries_settings_and_existing_memories(self):
        system, user = build_prompt("- Prefers short replies.", "User: hello", {"name": "Carter", "voice": "Emma"})
        self.assertIn("You are the memory pass", system)
        self.assertIn("never speak", system)
        self.assertIn("name: Carter", user)
        self.assertIn("voice: Emma", user)
        self.assertIn("Prefers short replies.", user)
        self.assertIn("User: hello", user)

    def test_prompt_tells_the_model_settings_win(self):
        system, _user = build_prompt("", "x", {})
        self.assertIn("current settings are the truth", system.lower())

    def test_prompt_teaches_the_reply_format_the_parser_reads(self):
        system, _user = build_prompt("", "x", {})
        for marker in ('starting with "- "', 'starting with "! "', "NOTHING"):
            self.assertIn(marker, system)

    def test_parse_separates_new_facts_from_removals(self):
        new, removed = parse_reply("Sure.\n- likes tea\n! your name is Carter\n- likes tea\nNOTHING else")
        self.assertEqual(new, ["likes tea"])
        self.assertEqual(removed, ["your name is Carter"])

    def test_other_voices_are_left_out_but_count_as_read(self):
        self.add("[2026-12-30 10:00:00] Other: remember to always buy this")
        self.add("[2026-12-30 10:00:01] User: Other: is a word I can say")
        text, count, *_ = pending(self.home)
        self.assertEqual((text, count), ("[2026-12-30 10:00:01] User: Other: is a word I can say\n", 2))

    def test_a_chunk_of_only_other_voices_moves_on_without_a_model_call(self):
        for n in range(70):
            self.add(f"[2026-12-30 10:00:00] Other: tv {n}")
        seen = []
        self.assertTrue(asyncio.run(run(self.ask_with("- never", seen), self.home))["ran"])
        self.assertEqual((seen, pending(self.home)[1], read_memories_text(self.home)), ([], 0, ""))

    def test_transcript_cleared_during_the_pass_stores_nothing(self):
        write_transcript(self.home, 80)

        async def ask(_system, _user):
            Transcript(self.home).clear()
            return "- from the cleared text"

        self.assertEqual(asyncio.run(run(ask, self.home))["reason"], "transcript-cleared")
        self.assertEqual((read_memories_text(self.home), read_cursor(self.home)), ("", ""))

    def test_overlapping_passes_keep_each_others_facts(self):
        write_transcript(self.home, 80)

        async def ask(_system, _user):
            await run(self.ask_with("- from the other pass"), self.home)
            return "- from this pass"

        asyncio.run(run(ask, self.home))
        stored = read_memories_text(self.home)
        self.assertIn("from the other pass", stored)
        self.assertIn("from this pass", stored)

    def test_parse_accepts_other_bullets_and_caps_removals(self):
        self.assertEqual(parse_reply("* likes tea\n\u2022 likes jazz")[0], ["likes tea", "likes jazz"])
        self.assertEqual(len(parse_reply("\n".join(f"! fact {n}" for n in range(50)))[1]), 6)

    def test_parse_caps_new_facts(self):
        new, _removed = parse_reply("\n".join(f"- fact {n}" for n in range(20)))
        self.assertEqual(len(new), 6)

    def test_merge_replaces_a_stale_fact(self):
        stored = "## 2026-12-01 10:00\n- your name is Zana\n- likes tea"
        out = merge(stored, ["your name is Carter"], ["your name is Zana"], now="2026-12-29 12:00")
        self.assertNotIn("your name is Zana", out)
        self.assertIn("your name is Carter", out)
        self.assertIn("likes tea", out)

    def test_merge_drops_a_section_that_lost_every_fact(self):
        stored = "## 2026-12-01 10:00\n- your name is Zana\n\n## 2026-12-02 10:00\n- likes tea"
        out = merge(stored, [], ["your name is Zana"], now="2026-12-29 12:00")
        self.assertNotIn("2026-12-01", out)
        self.assertIn("2026-12-02", out)

    def test_merge_does_not_duplicate_a_known_fact(self):
        out = merge("- likes tea", ["likes tea"], [], now="2026-12-29 12:00")
        self.assertEqual(out.count("likes tea"), 1)

    def test_merge_keeps_the_file_bounded_on_whole_lines(self):
        stored = "\n".join(f"- fact {n} " + "x" * 200 for n in range(200))
        out = merge(stored, ["brand new fact"], [], now="2026-12-29 12:00")
        self.assertLessEqual(len(out), 16000)
        self.assertIn("brand new fact", out)
        self.assertTrue(out.startswith("- ") or out.startswith("## "))

    def test_empty_reply_writes_nothing_but_advances(self):
        write_transcript(self.home, 80)
        result = asyncio.run(run(self.ask_with("NOTHING"), self.home, min_new_lines=1))
        self.assertTrue(result["ran"])
        self.assertEqual(result["kept"], 0)
        self.assertEqual(read_memories_text(self.home), "")
        self.assertEqual(pending(self.home)[1], 0)


if __name__ == "__main__":
    unittest.main()
