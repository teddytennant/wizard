"""Choose the CI lane and check the results GitHub reports to the final job."""
import json
import os
import re
import subprocess
import sys

# Only these jobs may skip, and only when the planner explicitly chose media.
FULL_ONLY = {
    'rust-lint', 'rust-test', 'rust-release', 'rust-looks', 'lab', 'suite',
    'suite-test', 'windows', 'windows-lint', 'coverage', 'install-script', 'flake',
}


def green_push(base):
    # Nightly accepts a green push to main. Never let a README edit turn an
    # untested tree (e.g. the push it just cancelled) into a release candidate.
    url = (f"repos/{os.environ['GITHUB_REPOSITORY']}/actions/workflows/ci.yml/runs"
           f"?branch=main&event=push&head_sha={base}&per_page=1")
    result = subprocess.run(['gh', 'api', url, '--jq', '.workflow_runs[0].conclusion'],
                            capture_output=True, text=True)
    return result.returncode == 0 and result.stdout.strip() == 'success'


def lane(event, base):
    if event not in ('push', 'pull_request') or not re.fullmatch('[0-9a-f]{40}', base):
        return 'full'
    # HEAD is the synthetic merge on PRs. A shallow checkout may not have the
    # previous push (multiple commits or a force push). In doubt, run it all.
    diff = subprocess.run(['git', 'diff', '--no-renames', '--name-only', '-z', base, 'HEAD', '--'],
                          capture_output=True)
    if diff.returncode or not diff.stdout:
        return 'full'
    # Other Markdown, including WIZARD.md, CHANGELOG.md and files in docs/,
    # is embedded in the binaries or read by tests.
    media = rb'README\.md|assets/(?:demo/)?[^/]+\.(?:svg|png|webp|mp4)'
    if not all(re.fullmatch(media, path) for path in diff.stdout.rstrip(b'\0').split(b'\0')):
        return 'full'
    if event == 'push' and not green_push(base):
        return 'full'
    return 'media'


def failures(needs):
    selected = needs['plan']['outputs'].get('lane')
    if selected not in ('media', 'full'):
        yield 'plan did not select a lane'
    for name, job in needs.items():
        result = job['result']
        if result == 'skipped' and selected == 'media' and name in FULL_ONLY:
            continue
        if result != 'success':
            yield f'{name}: {result}'


if __name__ == '__main__':
    if sys.argv[1:] == ['plan']:
        selected = lane(os.environ['GITHUB_EVENT_NAME'], os.environ['BASE'])
        print(f'CI: {selected}')
        with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
            print(f'lane={selected}', file=output)
    elif sys.argv[1:] == ['gate']:
        needs = json.loads(os.environ['RESULTS'])
        errors = list(failures(needs))
        for error in errors:
            print(f'::error::{error}')
        with open(os.environ['GITHUB_STEP_SUMMARY'], 'a') as report:
            print('### CI:', needs['plan']['outputs'].get('lane', 'unknown'), file=report)
            for error in errors:
                print(f'- {error}', file=report)
            for result in ('success', 'skipped'):
                jobs = [name for name, job in needs.items() if job['result'] == result]
                if jobs:
                    print(f'\n{result} ({len(jobs)}): {", ".join(jobs)}', file=report)
        sys.exit(bool(errors))
    else:
        sys.exit('usage: ci.py plan|gate')
