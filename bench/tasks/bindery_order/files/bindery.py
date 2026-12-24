def spool(jobs):
    done = {}
    elapsed = total = 0
    while len(done) < len(jobs):
        ready = [i for i,(p,d,r) in enumerate(jobs) if i not in done and (p < 0 or p in done)]
        i = max(ready, key=lambda j: jobs[j][2]/jobs[j][1])
        p,d,r = jobs[i]
        done[i] = True
        elapsed += d
        total += elapsed*r
    return total, list(done)


if __name__ == '__main__':
    assert spool([(-1,1,2), (-1,1,0), (1,1,8)]) == (22,[1,2,0])
