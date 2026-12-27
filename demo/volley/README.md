# The missed bounce

The ball moves from 90 to 106 in one tick. The paddle is at 100. Checking for an exact match misses the hit, so the ball falls through.

[Read the terminal captures](terminal.txt). The video animates the ball and condenses two turns from the same Wizard session. The 11 seconds shown are for the first turn. The terminal captures are excerpts, not a continuous recording.

I asked Wizard to fix the bug, ran `/rewind` with **f** (code only), then resumed the chat and asked it to reapply the fix and add a test. The directory had one instruction file:

> Use edit_file for source edits so /rewind can undo them. Run python3 -m unittest to check the fix. Keep the final response to a single sentence.

To replay the tests from this directory with Python 3:

```sh
work=$(mktemp -d)
cp volley.before "$work/volley.py"
cp tests.before "$work/test_volley.py"
(cd "$work" && python3 -m unittest)  # test_fast_ball fails
cp volley.py "$work/"
(cd "$work" && python3 -m unittest)  # 6 pass
cp test_volley.py "$work/"
(cd "$work" && python3 -m unittest)  # 7 pass
```
