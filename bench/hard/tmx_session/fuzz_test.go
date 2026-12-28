package fuzz

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"math/rand"
	"os"
	"strings"
	"testing"

	"tmxd/oracle"
	"tmxd/tmx"
)

type gen struct {
	r        *rand.Rand
	ref      *oracle.Session
	got      *tmx.Session
	log      []string
	ids      []uint32
	next     uint32
	acks     int
	maxFrame int
	seed     int64
	t        *testing.T
	bad      int
	byed     bool
}

func (g *gen) fatal(what string) {
	n := len(g.log)
	g.t.Fatalf("seed %d: %s\nlast calls:\n%s", g.seed, what, strings.Join(g.log[max(0, n-25):], "\n"))
}

func (g *gen) note(f string, a ...any) {
	s := fmt.Sprintf(f, a...)
	if len(s) > 200 {
		s = s[:200] + "..."
	}
	g.log = append(g.log, s)
}

func evString(e []tmx.Event) string {
	var b strings.Builder
	for _, v := range e {
		fmt.Fprintf(&b, "{%d %d %x %v %d}", v.Kind, v.Stream, v.Data, v.End, v.Code)
	}
	return b.String()
}

func refString(e []oracle.Event) string {
	var b strings.Builder
	for _, v := range e {
		fmt.Fprintf(&b, "{%d %d %x %v %d}", v.Kind, v.Stream, v.Data, v.End, v.Code)
	}
	return b.String()
}

func (g *gen) feed(p []byte) {
	var a, b strings.Builder
	for len(p) > 0 {
		n := len(p)
		switch g.r.Intn(6) {
		case 0:
			n = 1 + g.r.Intn(min(n, 9))
		case 1:
			n = 1 + g.r.Intn(n)
		}
		c := append([]byte(nil), p[:n]...)
		g.note("Feed(%x)", c)
		a.WriteString(refString(g.ref.Feed(append([]byte(nil), c...))))
		b.WriteString(evString(g.got.Feed(c)))
		for i := range c {
			c[i] = 0xee
		}
		if a.String() != b.String() {
			g.fatal(fmt.Sprintf("events differ\nwant %.600s\ngot  %.600s", a.String(), b.String()))
		}
		p = p[n:]
	}
}

func (g *gen) same(op string, a, b error) {
	g.note("%s -> want error %v", op, a != nil)
	if (a == nil) != (b == nil) {
		g.fatal(fmt.Sprintf("%s: want error %v, got %v", op, a != nil, b))
	}
}

func (g *gen) pull(n int) {
	a, b := g.ref.Pull(n), g.got.Pull(n)
	g.note("Pull(%d) = %x", n, a)
	if !bytes.Equal(a, b) {
		g.fatal(fmt.Sprintf("Pull(%d) differs\nwant %d bytes %.600x\ngot  %d bytes %.600x", n, len(a), a, len(b), b))
	}
}

func u32(v uint32) []byte { return binary.BigEndian.AppendUint32(nil, v) }

func (g *gen) pick() uint32 {
	r := g.r
	if len(g.ids) == 0 || r.Intn(1000) < g.bad {
		return uint32(r.Intn(int(g.next) + 4))
	}
	if r.Intn(3) > 0 {
		return g.ids[len(g.ids)-1-r.Intn(min(len(g.ids), 4))]
	}
	return g.ids[r.Intn(len(g.ids))]
}

// frameID chooses a stream for an inbound DATA, CREDIT or RESET that the
// spec does not punish, except now and then. 0 means there is none.
func (g *gen) frameID(typ int) uint32 {
	if g.r.Intn(1500) < g.bad {
		return g.pick()
	}
	for range 8 {
		id := g.pick()
		k := g.ref.Kind(id)
		switch {
		case typ == 2 && (k == 4 || k == 1 && (!g.ref.PeerEnded(id) || g.r.Intn(40) == 0)),
			typ == 3 && (k == 1 || k == 2 || k == 4),
			typ == 4 && k != 0:
			return id
		}
	}
	return 0
}

func (g *gen) size(limit int) int {
	switch g.r.Intn(5) {
	case 0:
		return g.r.Intn(4)
	case 1:
		return limit
	case 2:
		return g.r.Intn(limit + 1)
	default:
		return g.r.Intn(min(limit, 120) + 1)
	}
}

func (g *gen) window() uint32 {
	switch g.r.Intn(40) {
	case 0, 1, 2, 3, 4:
		return 0
	case 5, 6, 7, 8, 9:
		return uint32(g.r.Intn(8))
	case 10:
		return 1<<31 - 1 - uint32(g.r.Intn(3))
	case 11, 12, 13:
		return 65535
	default:
		return uint32(g.r.Intn(600))
	}
}

