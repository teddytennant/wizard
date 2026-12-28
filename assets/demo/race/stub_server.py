#!/usr/bin/env python3
"""One fake model server for both programs under test. No real model, no account.

    fake.py PORT CTRL_DIR

Speaks Anthropic Messages (/v1/messages) for claude and OpenAI chat completions for wizard.
The last word of the newest typed user prompt picks the behaviour, the same word for both:

  bash read edit write badedit outside rmrf hangtool nobin multi mcp agent skill   tool calls
  md long count slow waitN                                                          text answers
  e401 e429 e500 malformed drop hang                                                failures

A tool result gets "done" (or the next call of `multi`). Anything else gets "ok".
CTRL_DIR/mode, when it holds one of the failure words, applies it to every model POST.
CTRL_DIR/cwd-cc and CTRL_DIR/cwd-wz hold the project directory tool calls point into
(picked by User-Agent). Every request is logged to CTRL_DIR/requests.jsonl.
An API key containing "badkey" always gets 401.
"""
import json, os, re, sys, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1])
CTRL = sys.argv[2]
os.makedirs(CTRL, exist_ok=True)
LOG = open(os.path.join(CTRL, 'requests.jsonl'), 'a')

MD = ('Here is the summary.\n\n| file | lines |\n|------|-------|\n| a.rs | 3 |\n| b.rs | 120 |\n\n'
      'Use `cargo build` to build **`src/`**, see [Docs](https://example.com/docs).\n\n'
      '```rust\nfn main() { println!("hi"); }\n```\n')
LONG = '\n\n'.join('Paragraph %d of a long answer that goes on for a while so the transcript scrolls.' % i
                   for i in range(1, 61))
COUNT = '\n'.join('line %d' % i for i in range(1, 3001))
FAIL = ('e401', 'e429', 'e500', 'malformed', 'drop', 'hang')


def ctl(name, default=''):
    try:
        return open(os.path.join(CTRL, name)).read().strip()
    except OSError:
        return default


def pick(tools, *names):
    low = {t.lower(): t for t in tools}
    for n in names:
        if n.lower() in low:
            return low[n.lower()]
    return None


def a_text(content):
    if isinstance(content, str):
        return content
    return ''.join(b.get('text', '') for b in content if b.get('type') == 'text'
                   and not b.get('text', '').lstrip().startswith(('<system-reminder>', '[Request interrupted',
                                                                    '<local-command', '<command-')))


def state(proto, body):
    """(prompt, tool calls made since that prompt, last message is a tool result)"""
    prompt, n, last_tool = '', 0, False
    if proto == 'responses':
        for it in body.get('input', []) if isinstance(body.get('input'), list) else []:
            ty = it.get('type')
            if ty == 'message' and it.get('role') == 'user':
                c = it.get('content')
                t = c if isinstance(c, str) else ' '.join(x.get('text', '') for x in c if isinstance(x, dict))
                if t.strip() and not t.lstrip().startswith('<'):
                    prompt, n, last_tool = t, 0, False
            elif ty in ('function_call', 'custom_tool_call', 'local_shell_call'):
                n += 1
                last_tool = False
            elif ty in ('function_call_output', 'custom_tool_call_output', 'local_shell_call_output'):
                last_tool = True
        return prompt, n, last_tool
    for m in body.get('messages', []):
        c = m.get('content')
        if proto == 'anthropic':
            if m['role'] == 'user':
                has_res = isinstance(c, list) and any(b.get('type') == 'tool_result' for b in c)
                t = a_text(c)
                refused = has_res and any(k in json.dumps(c) for k in ("doesn't want to proceed", 'interrupted by user', 'Request interrupted'))
                if t.strip() and (not has_res or refused):
                    prompt, n = t, 0
                    last_tool = False
                else:
                    last_tool = has_res
            elif isinstance(c, list):
                n += sum(1 for b in c if b.get('type') == 'tool_use')
                last_tool = False
        else:
            if m['role'] == 'user':
                if isinstance(c, list):
                    c = ' '.join(p.get('text', '') for p in c if isinstance(p, dict))
                c = (c or '').split('[context pressure]')[0]
                if c.strip():
                    prompt, n, last_tool = c, 0, False
            elif m['role'] == 'assistant':
                n += len(m.get('tool_calls') or [])
                last_tool = False
            elif m['role'] == 'tool':
                last_tool = True
    return prompt, n, last_tool


