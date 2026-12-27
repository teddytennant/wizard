"""Lab-only profiles and editable projections. The event log remains the source of truth."""
import json
import math
import os
import sys

from . import core
from .store import LabError, Run, write


ROOT = ('You are a coding agent in {dir}. Use the shell as you see fit. Complete the task accurately and efficiently. '
        'Report the result and what you checked.')
ENGINEER = ('Own this assignment end to end in {dir}. Work on your isolated copy. Verify the result. '
            'Return a short handoff with changes, checks and unresolved issues.')
REVIEWER = ('Independently check the assignment in {dir}. Inspect the files and run relevant checks. '
            'Do not change the deliverable. Reply PASS on the first line only if satisfied, otherwise FAIL with concrete findings.')


def system(h, head):
    role = head.get('role')
    prompt = REVIEWER if role == 'reviewer' else ENGINEER if role == 'engineer' and h.get('worker') != 'minimal' else ROOT
    if h['system'] != core.DEFAULT['system'] and not role:
        prompt = h['system']
    if h['memory']:
        prompt += ' To edit working memory: lab ctx -h. The original log stays.'
    if h.get('defer_agent') and core.can_delegate(h, head):
        prompt += ' Enable independent workers with lab ctx agent on.'
    if h['adaptive'] and role != 'reviewer':
        prompt += ' Toggle the exact edit tool with lab ctx edit on|off.'
    if h['references']:
        prompt += ' Run lab ctx read NAME for: ' + ', '.join(h['references']) + '.'
    if not role and h.get('goals'):
        prompt += '\nAcceptance requirements (in dependency order):'
        for goal in h['goals']:
            prompt += f"\n{goal['id']}: {goal['task']}"
    if h['rules']:
        prompt += '\n' + h['rules']
    return prompt


def projection(messages, edits):
    """Replace whole assistant/tool pairs, never just half. User and system messages can't be edited."""
    if not edits:
        return messages
    out, step = [], 0
    for message in messages:
        role = message['role']
        if role == 'assistant':
            step += 1
        key = str(step)
        if key not in edits or role not in ('assistant', 'tool'):
            out.append(message)
        elif role == 'assistant' and edits[key]:
            out.append({'role': 'assistant', 'content': [{'type': 'text', 'text': edits[key]}]})
    return out


def estimate(state, edits):
    old = core.canonical(projection(state.messages, state.edits))
    new = core.canonical(projection(state.messages, edits))
    size = state.tokens / max(1, len(old))
    same = len(os.path.commonprefix([old, new]))
    saved, uncached = round((len(old) - len(new)) * size), round((len(new) - same) * size)
    return {'saved': saved, 'uncached': uncached, 'break_even_turns': math.ceil(uncached / saved) if saved > 0 else None}


def command(args):
    if not os.getenv('LAB_RUN'):
        raise LabError('lab ctx runs inside the agent shell')
    run = Run(os.environ['LAB_RUN'])
    h, op, keys = run.harness, args.op, args.keys
    if op == 'read' and len(keys) == 1 and keys[0] in h.get('references', {}):
        print(h['references'][keys[0]])
        return 0
    if op == 'agent' and h.get('defer_agent') and core.can_delegate(h, run.head) and keys in (['on'], ['off']):
        run.leave({'kind': 'delegation', 'on': keys == ['on']})
        return 0
    if op == 'edit' and h.get('adaptive') and run.head.get('role') != 'reviewer' and keys in (['on'], ['off']):
        run.leave({'kind': 'visibility', 'edit': keys == ['on']})
        return 0
    if not h.get('memory') or op in ('edit', 'agent', 'read'):
        raise LabError('not available in this profile or invalid argument')
    # Include earlier edits queued by this same shell (pin 1; drop 1).
    state = core.State(h, run.head, run.log())
    for path in sorted((run.path / 'inbox').glob('*.json')):
        event = json.loads(path.read_text())
        if event['kind'] in ('context', 'pins'):
            state.add(event)
    # The current step still has unanswered calls. Don't let a projection hide them.
    end = state.step - bool(state.pending)
    staged = run.path / 'staged.json'
    draft = json.loads(staged.read_text()) if staged.exists() else {}
    chosen = {}
    for key in keys:
        a, _, b = key.partition(':')
        if not a.isdecimal() or not (b or a).isdecimal() or not 1 <= int(a) <= int(b or a) <= end:
            raise LabError(f'expected completed steps 1..{end}, got {key}')
        chosen.update(dict.fromkeys(map(str, range(int(a), int(b or a) + 1))))
    if op in ('ls', 'export'):
        step, rows = 0, {}
        for msg in state.messages:
            if msg['role'] == 'assistant':
                step += 1
            if msg['role'] in ('assistant', 'tool') and step <= end and (not keys or str(step) in chosen):
                rows.setdefault(str(step), []).append(msg)
        for k, row in rows.items():
            if op == 'ls':
                print(k, len(core.canonical(row)), 'chars', 'pinned' if k in state.pins else '', 'edited' if k in state.edits else '',
                      'staged' if k in draft else '', core.canonical(row)[:100])
        if op == 'export':
            print(core.canonical(rows))
        return 0
    if op in ('pin', 'unpin'):
        run.leave({'kind': 'pins', 'steps': list(chosen), 'pin': op == 'pin'})
        return 0
    if op == 'reset':
        staged.unlink(missing_ok=True)
        return 0
    if op in ('replace', 'drop', 'restore'):
        if not chosen:
            raise LabError('specify one or more steps')
        draft.update(dict.fromkeys(chosen, None if op == 'restore' else ''))
        if op == 'replace':
            draft[next(iter(chosen))] = sys.stdin.read().strip()
    if op == 'import':
        try:
            changes = json.load(sys.stdin)
        except ValueError as error:
            raise LabError(str(error)) from None
        valid = set(map(str, range(1, end + 1)))
        if not isinstance(changes, dict) or any(k not in valid or v is not None and not isinstance(v, str) for k, v in changes.items()):
            raise LabError('expected {completed step: summary, empty string to drop, null to restore}')
        draft.update(changes)
    if state.pins.intersection(draft):
        raise LabError('unpin first')
    edits = {k: v for k, v in {**state.edits, **draft}.items() if v is not None}
    stats = estimate(state, edits)
    print(core.canonical(stats))
    if op == 'preview' or args.stage or args.horizon is not None and (not stats['break_even_turns'] or stats['break_even_turns'] > args.horizon):
        write(staged, core.canonical(draft))
        print('staged; lab ctx apply to commit')
    else:
        run.leave({'kind': 'context', 'changes': draft, **stats})
        staged.unlink(missing_ok=True)
    return 0