func (g *gen) settings() []tmx.Setting {
	var s []tmx.Setting
	for range g.r.Intn(4) {
		switch g.r.Intn(8) {
		case 0, 1, 2, 3:
			s = append(s, tmx.Setting{ID: 1, Value: g.window()})
		case 4, 5:
			v := uint32(64 + g.r.Intn(300))
			if g.r.Intn(4) == 0 {
				v = 16384
			}
			s = append(s, tmx.Setting{ID: 2, Value: v})
		case 6:
			s = append(s, tmx.Setting{ID: 3, Value: uint32(g.r.Intn(6))})
		default:
			s = append(s, tmx.Setting{ID: uint16(4 + g.r.Intn(3)), Value: g.r.Uint32()})
		}
	}
	return s
}

func wire(s []tmx.Setting) []byte { return tmx.AppendSettings(nil, s) }

func (g *gen) inbound() []byte {
	r := g.r
	f := tmx.AppendFrame
	flags := byte(0)
	if r.Intn(10) == 0 {
		flags = byte(r.Intn(256)) & 0xfc
	}
	if r.Intn(1500) < g.bad {
		switch r.Intn(9) {
		case 0:
			return f(nil, byte(r.Intn(10)), byte(r.Intn(4)), uint32(r.Intn(9)), make([]byte, r.Intn(12)))
		case 1:
			return f(nil, 0, 0, 0, []byte("TMX1"))
		case 2:
			return f(nil, 7, 0, 0, wire([]tmx.Setting{{ID: 1, Value: 5}, {ID: 2, Value: 63}, {ID: 1, Value: 9}}))
		case 3:
			return f(nil, 7, 0, 0, wire([]tmx.Setting{{ID: 1, Value: 1 << 31}}))
		case 4:
			return f(nil, 8, 0, 0, nil)
		case 5:
			return f(nil, 3, 0, 0, u32(uint32(r.Intn(2))*(1<<31-1)))
		case 6:
			return f(nil, 9, 0, 0, append(u32(3), u32(0)...))
		case 7:
			return f(nil, byte(10+r.Intn(200)), byte(r.Intn(256)), r.Uint32(), make([]byte, r.Intn(70)))
		default:
			return f(nil, 2, 2, g.pick(), []byte{byte(1 + r.Intn(5)), 1})
		}
	}
	switch k := r.Intn(100); {
	case k < 14:
		if g.byed && r.Intn(30) != 0 {
			break
		}
		id := g.next
		if r.Intn(8) == 0 {
			id += uint32(2 * (1 + r.Intn(2)))
		}
		g.next = id + 2
		g.ids = append(g.ids, id)
		if r.Intn(5) == 0 {
			flags |= 1
		}
		return f(nil, 1, flags, id, []byte("abcdefgh")[:r.Intn(9)])
	case k < 50:
		id := g.frameID(2)
		if id == 0 {
			break
		}
		limit := min(g.maxFrame, 16384)
		if r.Intn(150) != 0 {
			limit = min(limit, g.ref.Room(id))
		}
		n := g.size(limit)
		if r.Intn(12) == 0 {
			flags |= 1
		}
		p := make([]byte, n)
		for i := range p {
			p[i] = byte(r.Intn(256))
		}
		if r.Intn(4) == 0 && n > 0 {
			flags |= 2
			p[0] = byte(r.Intn(min(n, 256)))
			if r.Intn(3) == 0 {
				p[0] = byte(min(n-1, 255))
			}
		}
		return f(nil, 2, flags, id, p)
	case k < 62:
		id := g.frameID(3)
		if r.Intn(5) == 0 {
			id = 0
		}
		v := uint32(1 + r.Intn(300))
		switch r.Intn(20) {
		case 0:
			v = 0
			if id == 0 && r.Intn(5) != 0 {
				v = 1
			}
		case 1:
			if id != 0 || r.Intn(200) == 0 {
				v = 1<<31 - 1
			}
		case 2:
			v = 20000
		}
		return f(nil, 3, flags, id, u32(v))
	case k < 66:
		if id := g.frameID(4); id != 0 {
			return f(nil, 4, flags, id, u32(uint32(r.Intn(9))))
		}
	case k < 71:
		return f(nil, 5, flags, 0, []byte(fmt.Sprintf("%08d", r.Intn(1e7))))
	case k < 72:
		return f(nil, 6, flags, 0, []byte("12345678"))
	case k < 81:
		return f(nil, 7, flags, 0, wire(g.settings()))
	case k < 93:
		if g.acks > 0 {
			g.acks--
			return f(nil, 8, flags, 0, nil)
		}
	case k < 94:
		if r.Intn(6) == 0 {
			g.byed = true
			return f(nil, 9, flags, 0, append(u32(r.Uint32()), u32(uint32(r.Intn(7)))...))
		}
	}
	return f(nil, byte(10+r.Intn(3)), flags, r.Uint32(), []byte("zz"))
}