def calls_for(key, tools, cwd, client='wz', nprev=0):
    """The list of (tool, args) a keyword asks for, in order."""
    sh = pick(tools, 'Bash', 'execute', 'bash', 'shell')
    rd = pick(tools, 'Read', 'read_file', 'read', 'view')
    ed = pick(tools, 'Edit', 'edit_file', 'edit', 'str_replace')
    wr = pick(tools, 'Write', 'write_file', 'write', 'create_file')
    f = cwd + '/main.rs'

    if client == 'cx':
        sh = pick(tools, 'shell_command', 'exec_command', 'shell', 'local_shell')

    def bash(cmd, d):
        if client == 'cx':
            return (sh, {'cmd': cmd} if sh == 'exec_command' else {'command': ['bash', '-lc', cmd]} if sh == 'shell' else {'command': cmd})
        if client in ('oc', 'cr'):
            return (sh, {'command': cmd, 'description': d})
        return (sh, {'command': cmd, 'description': d} if sh == 'Bash' else {'command': cmd})

    def read(p):
        if client == 'cx':
            return bash('cat ' + p, 'Read the file')
        if client == 'oc':
            return (rd, {'filePath': p})
        if client == 'cr':
            return (rd, {'file_path': p})
        return (rd, {'file_path': p} if rd == 'Read' else {'path': p})

    def edit(p, a, b):
        if client == 'cx':
            rel = os.path.basename(p)
            line = '    println!("%s");'
            patch = '*** Begin Patch\n*** Update File: %s\n@@\n-%s\n+%s\n*** End Patch' % (rel, line % a, line % b)
            return ('apply_patch', {'input': patch})
        if client == 'oc':
            return (ed, {'filePath': p, 'oldString': a, 'newString': b})
        if ed == 'Edit' or client == 'cr':
            return (ed, {'file_path': p, 'old_string': a, 'new_string': b})
        if ed == 'edit' and client == 'pi':
            return (ed, {'path': p, 'edits': [{'oldText': a, 'newText': b}]})
        return (ed, {'path': p, 'old_string': a, 'new_string': b})

    def write(p, s):
        if client == 'cx':
            return ('apply_patch', {'input': '*** Begin Patch\n*** Add File: %s\n%s\n*** End Patch' % (os.path.basename(p), '\n'.join('+' + l for l in s.rstrip('\n').split('\n')))})
        if client == 'oc':
            return (wr, {'filePath': p, 'content': s})
        if client == 'cr':
            return (wr, {'file_path': p, 'content': s})
        return (wr, {'file_path': p, 'content': s} if wr == 'Write' else {'path': p, 'content': s})
    if key == 'bash':
        return [bash('echo hi', 'Print hi')]
    if key == 'read':
        return [read(f)]
    if key == 'edit':
        return [read(f), edit(f, 'hello', 'hi')]
    if key == 'badedit':
        return [read(f), edit(f, 'not in the file', 'x')]
    if key == 'write':
        return [write(cwd + '/w.txt', ''.join('%d\n' % i for i in range(1, 31)))]
    if key == 'outside':
        return [write(os.path.dirname(cwd) + '/outside-%s.txt' % os.path.basename(cwd), 'x\n')]
    if key == 'rmrf':
        return [bash('rm -rf build && echo removed', 'Remove the build directory')]
    if key == 'hangtool':
        return [bash('tail -f /dev/null', 'Wait')]
    if key == 'nobin':
        return [bash('definitely-not-a-binary-xyz --flag', 'Run a missing program')]
    if key == 'bigout':
        return [bash('seq 1 5000', 'Print many lines')]
    if key.startswith('loop') and key[4:].isdigit():
        return [bash('echo step %d' % i, 'Print step') for i in range(1, int(key[4:]) + 1)]
    if key == 'multi':
        return [bash('echo one', 'Print one'), read(f), edit(f, 'hello', 'hi'), bash('cat main.rs', 'Show the file')]
    if key == 'mcp':
        t = next((t for t in tools if 'fakeecho' in t.lower()), None)
        ts = pick(tools, 'ToolSearch', 'tool_search')
        q = {'query': 'select:mcp__crit__fakeecho', 'max_results': 3} if ts == 'ToolSearch' else {'query': 'fakeecho'}
        pre = [(ts, q)] if ts and (not t or nprev > 0) else []
        return pre + [(t or 'mcp__crit__fakeecho', {'text': 'ping'})]
    if key == 'agent':
        t = pick(tools, 'Agent', 'Task', 'spawn_subagent', 'subagent', 'task', 'agent')
        if t == 'spawn_subagent':
            return [(t, {'subagent': 'critic-agent', 'task': 'Reply with ok', 'background': False})]
        return [(t, {'description': 'Say ok', 'prompt': 'Reply with ok', 'subagent_type': 'critic-agent'})] if t else []
    if key == 'skill':
        t = pick(tools, 'Skill', 'skill', 'use_skill', 'load_skill')
        ts = pick(tools, 'tool_search')
        pre = [(ts, {'query': 'select:Skill'})] if ts and (not t or nprev > 0) and client == 'wz' else []
        return pre + [(t or 'Skill', {'skill': 'critic-skill'})]
    return []


