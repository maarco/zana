"""Every module the bundled Voicebot code imports must ship in the app bundle, or Voicebot dies at launch.

Standard library only. CI runs from the repo, where a module missing from the bundle still imports fine.
"""
import ast
import json
import unittest
from pathlib import Path

VOICEBOT = Path(__file__).resolve().parents[1]
CONFIG = VOICEBOT.parent / "src-tauri" / "tauri.conf.json"


class BundleFilesTest(unittest.TestCase):
    def test_every_imported_module_is_bundled(self):
        resources = json.loads(CONFIG.read_text(encoding="utf-8"))["bundle"]["resources"]
        bundled = {Path(source).name for source in resources if source.startswith("../voicebot/")}
        self.assertIn("agent.py", bundled)
        missing = set()
        for name in (name for name in bundled if name.endswith(".py")):
            for node in ast.walk(ast.parse((VOICEBOT / name).read_text(encoding="utf-8"))):
                if isinstance(node, ast.Import):
                    modules = [alias.name for alias in node.names]
                elif isinstance(node, ast.ImportFrom):
                    modules = [node.module or ""]
                else:
                    continue
                missing |= {f"{name} imports {module}.py" for module in modules
                            if (VOICEBOT / f"{module}.py").exists() and f"{module}.py" not in bundled}
        self.assertEqual(missing, set())


if __name__ == "__main__":
    unittest.main()
