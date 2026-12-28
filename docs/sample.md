# `wizard sample`

Lets another program call any provider Wizard is set up with: JSON lines on stdin and stdout,
any number of requests at once, one process. No onboarding, no session files, no TUI. Config
loads as it does for `wizard acp`, and `--cwd` works as it does elsewhere.

```sh
echo '{"id":"a","messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}]}' | wizard sample
```

## Requests

One object per line.

| Field | |
| --- | --- |
| `id` | a string or number, not already in flight |
| `messages` | Wizard's own message shape, the one in session files; `system` messages first |
| `model` | the provider's configured model when left out |
| `provider` | a name from `config.toml`, or `claude-code`; the active provider when left out |
| `tools` | `[{"name", "description", "parameters"}]`, `parameters` a JSON Schema object |
| `effort` | `low`, `medium`, `high` or `xhigh`; the configured effort when left out |
| `stream` | `true` to get the reply as it is written |

`{"cancel": "a"}` stops request `a`. It answers with a `cancelled` error. Cancelling an id that
is not in flight does nothing.

## Replies

Every line carries the request's `id`, which is `null` for a line too broken to have one.

```json
{"id":"a","text":"Hel"}
{"id":"a","thinking":"..."}
{"id":"a","retry":{"in_secs":5.2,"error":"HTTP 503 ..."}}
{"id":"a","done":{"message":{...},"stop":"tool_use","model":"...","provider":"...","usage":{...},"cost_usd":0.0031,"window":200000,"secs":2.4}}
{"id":"a","error":{"kind":"auth","message":"..."}}
```

A request ends with exactly one `done` or `error`. `text` and `thinking` come only with
`"stream": true`. After a `retry`, throw away what that request had streamed: the next attempt
starts over. Retries and the circuit breaker are the ones Wizard's own loop uses; the breaker is
per provider, and requests wait for it rather than fail.

In `done`:

- `message` is the assistant message as Wizard would keep it, reasoning included. Append it to
  `messages`, then the tool results, to make the next request:

  ```json
  {"role":"tool","content":[{"type":"tool_result","tool_use_id":"<call id>","name":"<tool>","content":"<output>"}]}
  ```

  Answer every call of one reply in one `tool` message.
- `model` is the model that answered and `provider` the name of the `config.toml` entry it was
  reached by.
- `stop` is `end_turn`, `tool_use`, `max_tokens` or `refusal`.
- `usage` is `{"prompt", "cache_read", "cache_write", "cache_write_1h", "output", "reasoning"}` in tokens.
  `prompt` includes the cached tokens, `output` includes the reasoning.
- `cost_usd` is the list price of those tokens, also when a subscription pays. `null` when the
  model's price is unknown.
- `window` is the model's context window, or `null`.

Error kinds: `auth` (sign in or fix the key), `request` (the request is wrong and would be
again), `context` (too long for the model), `unavailable` (still failing after the retries),
`cancelled`.

## Claude Code

With the `claude-code` provider each conversation keeps its own `claude` process between steps,
up to 32 of them, as long as the request has tools and `messages` only grows. Editing earlier
messages, or changing the system prompt, tools, model or effort, starts a new process that reads
the whole history again. A request without tools always does.

## Ending

When stdin closes, requests in flight finish and the process exits 0. It also ends, taking its
model processes with it, when the process that started it dies, when stdout closes, or on
SIGTERM, SIGINT or SIGHUP.