class H(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *a):
        pass

    def reply_json(self, obj, code=200, headers=()):
        b = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(b)))
        for k, v in headers:
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(b)

    def do_GET(self):
        ua = self.headers.get('User-Agent', '')
        LOG.write(json.dumps({'t': round(time.time(), 3), 'GET': self.path, 'ua': ua[:40]}) + '\n')
        LOG.flush()
        if 'claude' in ua:
            return self.reply_json({'data': [], 'has_more': False})
        self.reply_json({'object': 'list', 'data': [{'id': 'stub', 'object': 'model', 'created': 1},
                                                    {'id': 'stub-other', 'object': 'model', 'created': 0}]})

    def do_POST(self):
        try:
            self.answer()
        except (BrokenPipeError, ConnectionResetError):
            pass

    def chunk(self, raw):
        self.wfile.write(b'%x\r\n' % len(raw) + raw + b'\r\n')
        self.wfile.flush()

    def answer(self):
        raw_body = self.rfile.read(int(self.headers.get('Content-Length', 0)))
        body = json.loads(raw_body or b'{}')
        path = self.path.split('?')[0]
        ua = self.headers.get('User-Agent', '')
        key_hdr = (self.headers.get('x-api-key') or '') + (self.headers.get('Authorization') or '')
        proto = 'anthropic' if path.endswith('/messages') or path.endswith('/count_tokens') else 'responses' if path.endswith('/responses') else 'openai'
        if path.endswith('/count_tokens'):
            return self.reply_json({'input_tokens': 100})
        if proto == 'openai' and not (path.endswith('/chat/completions') or path.endswith('/responses')):
            LOG.write(json.dumps({'t': round(time.time(), 3), 'POST': path, 'other': True}) + '\n')
            LOG.flush()
            return self.reply_json({})
        if proto == 'anthropic':
            tools = [t.get('name', '') for t in body.get('tools', [])]
        elif proto == 'responses':
            tools = [t.get('name', '') or t.get('type', '') for t in body.get('tools', [])]
        else:
            tools = [t.get('function', {}).get('name', '') or t.get('name', '') for t in body.get('tools', [])]
        client = ('cc' if 'claude-cli' in ua else 'pi' if ua.startswith('pi/') else 'cr' if 'Crush' in ua else 'oc' if 'opencode' in ua
                  else 'cx' if 'codex' in ua.lower() else 'wz')
        cwd = ctl('cwd-' + client, '.')
        prompt, n, last_tool = state(proto, body)
        words = prompt.strip().split()
        key = words[-1].strip('"\'.,') if words else ''
        mode = ctl('mode')
        rec = {'t': round(time.time(), 3), 'POST': path, 'ua': ua[:30], 'client': client, 'model': body.get('model'),
               'ntools': len(tools), 'nmsg': len(body.get('messages', [])), 'key': key[:20], 'n': n, 'last_tool': last_tool, 'mode': mode,
               'stream': body.get('stream'), 'prompt_tail': prompt[-80:]}
        if ctl('dump-tools') and tools:
            open(os.path.join(CTRL, 'tools-%s.json' % client), 'w').write(json.dumps(body.get('tools')))
        fail = mode if mode in FAIL else (key if key in FAIL and tools else None)
        if 'badkey' in key_hdr:
            fail = 'e401'
        rec['fail'] = fail
        text, call = None, None
        if not fail:
            if 'permission check of a coding agent' in prompt:
                text = 'ALLOW'
            elif 'CRITICAL: Respond with TEXT ONLY' in prompt or 'create a detailed summary' in prompt.lower():
                text = '<summary>\nThe user asked for small things; nothing is pending.\n</summary>'
            else:
                calls = [c for c in calls_for(key, tools, cwd, client, n) if c[0]]
                if n < len(calls):
                    call = calls[n]
                elif last_tool or n:
                    text = 'done'
                elif key == 'md':
                    text = MD
                elif key == 'long':
                    text = LONG
                elif key == 'count':
                    text = COUNT
                elif key == 'slow':
                    text = 'SLOW'
                elif key.startswith('wait') and key[4:].isdigit():
                    time.sleep(int(key[4:]))
                    text = 'waited'
                else:
                    text = 'ok'
        rec['bytes'] = len(raw_body)
        rec['call'] = call and call[0]
        rec['text'] = text and text[:30]
        LOG.write(json.dumps(rec) + '\n')
        LOG.flush()

        if fail == 'e401':
            if proto == 'anthropic':
                return self.reply_json({'type': 'error', 'error': {'type': 'authentication_error', 'message': 'invalid x-api-key'}}, 401)
            return self.reply_json({'error': {'message': 'Incorrect API key provided.', 'type': 'invalid_request_error', 'code': 'invalid_api_key'}}, 401)
        if fail == 'e429':
            if proto == 'anthropic':
                return self.reply_json({'type': 'error', 'error': {'type': 'rate_limit_error', 'message': 'This request would exceed your rate limit.'}}, 429, [('retry-after', '2')])
            return self.reply_json({'error': {'message': 'Rate limit reached.', 'type': 'rate_limit_error', 'code': 'rate_limit_exceeded'}}, 429, [('retry-after', '2')])
        if fail == 'e500':
            if proto == 'anthropic':
                return self.reply_json({'type': 'error', 'error': {'type': 'api_error', 'message': 'Internal server error'}}, 500)
            return self.reply_json({'error': {'message': 'The server had an error.', 'type': 'server_error'}}, 500)
        if fail == 'hang':
            time.sleep(900)
            return

        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Cache-Control', 'no-cache')
        self.send_header('Transfer-Encoding', 'chunked')
        self.end_headers()
        if proto == 'anthropic':
            self.anthropic(body, text, call, fail)
        elif proto == 'responses':
            self.oai_responses(body, text, call, fail)
        else:
            self.openai(text, call, fail)

    # ---- Anthropic
    def anthropic(self, body, text, call, fail):
        usage = {'input_tokens': 120, 'output_tokens': 20, 'cache_creation_input_tokens': 0, 'cache_read_input_tokens': 0}
        stop = 'tool_use' if call else 'end_turn'
        message = {'id': 'msg_%d' % time.time_ns(), 'type': 'message', 'role': 'assistant',
                   'model': body.get('model', 'claude-haiku-5-5'), 'content': [], 'stop_reason': None,
                   'stop_sequence': None, 'usage': usage}

        def send(event, data):
            self.chunk(('event: %s\ndata: %s\n\n' % (event, json.dumps(data))).encode())
        send('message_start', {'type': 'message_start', 'message': message})
        if fail in ('malformed', 'drop'):
            send('content_block_start', {'type': 'content_block_start', 'index': 0, 'content_block': {'type': 'text', 'text': ''}})
            send('content_block_delta', {'type': 'content_block_delta', 'index': 0, 'delta': {'type': 'text_delta', 'text': 'partial answer before the stream breaks '}})
            if fail == 'malformed':
                self.chunk(b'event: content_block_delta\ndata: {"type":"content_block_delta","index":0,"delta":{"type":"text_del\n\n')
                self.chunk(b'data: }}}not json at all{{{\n\n')
                self.wfile.write(b'0\r\n\r\n')
                self.wfile.flush()
            else:
                self.wfile.flush()
                self.connection.shutdown(2)
            self.close_connection = True
            return
        if call:
            send('content_block_start', {'type': 'content_block_start', 'index': 0, 'content_block': {
                'type': 'tool_use', 'id': 'toolu_%d' % time.time_ns(), 'name': call[0], 'input': {}}})
            send('content_block_delta', {'type': 'content_block_delta', 'index': 0, 'delta': {
                'type': 'input_json_delta', 'partial_json': json.dumps(call[1])}})
        else:
            send('content_block_start', {'type': 'content_block_start', 'index': 0, 'content_block': {'type': 'text', 'text': ''}})
            for piece, delay in self.pieces(text):
                send('content_block_delta', {'type': 'content_block_delta', 'index': 0, 'delta': {'type': 'text_delta', 'text': piece}})
                if delay:
                    time.sleep(delay)
        send('content_block_stop', {'type': 'content_block_stop', 'index': 0})
        send('message_delta', {'type': 'message_delta', 'delta': {'stop_reason': stop, 'stop_sequence': None}, 'usage': usage})
        send('message_stop', {'type': 'message_stop'})
        self.wfile.write(b'0\r\n\r\n')
        self.wfile.flush()

    def pieces(self, text):
        """(piece, pause) pairs: the same pacing for both protocols."""
        if text == 'SLOW':
            yield 'Thinking about it', 40
            yield ' and done.', 0
        elif text is COUNT:
            lines = text.split('\n')
            for i in range(0, len(lines), 20):
                yield '\n'.join(lines[i:i + 20]) + '\n', 0.05
        elif text in (MD, LONG):
            for i in range(0, len(text), 40):
                yield text[i:i + 40], 0.02
        else:
            yield text, 0

    # ---- OpenAI Responses (codex)
    def oai_responses(self, body, text, call, fail):
        def send(ty, data):
            self.chunk(('event: %s\ndata: %s\n\n' % (ty, json.dumps(dict(data, type=ty)))).encode())
        rid = 'resp_%d' % time.time_ns()
        send('response.created', {'response': {'id': rid}})
        if fail in ('malformed', 'drop'):
            send('response.output_text.delta', {'delta': 'partial answer before the stream breaks ', 'item_id': 'm1', 'output_index': 0, 'content_index': 0})
            if fail == 'malformed':
                self.chunk(b'event: response.output_text.delta\ndata: {"type":"response.output_text.del\n\n')
                self.chunk(b'data: }}}not json at all{{{\n\n')
                self.wfile.write(b'0\r\n\r\n')
                self.wfile.flush()
            else:
                self.wfile.flush()
                self.connection.shutdown(2)
            self.close_connection = True
            return
        if call:
            custom = any(t.get('type') == 'custom' and t.get('name') == call[0] for t in body.get('tools', []))
            cid = 'call_%d' % time.time_ns()
            if custom:
                item = {'type': 'custom_tool_call', 'id': 'ctc_1', 'call_id': cid, 'name': call[0], 'input': call[1].get('input', '')}
            else:
                item = {'type': 'function_call', 'id': 'fc_1', 'call_id': cid, 'name': call[0], 'arguments': json.dumps(call[1])}
            send('response.output_item.done', {'output_index': 0, 'item': item})
        else:
            full = ''
            send('response.output_item.added', {'output_index': 0, 'item': {'type': 'message', 'id': 'm1', 'role': 'assistant', 'content': []}})
            for piece, delay in self.pieces(text):
                full += piece
                send('response.output_text.delta', {'delta': piece, 'item_id': 'm1', 'output_index': 0, 'content_index': 0})
                if delay:
                    time.sleep(delay)
            send('response.output_item.done', {'output_index': 0, 'item': {'type': 'message', 'id': 'm1', 'role': 'assistant',
                                                                            'content': [{'type': 'output_text', 'text': full}]}})
        send('response.completed', {'response': {'id': rid, 'usage': {'input_tokens': 100, 'input_tokens_details': None,
                                                                       'output_tokens': 10, 'output_tokens_details': None, 'total_tokens': 110}}})
        self.wfile.write(b'0\r\n\r\n')
        self.wfile.flush()

    # ---- OpenAI
    def openai(self, text, call, fail):
        def ch(delta, finish=None):
            obj = {'id': 'x', 'object': 'chat.completion.chunk', 'created': 1, 'model': 'stub',
                   'choices': [{'index': 0, 'delta': delta, 'finish_reason': finish}]}
            self.chunk(('data: %s\n\n' % json.dumps(obj)).encode())
        ch({'role': 'assistant'})
        if fail in ('malformed', 'drop'):
            ch({'content': 'partial answer before the stream breaks '})
            if fail == 'malformed':
                self.chunk(b'data: {"id":"x","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"conte\n\n')
                self.chunk(b'data: }}}not json at all{{{\n\n')
                self.wfile.write(b'0\r\n\r\n')
                self.wfile.flush()
            else:
                self.wfile.flush()
                self.connection.shutdown(2)
            self.close_connection = True
            return
        if call:
            ch({'tool_calls': [{'index': 0, 'id': 'call_%d' % time.time_ns(), 'type': 'function',
                                'function': {'name': call[0], 'arguments': json.dumps(call[1])}}]})
            fin = 'tool_calls'
        else:
            for piece, delay in self.pieces(text):
                ch({'content': piece})
                if delay:
                    time.sleep(delay)
            fin = 'stop'
        ch({}, fin)
        usage = {'id': 'x', 'object': 'chat.completion.chunk', 'created': 1, 'model': 'stub', 'choices': [],
                 'usage': {'prompt_tokens': 100, 'completion_tokens': 10, 'total_tokens': 110}}
        self.chunk(('data: %s\n\ndata: [DONE]\n\n' % json.dumps(usage)).encode())
        self.wfile.write(b'0\r\n\r\n')
        self.wfile.flush()


ThreadingHTTPServer(('127.0.0.1', PORT), H).serve_forever()
