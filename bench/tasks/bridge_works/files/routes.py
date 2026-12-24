import heapq


def times(graph, start):
    best = {start: 0}
    queue = [(0,start)]
    while queue:
        d,u = heapq.heappop(queue)
        if d != best[u]:
            continue
        for v,w in graph[u]:
            if v not in best or best[v] > d+w:
                best[v] = d+w
                heapq.heappush(queue, (d+w,v))
    return best


def forecast(n, roads, proposals):
    graph = [[] for _ in range(n)]
    for u,v,w in roads:
        graph[u].append((v,w))
        graph[v].append((u,w))
    a,b = times(graph,0), times(graph,n-1)
    results = []
    for idx,t in proposals:
        u,v,_ = roads[idx]
        d = a[n-1]
        if t is not None:
            d = min(d,a[u]+t+b[v])
        results.append(d)
    return results


if __name__ == '__main__':
    roads = [(1,0,3),(1,2,2),(0,2,7)]
    assert forecast(3, roads, [(0,None),(0,0),(1,3)]) == [7,2,6]
