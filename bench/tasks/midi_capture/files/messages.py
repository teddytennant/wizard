def size(status):
    if status >= 0xf8:
        return 1
    if status >= 0xc0:
        return 2
    return 3


class Writer:
    def __init__(self):
        self.last = None

    def send(self, message):
        status = message[0]
        if len(message) != size(status):
            raise ValueError('wrong length')
        if status == self.last:
            return message[1:]
        self.last = status
        return message
