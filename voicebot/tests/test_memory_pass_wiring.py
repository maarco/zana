"""The background memory pass must start with a conversation, not at its end.

Standard library only (reads agent.py; run in CI). LiveKit cancels every task still running once the shutdown
callbacks return, so a pass started there dies mid-call, and one awaited there makes quitting wait on the network.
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
    def test_a_conversation_start_kicks_off_the_memory_pass(self):
        body = ast.unparse(entrypoint())
        self.assertIn("agent.remembering = asyncio.create_task(agent.memory_pass())", body)
        self.assertLess(body.index("await session.start("), body.index("agent.memory_pass()"))

    def test_the_memory_pass_is_neither_awaited_nor_left_to_shutdown(self):
        for node in ast.walk(entrypoint()):
            if isinstance(node, ast.Await) or (isinstance(node, ast.Call)
                                               and ast.unparse(node.func) == "ctx.add_shutdown_callback"):
                self.assertNotIn("memory_pass", ast.unparse(node))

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
