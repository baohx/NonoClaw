"""Exercise the built CLI against a local OpenAI-compatible stream without API keys."""

import json
import os
from pathlib import Path
from http.server import BaseHTTPRequestHandler, HTTPServer
import subprocess
import tempfile
import threading
import unittest


BINARY = Path(__file__).resolve().parents[1] / "rust/target/debug/nonoclaw"


class SkillProbe(BaseHTTPRequestHandler):
    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.schemas.append([tool["function"]["name"] for tool in request["tools"]])
        if len(self.server.schemas) == 1:
            delta = {"role": "assistant", "tool_calls": [{
                "index": 0, "id": "call_001", "type": "function",
                "function": {
                    "name": "ToolSearch",
                    "arguments": json.dumps({"query": "select:SkillSearch"}),
                },
            }]}
            reason = "tool_calls"
        else:
            delta = {"role": "assistant", "content": "OK"}
            reason = "stop"

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for fragment, stop in [(delta, None), ({}, reason)]:
            chunk = {
                "id": "test", "model": "gpt-4o", "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": fragment, "finish_reason": stop}],
            }
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
        self.wfile.write(b"data: [DONE]\n\n")


class LeanProfileTest(unittest.TestCase):
    def test_deferred_skill_discovery(self):
        with tempfile.TemporaryDirectory() as project, HTTPServer(("127.0.0.1", 0), SkillProbe) as server:
            server.schemas = []
            home = Path(project) / "home"
            home.mkdir()
            config = {
                "promptProfile": "lean", "autoSelectMcpTopK": 15, "dreamEnabled": False,
                "vm": {"defaultExecution": "host"},
                "models": [{
                    "name": "gpt-4o", "apiKey": "local", "apiFormat": "openai",
                    "baseUrl": f"http://127.0.0.1:{server.server_port}", "default": True,
                }],
            }
            (home / "settings.json").write_text(json.dumps(config))
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                result = subprocess.run(
                    [BINARY, "-p", "--max-turns", "4", "Check project files and git status"],
                    cwd=project, capture_output=True, text=True, timeout=45,
                    env={"PATH": os.environ["PATH"], "HOME": project,
                         "NONOCLAW_HOME": str(home), "NO_PROXY": "127.0.0.1"},
                )
            finally:
                server.shutdown()
            self.assertEqual(result.returncode, 0, result.stderr)
            core = ["ToolSearch", "Read", "Edit", "Bash", "Grep", "Glob"]
            self.assertEqual(server.schemas, [core, core + ["SkillSearch"]])
            self.assertEqual(result.stdout.strip(), "OK")


if __name__ == "__main__":
    unittest.main()
