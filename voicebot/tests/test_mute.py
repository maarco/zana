"""Mute (#78): speech is dropped while the model keeps working, and the model is told it is muted."""
import asyncio
import importlib.util
import os
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))

try:
    from livekit.agents import Agent, llm
except ModuleNotFoundError as exc:
    if exc.name != "livekit":
        raise
    DEPENDENCY_ERROR = str(exc)
else:
    TEST_HOME = tempfile.TemporaryDirectory(prefix="zana-mute-test-")
    spec = importlib.util.spec_from_file_location(
        "_zana_mute_agent", os.path.join(os.path.dirname(os.path.dirname(__file__)), "agent.py"))
    agent_module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = agent_module
    with patch.dict(os.environ, {"VOICEBOT_HOME": TEST_HOME.name}):
        spec.loader.exec_module(agent_module)
    DEPENDENCY_ERROR = None


def tearDownModule():
    if DEPENDENCY_ERROR is None:
        TEST_HOME.cleanup()


@unittest.skipIf(DEPENDENCY_ERROR is not None, f"Voicebot dependencies unavailable: {DEPENDENCY_ERROR}")
class MuteTest(unittest.TestCase):
    def bot(self, muted):
        bot = agent_module.Voicebot.__new__(agent_module.Voicebot)
        Agent.__init__(bot, instructions="test")
        bot.muted = muted
        return bot

    def test_muted_speech_is_dropped_and_remembered(self):
        bot = self.bot(muted=True)

        async def words():
            yield "Checking the logs now."

        async def spoken():
            return [frame async for frame in bot.tts_node(words(), None)]
        self.assertEqual(asyncio.run(spoken()), [])
        self.assertTrue(bot.spoke_muted)

    def test_sleep_clears_mute(self):
        bot = self.bot(muted=True)
        bot.wake_word, bot.publish = "Carter", lambda *a, **k: None
        with patch.object(agent_module.TRANSCRIPT, "mark_read"):
            bot.go_to_sleep()
        self.assertFalse(bot.muted)

    def test_told_only_after_trying_to_talk_while_muted(self):
        seen = []

        async def fake_llm_node(agent, chat_ctx, tools, model_settings):
            seen.append([item.text_content for item in chat_ctx.items if item.type == "message"])
            return
            yield

        async def step(bot):
            ctx = llm.ChatContext.empty()
            ctx.add_message(role="user", content="fix the build")
            with patch.object(Agent.default, "llm_node", fake_llm_node):
                async for _ in bot.llm_node(ctx, [], None):
                    pass
            return ctx

        muted = self.bot(muted=True)
        asyncio.run(step(muted))
        self.assertEqual(seen[0], ["fix the build"])  # quiet work: no note every step
        muted.spoke_muted = True
        original = asyncio.run(step(muted))
        self.assertIn("unmute()", seen[1][-1])
        self.assertEqual(len(original.items), 1)  # the conversation itself is untouched
        asyncio.run(step(muted))
        self.assertEqual(seen[2], ["fix the build"])  # told once per attempt, not again
        asyncio.run(step(self.bot(muted=False)))
        self.assertEqual(seen[3], ["fix the build"])


if __name__ == "__main__":
    unittest.main()
