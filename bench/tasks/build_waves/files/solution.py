def build_waves(deps, targets):
    done = set()
    waves = []

    def schedule(job):
        if job in done:
            return
        done.add(job)
        for dep in deps.get(job, []):
            schedule(dep)
        waves.append([job])

    for job in targets:
        schedule(job)
    return waves
