def charge(inbound, outbound, handling):
    if inbound[1] != outbound[0]:
        return None
    delay, limit, fee = handling[outbound[0]]
    if delay <= outbound[2] - inbound[3] <= limit:
        return fee
