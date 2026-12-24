def order(spec):
    seen = set()
    def visit(name):
        if name not in seen:
            seen.add(name)
            for dep in spec[name][1]:
                yield from visit(dep)
            yield name
    for name in sorted(spec):
        yield from visit(name)
