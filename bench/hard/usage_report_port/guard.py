import os, runpy, sys

script, marker = sys.argv[1], sys.argv[2]
del sys.argv[1:3]
sys.argv[0] = script


def hook(event, args):
    if event.startswith(("subprocess.", "os.system", "os.exec", "os.posix_spawn", "os.spawn", "os.fork", "ctypes.")):
        os.write(2, b"report.py started another program\n")
        os._exit(97)


sys.path.insert(0, os.path.dirname(script))
sys.addaudithook(hook)
runpy.run_path(script, run_name="__main__")
