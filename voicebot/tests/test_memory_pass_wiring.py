"""The background memory pass must stay wired to conversation end, and must never be awaited by shutdown.

Standard library only (reads agent.py; run in CI). Without this, the pass could be dropped from the entrypoint
and `memories.md` would silently stop growing while recall kept reading an ever-staler file. The second test
guards the opposite mistake: a model call inside the drain would make quitting Zana wait on the network.
"""
import ast
import os
import unittest
from pathlib import Path

AGENT = os.path.join(os.path.dirname(__file__), "..", "agent.py")


def entrypoint():
    tree = ast.parse(Path(AGENT).read_text())
    return next(n for n in ast.walk(tree) if isinstance(n, ast.AsyncFunctionDef) and n.name == "entrypoint")


class MemoryPassWiringTest(unittest.TestCase):
    def test_a_conversation_end_kicks_off_the_memory_pass(self):
        entry = entrypoint()
        body = ast.unparse(entry)
        self.assertIn("start_memory_pass", body, "conversation end must start the background memory pass")
        self.assertIn("ctx.add_shutdown_callback(start_memory_pass)", body)

    def test_the_memory_pass_is_not_awaited(self):
        entry = entrypoint()
        awaited = [n for n in ast.walk(entry)
                   if isinstance(n, ast.Await) and "memory_pass" in ast.unparse(n)]
        self.assertEqual(awaited, [], "shutdown must not wait on the memory pass model call")
        created = [ast.unparse(n) for n in ast.walk(entry)
                   if isinstance(n, ast.Call) and ast.unparse(n.func).endswith("create_task")]
        self.assertIn("asyncio.create_task(agent.memory_pass())", created)

    def test_shutdown_and_close_await_the_same_drain(self):
        body = ast.unparse(entrypoint())
        self.assertIn("shared_once(drain_conversation)", body)
        self.assertIn("add_shutdown_callback(cleanup_conversation)", body)

    def test_the_pass_is_defined_on_the_agent(self):
        tree = ast.parse(Path(AGENT).read_text())
        methods = {n.name for n in ast.walk(tree) if isinstance(n, ast.AsyncFunctionDef)}
        self.assertIn("memory_pass", methods)


if __name__ == "__main__":
    unittest.main()
