"""A job inherits the urgency of whatever is waiting on it. Jobs only depend
on earlier ones, so one pass from the last declared to the first is enough."""


def effective(jobs, children):
    eff = [j.priority for j in jobs]
    for i in range(len(jobs) - 1, -1, -1):
        best = eff[i]
        for c in children[i]:
            if eff[c] > best and jobs[c].state != "cancelled":
                best = eff[c]
        eff[i] = best
    return eff
