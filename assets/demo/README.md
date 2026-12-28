# The demo

[wizard.mp4](wizard.mp4) is one real session with the 2026.12.26 release: GPT-6.3 Astra on a ChatGPT subscription, low effort. Waits are cut or sped up. When playback is faster than real time, the speed is in the bottom right corner.

The bug is [unjs/ufo #313](https://github.com/unjs/ufo/pull/313), `ts1` in the [eight-bug comparison](../../docs/holdout.md), which used the same model and effort with an older Wizard build and a longer bug report. The repo had [these instructions](record/AGENTS.md) in it. After two trial takes with a shorter prompt, I recorded this one six times and kept the take whose tests reuse the `/admin` path. All six fixed both functions. The fix in the video also passes the tests from the upstream pull request.

"Prompt ready in about 20 ms" is the time from Enter to the first frame with an input line, over those six takes on an i7-11700K: 16 to 25 ms. The hat takes another half second to draw.

## Record it

```sh
assets/demo/record/record.sh take.cast
```

It needs Linux with sudo, Node 22 and a `wizard` signed in to ChatGPT. The session runs in a throwaway home inside its own mount namespace, with a copy of your sign-in that leaves out the refresh token. `take.cast` holds every byte the terminal received and when.

## Render it

```sh
assets/demo/render/build.sh
```

This replays [take.cast](render/take.cast) through a headless xterm and draws the cells in Chromium. Cuts, speeds and captions are in [film.mjs](render/film.mjs).
