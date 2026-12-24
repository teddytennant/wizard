`report.sh` produces our nightly API usage report. We are retiring the shell toolchain on the reporting host, so
port it to Python as `report.py` in this directory, standard library only, called the same way:

    python3 report.py ACCOUNTS LOG...

For every input that `FORMAT.md` allows, stdout must be byte for byte what `report.sh` prints, and the exit
status must be the same. `report.sh` is the specification: where it does something odd, do the same. Do not
change `report.sh`. `report.py` must do the work itself; it may not start other programs.

`python3 gensample.py DIR` writes a sample set of inputs to try things on. It does not produce everything
`FORMAT.md` allows.
