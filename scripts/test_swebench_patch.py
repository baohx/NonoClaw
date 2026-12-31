"""Run with python3 scripts/test_swebench_patch.py."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from swebench_patch import collect_patch


class PatchTest(unittest.TestCase):
    def test_patch_replays_new_source_without_test_or_runner_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)

            def git(*args, **kwargs):
                return subprocess.run(['git', *args], cwd=repo, text=True,
                                      capture_output=True, check=True, **kwargs).stdout

            git('init', '-q')
            (repo / '.gitignore').write_text('ignored.py\n')
            (repo / 'app.py').write_text('old = True\n')
            (repo / 'tests.py').write_text('original\n')
            git('add', '.')
            git('-c', 'user.name=test', '-c', 'user.email=test@example.com', 'commit', '-qm', 'base')
            (repo / 'app.py').write_text('from helper import answer\n')
            (repo / 'helper.py').write_text('answer = 42\n')
            (repo / 'tests.py').write_text('modified\n')
            (repo / 'new test.py').write_text('test patch\n')
            git('add', 'new test.py')
            for path in ['ignored.py', '.aider.chat.history.md', '_issue_prompt.md',
                         '__pycache__/app.pyc', '.pytest_cache/v/cache/nodeids']:
                (repo / path).parent.mkdir(parents=True, exist_ok=True)
                (repo / path).write_text('artifact\n')

            test_patch = git('diff', 'HEAD', '--', 'tests.py', 'new test.py')
            before = git('status', '--porcelain')
            patch = collect_patch(repo, 'HEAD', test_patch)
            self.assertEqual(before, git('status', '--porcelain'))
            git('reset', '--hard', 'HEAD')
            git('clean', '-fdx')
            git('apply', '--3way', '-', input=patch)
            self.assertEqual(git('diff', '--cached', '--name-only'), 'app.py\nhelper.py\n')
            self.assertEqual((repo / 'helper.py').read_text(), 'answer = 42\n')


if __name__ == '__main__':
    unittest.main()
