"""User-supplied acceptance checks. A bench's hidden grader never enters this path."""
import json

from . import core
from .store import LabError, Run


def validate(h):
    if h['review'] not in ('off', 'conditional', 'always') or h['repairs'] < 0:
        raise core.BadHarness('expected off, conditional or always and nonnegative repairs')
    known = set()
    for goal in h['goals']:
        if not isinstance(goal, dict) or set(goal) - {'id', 'task', 'after', 'check'} or not all(
                isinstance(goal.get(k), str) and goal[k].strip() for k in ('id', 'task', 'check')):
            raise core.BadHarness('each goal needs id, task, check and optionally after')
        deps = goal.get('after', [])
        if goal['id'] in known or not isinstance(deps, list) or not all(isinstance(dep, str) and dep in known for dep in deps):
            raise core.BadHarness('goal ids must be unique and dependencies must precede them')
        known.add(goal['id'])


def active(driver):
    h = driver.run.harness
    return not driver.run.head.get('role') and (h.get('goals') or h.get('review', 'off') != 'off')


def check_worker(driver):
    """A child check should not add its test artifacts to the patch."""
    from .run import Driver, fork
    snapshot = fork(driver.run, assignment='Worker check', role='gate', depth=driver.run.head['depth'], check='')
    with Driver(snapshot, driver.source, team=driver.team) as gate:
        revision = driver.run.head['final']['tree']
        if snapshot.head['start']['tree'] != revision:
            raise LabError('worker workspace changed before the check')
        passed = driver.check(driver.run.head['check'], box=gate.box, revision=revision)
        gate.ended('done' if passed else 'failed')


def assess(driver, check):
    """Check dependencies in order. Failure blocks dependents but not independent checks."""
    h, files = driver.run.harness, driver.files
    if not files:
        return 'No snapshot available for verification'
    revision = files.save()['tree']
    failures, passed = [], set()
    if h['goals'] or check:
        # Running tests can create caches, binaries and fixtures. Test a copy of the
        # candidate and keep those side effects out of the next review or repair.
        from .run import Driver, fork
        if not driver.run.head['private']:
            return 'Isolated acceptance checks require private mounts'
        snapshot = fork(driver.run, assignment='Acceptance checks', role='gate', depth=1, check='')
        with Driver(snapshot, driver.source, team=driver.team) as gate:
            if snapshot.head['start']['tree'] != revision:
                return 'The workspace changed before acceptance checks'
            for goal in h['goals']:
                key = goal['id']
                if not set(goal.get('after', ())) <= passed:
                    driver.add({'kind': 'blocked', 'goal': key, 'revision': revision})
                elif driver.check(goal['check'], goal=key, box=gate.box, revision=revision):
                    passed.add(key)
                else:
                    if driver.stop.is_set():
                        raise KeyboardInterrupt
                    failures.append(f"{key} failed: {driver.log[-1]['text'][-1000:]}")
            if check and not driver.check(check, box=gate.box, revision=revision):
                if driver.stop.is_set():
                    raise KeyboardInterrupt
                failures.append('Required check failed: ' + driver.log[-1]['text'][-1000:])
            gate.ended('failed' if failures else 'done')
    if files.save()['tree'] != revision:
        failures.append('The workspace changed during acceptance checks. Recheck the result.')
    if failures:
        return '\n'.join(failures)
    if h['review'] == 'off':
        return ''
    initial = next(e['snap']['tree'] for e in driver.log if e['kind'] == 'sample')
    changed = sorted(files.diff(initial, revision))
    if h['review'] == 'conditional' and not h['goals'] and (not changed or check and len(changed) <= 2):
        return ''
    # No prior model messages, and no editorial summary from the implementer.
    task = 'Verify this workspace against these requirements: ' + core.canonical({
        'requests': [e['text'] for e in driver.log if e['kind'] == 'user'],
        'goals': [g['task'] for g in h['goals']], 'changes': changed[:80]})
    try:
        result = driver.team.command(driver, {'task': task, 'role': 'reviewer'})
    except LabError as error:
        return f'Review unavailable: {error}'
    inspected = any(e['kind'] == 'result' and e['exit'] == 0 for e in Run(result['id']).log())
    ok = (inspected and result['status'] == 'done' and result['answer'].strip().split('\n')[0] == 'PASS'
          and files.save()['tree'] == revision)
    driver.add({'kind': 'review', 'agent': result['id'], 'revision': revision, 'passed': ok})
    if not inspected and result['status'] == 'done':
        return 'Independent reviewer did not inspect the workspace'
    return '' if ok else 'Independent review failed: ' + (result['answer'] or result['status'])


def tree(args):
    def visit(run, depth):
        log = run.log()
        row = {k: v for k, v in run.info(log).items() if k in ('id', 'status', 'passed', 'own_usd', 'steps')}
        row.update(depth=depth, role=run.head.get('role', 'root'), revision=run.head.get('final', {}).get('tree'))
        row['goals'] = {g['id']: 'pending' for g in run.harness.get('goals', [])} if not run.head.get('role') else {}
        for event in log:
            if event['kind'] == 'user':
                row['goals'] = dict.fromkeys(row['goals'], 'pending')
            if 'goal' in event:
                row['goals'][event['goal']] = 'blocked' if event['kind'] == 'blocked' else 'passed' if event['exit'] == 0 else 'failed'
        if args.json:
            print(json.dumps(row))
        else:
            print(f"{'  '*depth}{run.id} {row['role']} {row['status']} ${row['own_usd']:.4f}", *(f'{k}:{v}' for k,v in row['goals'].items()))
        for event in log:
            if event['kind'] == 'assignment':
                child = Run(event['agent'])
                if child.head.get('parent') == run.id:
                    visit(child, depth + 1)
    visit(Run(args.id), 0)
    return 0
