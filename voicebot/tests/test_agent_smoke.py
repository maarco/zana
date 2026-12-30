"""Test mode keeps Voicebot construction free of background model warmup."""
import asyncio
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))

try:
    import agent as agent_module
    from agent import Voicebot
except ModuleNotFoundError as exc:
    if exc.name != "livekit":
        raise
    DEPENDENCY_ERROR = str(exc)
else:
    DEPENDENCY_ERROR = None


@unittest.skipIf(DEPENDENCY_ERROR is not None, f"Voicebot dependencies unavailable: {DEPENDENCY_ERROR}")
class AgentSmokeTest(unittest.TestCase):
    def test_test_mode_does_not_start_voiceprint_warmup(self):
        with patch.dict(os.environ, {"VOICEBOT_TEST_MODE": "1"}), \
                patch("threading.Thread.start") as start:
            Voicebot({"fillers": {"on": False}}, lambda _attributes: None)

        start.assert_not_called()

    def test_auto_screenshot_stays_off_when_the_config_key_is_missing(self):
        with patch.dict(os.environ, {"VOICEBOT_TEST_MODE": "1"}), \
                patch("threading.Thread.start"):
            agent = Voicebot({"fillers": {"on": False}}, lambda _attributes: None)

        self.assertFalse(agent.auto_screenshot)

    def test_timed_out_screenshot_capture_removes_the_file_it_writes_late(self):
        conv_id = "0123456789abcdef0123456789abcdef"
        with patch.dict(os.environ, {"VOICEBOT_TEST_MODE": "1"}), \
                patch("threading.Thread.start"):
            agent = Voicebot({"fillers": {"on": False}}, lambda _attributes: None)
        agent.auto_screenshot = True
        agent.conversation_id = conv_id
        written: list[Path] = []

        with tempfile.TemporaryDirectory() as home:
            shot = Path(home) / f"screen-{conv_id}-1.jpg"

            async def slow_capture(method, payload=""):
                await asyncio.sleep(0.2)  # the app answers after this turn has stopped waiting
                shot.write_bytes(b"jpeg")
                written.append(shot)
                return json.dumps({"path": str(shot)})

            async def scenario():
                with patch.object(agent_module, "HOME", home), \
                        patch.object(agent_module, "zana", slow_capture), \
                        patch.object(agent_module, "SCREENSHOT_WAIT_SECONDS", 0.05), \
                        patch.object(agent_module, "debug"):
                    result = await agent.capture_turn_screenshot()
                    await asyncio.sleep(0.5)
                    return result

            self.assertEqual(asyncio.run(scenario()), (None, None))
            self.assertEqual(written, [shot])
            self.assertFalse(shot.exists())
