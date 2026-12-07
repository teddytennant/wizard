from pywayland.client import Display
from pywayland.protocol.wayland import WlSeat
from pywayland.protocol_core import Argument, ArgumentType, Interface, Proxy


class ZwlrVirtualPointerV1(Interface):
    name = "zwlr_virtual_pointer_v1"
    version = 2


class ZwlrVirtualPointerV1Proxy(Proxy[ZwlrVirtualPointerV1]):
    interface = ZwlrVirtualPointerV1

    @ZwlrVirtualPointerV1.request(Argument(ArgumentType.Uint), Argument(ArgumentType.Fixed), Argument(ArgumentType.Fixed))
    def motion(self, time, dx, dy):
        self._marshal(0, time, dx, dy)

    @ZwlrVirtualPointerV1.request(*[Argument(ArgumentType.Uint)] * 5)
    def motion_absolute(self, time, x, y, xe, ye):
        self._marshal(1, time, x, y, xe, ye)

    @ZwlrVirtualPointerV1.request(*[Argument(ArgumentType.Uint)] * 3)
    def button(self, time, button, state):
        self._marshal(2, time, button, state)

    @ZwlrVirtualPointerV1.request(Argument(ArgumentType.Uint), Argument(ArgumentType.Uint), Argument(ArgumentType.Fixed))
    def axis(self, time, axis, value):
        self._marshal(3, time, axis, value)

    @ZwlrVirtualPointerV1.request()
    def frame(self):
        self._marshal(4)

    @ZwlrVirtualPointerV1.request(Argument(ArgumentType.Uint))
    def axis_source(self, s):
        self._marshal(5, s)

    @ZwlrVirtualPointerV1.request(Argument(ArgumentType.Uint), Argument(ArgumentType.Uint))
    def axis_stop(self, time, axis):
        self._marshal(6, time, axis)

    @ZwlrVirtualPointerV1.request(Argument(ArgumentType.Uint), Argument(ArgumentType.Uint), Argument(ArgumentType.Fixed), Argument(ArgumentType.Int))
    def axis_discrete(self, time, axis, value, d):
        self._marshal(7, time, axis, value, d)

    @ZwlrVirtualPointerV1.request()
    def destroy(self):
        self._marshal(8)
        self._destroy()


class ZwlrVirtualPointerManagerV1(Interface):
    name = "zwlr_virtual_pointer_manager_v1"
    version = 2


class ZwlrVirtualPointerManagerV1Proxy(Proxy[ZwlrVirtualPointerManagerV1]):
    interface = ZwlrVirtualPointerManagerV1

    @ZwlrVirtualPointerManagerV1.request(
        Argument(ArgumentType.Object, interface=WlSeat, nullable=True),
        Argument(ArgumentType.NewId, interface=ZwlrVirtualPointerV1),
    )
    def create_virtual_pointer(self, seat):
        return self._marshal_constructor(0, ZwlrVirtualPointerV1, seat)


ZwlrVirtualPointerV1._gen_c()
ZwlrVirtualPointerV1.proxy_class = ZwlrVirtualPointerV1Proxy
ZwlrVirtualPointerManagerV1._gen_c()
ZwlrVirtualPointerManagerV1.proxy_class = ZwlrVirtualPointerManagerV1Proxy


class Pointer:
    def __init__(self, w=1280, h=720):
        self.w, self.h = w, h
        self.d = Display("wayland-0"); self.d.connect()
        self.reg = self.d.get_registry(); self.seat = None; self.mgr = None
        def g(reg, name, iface, ver):
            if iface == "wl_seat" and self.seat is None:
                self.seat = reg.bind(name, WlSeat, min(ver, 7))
            elif iface == "zwlr_virtual_pointer_manager_v1":
                self.mgr = reg.bind(name, ZwlrVirtualPointerManagerV1, 1)
        self.reg.dispatcher["global"] = g
        self.d.roundtrip(); self.d.roundtrip()
        self.p = self.mgr.create_virtual_pointer(self.seat)
        self.d.roundtrip()

    def move(self, x, y):
        self.p.motion_absolute(int(time_ms()), int(x), int(y), self.w, self.h); self.p.frame(); self.d.flush()

    def button(self, down):
        self.p.button(int(time_ms()), 0x110, 1 if down else 0); self.p.frame(); self.d.flush()


def time_ms():
    import time
    return time.monotonic() * 1000 % 2**31
