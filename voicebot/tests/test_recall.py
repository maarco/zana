"""Recall: brings up stored memories and past lines that bear on what is happening now."""
import asyncio
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))

from recall import keywords, read_memories, recall  # noqa: E402


def run(coro):
    return asyncio.run(coro)


class RecallTest(unittest.TestCase):
    def setUp(self):
        self.asked = []

    async def search(self, word):
        return {"release": ["User: ship the release only after the checks pass"]}.get(word, [])

    def ask_with(self, reply):
        async def ask(system, user):
            self.asked.append((system, user))
            return reply
        return ask

    def test_brief_from_memories_and_past_lines(self):
        out = run(recall(self.ask_with("Sure:\n- Releases wait for green checks.\n- Prefers short replies."),
                         "can we cut the release tonight", "- Prefers short replies.", self.search))
        self.assertEqual(out, "- Releases wait for green checks.\n- Prefers short replies.")
        system, user = self.asked[0]
        self.assertIn("You are recall", system)
        self.assertIn("ship the release only after the checks pass", user)
        self.assertIn("Prefers short replies", user)

    def test_nothing_stored_skips_the_model(self):
        self.assertEqual(run(recall(self.ask_with("- x"), "hello there friend", "", self.search)), "")
        self.assertEqual(self.asked, [])

    def test_nothing_relevant_is_empty(self):
        self.assertEqual(run(recall(self.ask_with("NOTHING"), "release", "- a fact", self.search)), "")

    def test_slow_or_failing_model_is_empty(self):
        async def slow(system, user):
            await asyncio.sleep(1)
            return "- late"

        async def broken(system, user):
            raise RuntimeError("down")
        self.assertEqual(run(recall(slow, "release", "- a fact", self.search, timeout=0.05)), "")
        self.assertEqual(run(recall(broken, "release", "- a fact", self.search)), "")

    def test_reads_newest_memories(self):
        with tempfile.TemporaryDirectory() as home:
            self.assertEqual(read_memories(home), "")
            with open(os.path.join(home, "memories.md"), "w") as f:
                f.write("- old\n" + "x" * 50 + "\n- newest")
            self.assertTrue(read_memories(home, limit=10).endswith("- newest"))

    def test_keywords_skip_filler(self):
        self.assertEqual(keywords("yeah could you check the deployment pipeline"), ["deployment", "pipeline", "check"])


if __name__ == "__main__":
    unittest.main()