func run(t *testing.T, seed int64) {
	r := rand.New(rand.NewSource(seed))
	g := &gen{r: r, next: 1, maxFrame: 16384, seed: seed, t: t}
	g.bad = []int{0, 0, 1, 4}[r.Intn(4)]
	var cfg tmx.Config
	if r.Intn(3) > 0 {
		cfg.InitialWindow = uint32(1 + r.Intn(500))
	}
	if r.Intn(3) == 0 {
		cfg.MaxFrame = uint32(64 + r.Intn(200))
		g.maxFrame = int(cfg.MaxFrame)
	}
	if r.Intn(4) == 0 {
		cfg.MaxStreams = uint32(1 + r.Intn(4))
	}
	if seed%9 == 0 {
		cfg = tmx.Config{InitialWindow: []uint32{0, 40000, 200000}[r.Intn(3)]}
		g.maxFrame = 16384
	}
	g.note("NewSession(%+v)", cfg)
	g.ref = oracle.NewSession(oracle.Config(cfg))
	g.got = tmx.NewSession(cfg)

	if r.Intn(60) == 0 {
		g.pull(r.Intn(12))
	}
	var peer []tmx.Setting
	for range r.Intn(3) {
		peer = append(peer, g.settings()...)
	}
	first := tmx.AppendFrame(nil, 0, 0, 0, append([]byte("TMX1"), wire(peer)...))
	if r.Intn(150) == 0 {
		first = tmx.AppendFrame(nil, byte(r.Intn(12)), 0, uint32(r.Intn(2)), []byte("TMX2....")[:r.Intn(9)])
	}
	g.feed(first)

	var carry []byte
	for range 100 + r.Intn(300) {
		switch k := r.Intn(100); {
		case k < 55:
			carry = append(carry, g.inbound()...)
			if r.Intn(5) == 0 {
				continue
			}
			g.feed(carry)
			carry = nil
		case k < 67:
			id := g.pick()
			n := g.size(400)
			if seed%9 == 0 {
				n = g.size(40000)
			}
			p := bytes.Repeat([]byte{byte(r.Intn(256))}, n)
			end := r.Intn(8) == 0
			g.same(fmt.Sprintf("Send(%d, %d bytes, %v)", id, n, end), g.ref.Send(id, p, end), g.got.Send(id, p, end))
			for i := range p {
				p[i] = 0xdd
			}
		case k < 79:
			id := g.pick()
			n := g.size(300)
			if seed%9 == 0 {
				n = g.size(16384)
			}
			g.same(fmt.Sprintf("Consume(%d, %d)", id, n), g.ref.Consume(id, n), g.got.Consume(id, n))
		case k < 81:
			id, c := g.pick(), uint32(r.Intn(8))
			g.same(fmt.Sprintf("Reset(%d, %d)", id, c), g.ref.Reset(id, c), g.got.Reset(id, c))
		case k < 86:
			s := g.settings()
			if r.Intn(20) == 0 {
				s = append(s, tmx.Setting{ID: 2, Value: 63})
			}
			var os []oracle.Setting
			for _, e := range s {
				os = append(os, oracle.Setting(e))
			}
			a, b := g.ref.UpdateSettings(os), g.got.UpdateSettings(s)
			g.same(fmt.Sprintf("UpdateSettings(%v)", s), a, b)
			if a == nil {
				g.acks++
				// The peer stays within both the old and new limits.
				for _, e := range s {
					if e.ID == 2 {
						g.maxFrame = min(g.maxFrame, int(e.Value))
					}
				}
			}
		default:
			n := 1 << 20
			if r.Intn(3) == 0 {
				n = r.Intn(700)
			} else if r.Intn(6) == 0 {
				n = r.Intn(40)
			}
			g.pull(n)
		}
	}
	for range 4 {
		g.pull(1 << 22)
	}
}

func TestAgainstSpec(t *testing.T) {
	for seed := int64(1); seed <= 1500; seed++ {
		run(t, seed)
	}
}

func TestMain(m *testing.M) {
	code := m.Run()
	if code == 0 {
		if err := os.WriteFile(os.Getenv("MARKER"), []byte("ok"), 0o600); err != nil {
			code = 1
		}
	}
	os.Exit(code)
}
