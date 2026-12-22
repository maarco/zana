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

    def test_silent_period_produces_no_tts_and_suppresses_tool_speech(self):
        bot = self.bot(muted=False)
        bot.fillers_on = True
        bot.filler_phrases = ["Hmm"]
        bot.last_opener = ""

        # 1. Lone period / punctuation-only streams never invoke TTS and produce zero audio frames.
        for silent_chunks in ([".",], [" . "], [".", " ", "."], ["<|DSML|function_calls></|DSML|function_calls>"]):
            async def words(chunks=silent_chunks):
                for c in chunks:
                    yield c

            tts_calls = []

            async def fake_tts(_agent, text_stream, _settings):
                tts_calls.append([c async for c in text_stream])
                yield "frame"

            with patch.object(Agent.default, "tts_node", fake_tts):
                frames = asyncio.run(self._collect(bot.tts_node(words(), None)))
            self.assertEqual(frames, [], silent_chunks)
            self.assertEqual(tts_calls, [], silent_chunks)

        # 2. Real speech still streams through to TTS normally.
        async def real_words():
            yield "Done."

        async def ok_tts(_agent, text_stream, _settings):
            chunks = [c async for c in text_stream]
            yield "".join(chunks)

        with patch.object(Agent.default, "tts_node", ok_tts):
            frames = asyncio.run(self._collect(bot.tts_node(real_words(), None)))
        self.assertEqual(frames, ["Done."])

        # 3. Both native tool calls and DSML text tool calls with say="." emit zero spoken text from llm_node.
        async def fake_native_llm(_agent, _ctx, _tools, _settings):
            yield llm.ChatChunk(id="c1", delta=llm.ChoiceDelta(role="assistant", tool_calls=[
                llm.FunctionToolCall(name="inspect_ui", call_id="call1",
                                     arguments='{"say": ".", "app": "Finder"}'),
            ]))

        async def fake_dsml_llm(_agent, _ctx, _tools, _settings):
            yield llm.ChatChunk(id="c2", delta=llm.ChoiceDelta(
                role="assistant",
                content=(
                    '<|DSML|function_calls><|DSML|invoke name="draw_on_screen">'
                    '<|DSML|parameter name="shape" string="true">circle</|DSML|parameter>'
                    '<|DSML|parameter name="x" string="false">500</|DSML|parameter>'
                    '<|DSML|parameter name="say" string="true">.</|DSML|parameter>'
                    '</|DSML|invoke></|DSML|function_calls>'
                ),
            ))

        ctx = llm.ChatContext.empty()
        ctx.add_message(role="user", content="test")
        with patch.object(Agent.default, "llm_node", fake_native_llm):
            out = asyncio.run(self._collect(bot.llm_node(ctx, [], None)))
        self.assertFalse(any(isinstance(x, str) for x in out))
        self.assertEqual(out[0].delta.tool_calls[0].arguments, '{"app": "Finder"}')

        with patch.object(Agent.default, "llm_node", fake_dsml_llm):
            out = asyncio.run(self._collect(bot.llm_node(ctx, [], None)))
        self.assertFalse(any(isinstance(x, str) for x in out))
        self.assertEqual(len(out), 1)
        self.assertEqual(out[0].delta.tool_calls[0].name, "draw_on_screen")
        self.assertEqual(out[0].delta.tool_calls[0].arguments, '{"shape": "circle", "x": 500}')

    @staticmethod
    async def _collect(agen):
        return [item async for item in agen]


if __name__ == "__main__":
    unittest.main()
