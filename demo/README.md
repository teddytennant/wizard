# The demo

[wizard.mp4](wizard.mp4) is one real session with the 2026.12.26 release: Claude Opus 5.6 on a Claude subscription, high effort. Waits are cut or sped up. When playback is faster than real time, the speed is in the bottom right corner.

The bug is [unjs/ufo #313](https://github.com/unjs/ufo/pull/313), `ts1` in the [eight-bug comparison](../docs/holdout.md). The repo had [these instructions](record/AGENTS.md) in it. After about 30 trial takes to settle the prompt and setup, I recorded six and kept the one with the clearest diff. Wizard pointed out the bug in `withoutBase` in all six.

"Prompt ready in about 20 ms" is the time from Enter to the first frame with an input line, over those six takes on an i7-11700K: 17 to 22 ms. The hat takes another half second to draw.

## Record it

```sh
demo/record/record.sh take.cast
```

It needs Linux with sudo, Node 22 and a signed-in `claude`. The session runs in a throwaway home inside its own mount namespace, with your own Claude Code config. `take.cast` holds every byte the terminal received and when.

## Render it

```sh
demo/render/build.sh
```

This replays [take.cast](render/take.cast) through a headless xterm and draws the cells in Chromium. Cuts, speeds and captions are in [film.mjs](render/film.mjs).
