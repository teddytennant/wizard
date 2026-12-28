import re


def bindings(text):
    result = {}
    env = {}
    for m in re.finditer(r'(let\s+)?(\w+)', text):
        name = m.group(2)
        if m[1]:
            env[name] = m.start(2)
        result[m.start(2)] = env.get(name)
    return result
