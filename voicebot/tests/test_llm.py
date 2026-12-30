"""The chat model asks OpenRouter for a bounded reply, so a low balance still covers it (#50)."""
import importlib.util
import json
import os
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))

try:
    from livekit.agents import NOT_GIVEN
except ModuleNotFoundError as exc:
    if exc.name != "livekit":
        raise
    DEPENDENCY_ERROR = str(exc)
else:
    TEST_HOME = tempfile.TemporaryDirectory(prefix="zana-llm-test-")
    spec = importlib.util.spec_from_file_location(
        "_zana_llm_agent", os.path.join(os.path.dirname(os.path.dirname(__file__)), "agent.py"))
    agent_module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = agent_module
    with patch.dict(os.environ, {"VOICEBOT_HOME": TEST_HOME.name}):
        spec.loader.exec_module(agent_module)
    DEPENDENCY_ERROR = None


def tearDownModule():
    if DEPENDENCY_ERROR is None:
        TEST_HOME.cleanup()


@unittest.skipIf(DEPENDENCY_ERROR, f"needs the Voicebot venv: {DEPENDENCY_ERROR}")
class ReplyCapTest(unittest.TestCase):
    def cap(self, base_url, vision=False, env=None):
        with open(os.path.join(TEST_HOME.name, "config.json"), "w") as f:
            json.dump({"llm": {"model": "some/model", "base_url": base_url, "api_key": "k"}}, f)
        with patch.dict(os.environ, env or {}):
            return agent_module.make_llm(vision=vision)._opts.max_completion_tokens

    def test_openrouter_replies_are_capped(self):
        for url in ("https://openrouter.ai/api/v1", "https://OpenRouter.ai/api/v1"):
            self.assertEqual(self.cap(url), agent_module.MAX_REPLY_TOKENS, url)

    def test_other_providers_get_no_cap(self):
        self.assertIs(self.cap("https://api.openai.com/v1"), NOT_GIVEN)

    def test_the_vision_model_follows_its_own_url(self):
        self.assertEqual(self.cap("https://api.openai.com/v1", vision=True,
                                  env={"VISION_BASE_URL": "https://openrouter.ai/api/v1"}),
                         agent_module.MAX_REPLY_TOKENS)
        self.assertIs(self.cap("https://openrouter.ai/api/v1", vision=True,
                               env={"VISION_BASE_URL": "https://api.openai.com/v1"}), NOT_GIVEN)


