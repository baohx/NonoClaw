"""Exercise guest GitHub actions without contacting the network."""
import json
import os
import unittest
from pathlib import Path
from unittest.mock import patch

vm = Path(__file__).resolve().parents[2] / "rust/crates/tools/src/vm"
guest = {}
for name in ("git_import", "git_github", "git_proof", "git_action"):
    source = (vm / (name + ".py")).read_text().split("def main():")[0]
    exec(compile(source, str(vm / (name + ".py")), "exec"), guest)

HEAD = "a" * 40
BASE = "b" * 40
REMOTE = "git@github.com:demo/test.git"
PR = dict(number=10, title="A change", user=dict(login="alice"), head=dict(label="demo:dev", sha=HEAD),
          base=dict(ref="main", sha=BASE), draft=False, state="open", body="Details")
ARGS = dict(number=10, confirm=True, sha=HEAD, baseSha=BASE, base="main")


class GithubTest(unittest.TestCase):
    def setUp(self):
        self.view = dict(remote=REMOTE, refs={"refs/remotes/origin/main": BASE}, head=HEAD, branch="dev")
        self.enterContext(patch.dict(os.environ, {"GH_TOKEN": "test_only"}, clear=True))
        self.enterContext(patch.dict(guest, git=lambda *args: REMOTE))
        self.connect = self.enterContext(patch("http.client.HTTPSConnection"))
        self.conn = self.connect.return_value
        self.response = self.conn.getresponse.return_value
        self.response.status = 200

    def run_action(self, op, args, *responses):
        self.response.read.side_effect = map(json.dumps, responses)
        output = guest["github_action"]("github_" + op, args, self.view)
        self.assertNotIn("test_only", str(output))
        return output[1]

    def test_list_detail(self):
        self.assertEqual(self.run_action("list", {}, [PR])["items"][0]["number"], 10)
        self.assertEqual(self.run_action("detail", dict(number=10), PR)["body"], "Details")
        self.connect.assert_called_with("api.github.com", timeout=20)
        self.assertEqual(self.conn.request.call_args.args[:2], ("GET", "/repos/demo/test/pulls/10"))

    def test_create(self):
        args = dict(base="main", title="A change", confirm=True)
        self.run_action("create", args, {"object": {"sha": HEAD}}, PR)
        method, path, payload, _ = self.conn.request.call_args.args
        self.assertEqual((method, path), ("POST", "/repos/demo/test/pulls"))
        self.assertTrue(json.loads(payload)["draft"])
        with self.assertRaises(ValueError):
            self.run_action("create", args, {"object": {"sha": BASE}})
        self.assertEqual(self.conn.request.call_args.args[0], "GET")

    def test_review_and_merge(self):
        self.run_action("review", dict(ARGS, event="COMMENT", body="OK"), PR, {})
        self.assertEqual(json.loads(self.conn.request.call_args.args[2])["commit_id"], HEAD)
        self.run_action("merge", dict(ARGS, method="squash"), PR, {"merged": True})
        method, path, payload, _ = self.conn.request.call_args.args
        self.assertEqual((method, path), ("PUT", "/repos/demo/test/pulls/10/merge"))
        self.assertEqual(json.loads(payload), {"merge_method": "squash", "sha": HEAD})

    def test_stale_or_unconfirmed(self):
        for args in (dict(sha=BASE), dict(baseSha=HEAD), dict(base="release"), dict(confirm=False)):
            with self.assertRaises(ValueError):
                self.run_action("merge", dict(ARGS, method="merge", **args), PR)
        self.assertTrue(all(c.args[0] == "GET" for c in self.conn.request.call_args_list))

    def test_remote_and_redirect(self):
        self.view["remote"] = "https://github.com.attacker.example/demo/test.git"
        with self.assertRaises(ValueError):
            self.run_action("list", {})
        self.connect.assert_not_called()
        self.view["remote"] = REMOTE
        self.response.status = 302
        with self.assertRaisesRegex(ValueError, "HTTP 302"):
            self.run_action("list", {})
        self.connect.assert_called_once()
        self.response.read.assert_not_called()


if __name__ == "__main__":
    unittest.main()
