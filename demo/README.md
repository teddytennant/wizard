# Make it rain

Run the [finished script](fire/fire.py) from the repo root in a Linux or macOS terminal with true color and Python 3:

```sh
python3 demo/fire/fire.py
```

Press `r` to put out the fire. Press it again to let the flames come back. Space changes the color and `q` quits.

## Try the same edit

Copy [the original](fire/before.py) into an empty directory as `fire.py`. Start `wizard` there and ask:

> make it rain in fire.py. press r to put out the fire

The project had this `AGENTS.md`:

> Use read_file and edit_file for changes, not shell scripts to rewrite files. Keep the simulation in Python's standard library. Check the behavior before you finish. Keep your final reply to one short sentence with the controls.

In the [recording](wizard.mp4), Wizard made seven edits and checked six grid sizes. It also ran the script in a pseudo-terminal, toggled the rain and resized the window. The [uncut turn](turn.mp4) took 52 seconds.

The left pane shows Wizard. In the right pane I restarted `fire.py` and pressed `r` twice. The clip runs at 2× with waits cut. The two `r` labels mark the keypresses.