@unittest.skipIf(DEPENDENCY_ERROR, f"needs the Voicebot venv: {DEPENDENCY_ERROR}")
class ProviderPinningTest(unittest.TestCase):
    def write_llm_config(self, llm_cfg):
        with open(os.path.join(TEST_HOME.name, "config.json"), "w") as f:
            json.dump({"llm": llm_cfg}, f)

    def test_merges_configured_provider_block_and_preserves_reasoning(self):
        self.write_llm_config({
            "model": "anthropic/claude-sonnet-4",
            "base_url": "https://openrouter.ai/api/v1",
            "api_key": "k",
            "extra_body": {
                "reasoning": {"effort": "low", "exclude": True},
                "provider": {
                    "order": ["Anthropic", "Amazon Bedrock", "anthropic"],
                    "allow_fallbacks": False,
                    "sort": "latency",
                },
            },
        })
        extra = agent_module.make_llm()._opts.extra_body
        self.assertEqual(extra["reasoning"], {"effort": "low", "exclude": True})
        self.assertEqual(extra["provider"], {
            "order": ["anthropic", "amazon-bedrock"],
            "allow_fallbacks": False,
            "sort": "latency",
        })

    def test_deepseek_v4_1_flash_defaults_to_single_provider_and_keeps_reasoning(self):
        self.write_llm_config({
            "model": "deepseek/deepseek-v4.1-flash-1214",
            "base_url": "https://openrouter.ai/api/v1",
            "api_key": "k",
            "extra_body": {
                "reasoning": {"enabled": False},
            },
        })
        extra = agent_module.make_llm()._opts.extra_body
        self.assertEqual(extra["reasoning"], {"enabled": False})
        self.assertEqual(extra["provider"], {
            "order": ["together"],
            "allow_fallbacks": True,
            "sort": "throughput",
        })

    def test_explicit_empty_provider_opts_out_of_deepseek_default(self):
        self.write_llm_config({
            "model": "deepseek/deepseek-v4.1-flash-1214",
            "base_url": "https://openrouter.ai/api/v1",
            "api_key": "k",
            "extra_body": {
                "reasoning": {"enabled": False},
                "provider": {},
            },
        })
        extra = agent_module.make_llm()._opts.extra_body
        self.assertEqual(extra, {"reasoning": {"enabled": False}})

    def test_non_openrouter_urls_strip_provider_block(self):
        for url in (
            "https://api.openai.com/v1",
            "http://localhost:1234/v1",
            "https://evil.example/openrouter.ai/v1",
            "http://openrouter.ai/api/v1",
            "https://user:pass@openrouter.ai/api/v1",
        ):
            self.write_llm_config({
                "model": "deepseek/deepseek-v4.1-flash-1214",
                "base_url": url,
                "api_key": "k",
                "extra_body": {
                    "reasoning_effort": "low",
                    "provider": {"order": ["fireworks"], "allow_fallbacks": False},
                },
            })
            extra = agent_module.make_llm()._opts.extra_body
            self.assertEqual(extra, {"reasoning_effort": "low"}, url)

    def test_case_insensitive_provider_pins_lookup_for_vision_and_chat(self):
        self.write_llm_config({
            "model": "  DeepSeek/DeepSeek-V4.1-Flash-1214  ",
            "vision_model": "Google/Gemini-2.5-Flash",
            "base_url": "https://openrouter.ai/api/v1",
            "api_key": "k",
            "extra_body": {"reasoning": {"enabled": False}},
            "provider_pins": {
                "deepseek/deepseek-v4.1-flash-1214": {"order": ["fireworks"], "allow_fallbacks": False},
                "google/gemini-2.5-flash": {"order": ["google-vertex"], "allow_fallbacks": False},
            },
        })
        self.assertEqual(
            agent_module.make_llm(vision=False)._opts.extra_body["provider"],
            {"order": ["fireworks"], "allow_fallbacks": False},
        )
        self.assertEqual(
            agent_module.make_llm(vision=True)._opts.extra_body["provider"],
            {"order": ["google-vertex"], "allow_fallbacks": False},
        )

    def test_distinct_vision_model_does_not_inherit_chat_provider_pin(self):
        self.write_llm_config({
            "model": "deepseek/deepseek-v4.1-flash-1214",
            "vision_model": "google/gemini-2.5-flash",
            "base_url": "https://openrouter.ai/api/v1",
            "api_key": "k",
            "extra_body": {
                "reasoning": {"enabled": False},
                "provider": {"order": ["fireworks"], "allow_fallbacks": False},
            },
            "provider_pins": {
                "google/gemini-2.5-flash": {"order": ["google-vertex"], "allow_fallbacks": False},
            },
        })
        chat_extra = agent_module.make_llm(vision=False)._opts.extra_body
        vision_extra = agent_module.make_llm(vision=True)._opts.extra_body
        self.assertEqual(chat_extra["provider"]["order"], ["fireworks"])
        self.assertEqual(vision_extra["reasoning"], {"enabled": False})
        self.assertEqual(vision_extra["provider"], {"order": ["google-vertex"], "allow_fallbacks": False})

    def test_env_fallback_deepseek_merges_reasoning_and_default_provider(self):
        config_path = os.path.join(TEST_HOME.name, "config.json")
        if os.path.exists(config_path):
            os.remove(config_path)
        env = {
            "LLM_MODEL": "deepseek/deepseek-v4.1-flash-1214",
            "LLM_BASE_URL": "https://openrouter.ai/api/v1",
            "LLM_API_KEY": "k",
        }
        with patch.dict(os.environ, env, clear=False):
            extra = agent_module.make_llm()._opts.extra_body
        self.assertEqual(extra["reasoning"], {"effort": "low", "exclude": True})
        self.assertEqual(extra["provider"]["order"], ["together"])


if __name__ == "__main__":
    unittest.main()
