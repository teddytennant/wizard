"""Run from the repo root: python3 contrib/test_ci.py (requires PyYAML)."""
import subprocess
import unittest
from pathlib import Path
from unittest.mock import patch

import yaml

import ci


class CI(unittest.TestCase):
    def test_gate(self):
        jobs = yaml.safe_load(Path('.github/workflows/ci.yml').read_text())['jobs']
        for job, name in [('rust', 'Rust checks'), ('suite', 'macOS check'), ('shellcheck', 'Shellcheck scripts')]:
            self.assertEqual(jobs[job]['name'], name)
        self.assertEqual(jobs['rust']['if'], 'always()')
        self.assertEqual(set(jobs['rust']['needs']), set(jobs) - {'rust'})
        self.assertEqual({name for name, job in jobs.items() if job.get('if') == "needs.plan.outputs.lane == 'full'"}, ci.FULL_ONLY)
        shards = jobs['lab']['strategy']['matrix']['shard']
        self.assertTrue(shards)
        self.assertCountEqual(shards, [f'{i + 1}/{len(shards)}' for i in range(len(shards))])
        for name, job in jobs.items():
            self.assertNotIn('continue-on-error', job, name)
            self.assertIn('timeout-minutes', job, name)
        for name, command in [('suite', 'cargo check'), ('suite-test', 'cargo test'), ('windows', 'cargo test')]:
            job = jobs[name]
            self.assertTrue(job['runs-on'].startswith('windows' if name == 'windows' else 'macos'))
            self.assertTrue(any(step.get('run', '').startswith(command) and 'continue-on-error' not in step
                                and 'if' not in step for step in job['steps']), name)

    def test_unexpected_skips_and_failures_block(self):
        needs = {'plan': {'result': 'success', 'outputs': {'lane': 'media'}},
                 'rust-test': {'result': 'skipped'}, 'workflows': {'result': 'success'}}
        self.assertFalse(list(ci.failures(needs)))
        for job, result in [('workflows', 'skipped'), ('rust-test', 'failure'), ('rust-test', 'cancelled')]:
            self.assertTrue(list(ci.failures({**needs, job: {'result': result}})))
        for lane in ('full', ''):
            needs['plan']['outputs']['lane'] = lane
            self.assertTrue(list(ci.failures(needs)))

    @patch('ci.green_push')
    @patch('ci.subprocess.run')
    def test_only_presentation_changes_can_skip(self, run, green):
        base = 'a' * 40
        diff = run.return_value = subprocess.CompletedProcess([], 0, b'README.md\0assets/demo/wizard.webp\0')
        self.assertEqual(ci.lane('pull_request', base), 'media')
        green.assert_not_called()
        green.return_value = False
        self.assertEqual(ci.lane('push', base), 'full')
        green.return_value = True
        self.assertEqual(ci.lane('push', base), 'media')
        self.assertEqual(ci.lane('workflow_dispatch', base), 'full')
        diff.returncode = 128
        self.assertEqual(ci.lane('push', base), 'full')
        diff.returncode = 0
        for path in ('src/lib.rs', 'WIZARD.md', 'CHANGELOG.md', 'docs/SECURITY.md', 'assets/themes/wizard.toml'):
            diff.stdout = f'{path}\0README.md\0'.encode()
            self.assertEqual(ci.lane('pull_request', base), 'full', path)


if __name__ == '__main__':
    unittest.main()
