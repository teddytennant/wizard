# Codegen

[`core.py`](../lab/core.py) decides what a run does next. The release has the same function in Rust, [`src/agent/kernel.rs`](../../src/agent/kernel.rs), and a model writes it from `core.py`:

```sh
python3 lab/codegen/codegen.py -n 3 --model claude-sonnet-5-6
```

Each attempt is a `lab run` with [`prompt.md`](prompt.md) as its task. `codegen.py` takes only `kernel.rs` from it, checks that with seeds the attempt has not seen, and puts the fastest one that agrees on every log in place of the last. If none is faster than the last, nothing changes.

The generated file is judged on two things, that it is right and that it is fast. Don't read it for style and don't edit it: change `core.py`, then generate it again. The attempts start from the last version, so a small change to `core.py` is a small change to the Rust.

```sh
python3 lab/codegen/check.py
```

is that judge. It builds the kernel in a crate of its own in under a minute, compares every action with `core.py` on the recorded and made-up logs, and on a run of about a thousand steps, compares what else Wizard has the kernel do (write the log, name the harness, list its tools), and holds each short cut of the Rust interface against the long way round ([`replay.rs`](replay.rs)). Then it times the logs of one long run, one that drops old output, and 40 short ones. Those were compared as well, so an action that is fast because it is wrong is found. What the timed calls themselves say is held to `core.py` too, before the clock starts and after it stops. `cargo test kernel` checks the recorded cases again inside Wizard.

`check.py` also refuses two things that would be faster. `unsafe` (rustc sees to that one), because the kernel reads what a model and its commands wrote, and comparing outputs does not find a memory error. And state outside `State`: the clock plays the same logs over and over, so a cache that outlives a log would only fool it. For the same reason the kernel may use no other code of Wizard's.

After a change to `core.py`, `default.json` or `system.md`, run `python3 lab/tests/kernel_fixture.py` first: it writes the recorded cases again.
