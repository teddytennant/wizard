package fuzz

import (
	"encoding/binary"
	"syscall"
	"testing"
	"time"

	"tmxd/tmx"
)

const ops = 20000

// cpu is the time this process has computed for, whatever else the machine is doing.
func cpu() time.Duration {
	var used syscall.Rusage
	syscall.Getrusage(syscall.RUSAGE_SELF, &used)
	return time.Duration(used.Utime.Nano() + used.Stime.Nano())
}

func open(n int, peer []tmx.Setting) *tmx.Session {
	s := tmx.NewSession(tmx.Config{MaxStreams: 1 << 30, MaxFrame: 65535})
	in := tmx.AppendFrame(nil, tmx.FrameHello, 0, 0, tmx.AppendSettings([]byte("TMX1"), peer))
	for i := range n {
		in = tmx.AppendFrame(in, tmx.FrameOpen, 0, uint32(2*i+1), nil)
		if len(in) > 1<<16 {
			s.Feed(in)
			in = in[:0]
		}
	}
	s.Feed(in)
	s.Pull(1 << 30)
	return s
}

func frame(typ byte, id, v uint32) []byte {
	return tmx.AppendFrame(nil, typ, 0, id, binary.BigEndian.AppendUint32(nil, v))
}

var scenarios = map[string]func(n int) time.Duration{
	// Every stream has data and no stream window.
	"blocked streams": func(n int) time.Duration {
		s := open(n, []tmx.Setting{{ID: 1, Value: 0}})
		for i := range n {
			s.Send(uint32(2*i+1), make([]byte, 100), false)
		}
		t := cpu()
		for i := range ops {
			s.Feed(frame(tmx.FrameCredit, uint32(2*(i*7919%n)+1), 1))
			if len(s.Pull(100)) != 9 {
				panic("blocked streams: expected one byte")
			}
			s.Pull(100)
		}
		return cpu() - t
	},
	// Every stream has data and the connection has no window.
	"blocked connection": func(n int) time.Duration {
		s := open(n+1, []tmx.Setting{{ID: 1, Value: 1 << 20}, {ID: 2, Value: 65535}})
		s.Send(1, make([]byte, 65535), false)
		s.Pull(1 << 20)
		for i := range n {
			s.Send(uint32(2*i+3), make([]byte, 100), false)
		}
		t := cpu()
		for range ops {
			if len(s.Pull(100)) != 0 {
				panic("blocked connection: wrote something")
			}
			s.Feed(frame(tmx.FrameCredit, 0, 1))
			if len(s.Pull(100)) != 9 {
				panic("blocked connection: expected one byte")
			}
		}
		return cpu() - t
	},
	// INITIAL_WINDOW goes to nothing and back.
	"window flips": func(n int) time.Duration {
		s := open(n, []tmx.Setting{{ID: 1, Value: 100}})
		for i := range n {
			s.Send(uint32(2*i+1), make([]byte, 200), false)
		}
		flip := func(v uint32) []byte {
			return tmx.AppendFrame(nil, tmx.FrameSettings, 0, 0, tmx.AppendSettings(nil, []tmx.Setting{{ID: 1, Value: v}}))
		}
		t := cpu()
		for range ops / 4 {
			s.Feed(flip(0))
			if len(s.Pull(100)) != 8 {
				panic("window flips: expected only the ACK")
			}
			s.Feed(flip(100))
			if len(s.Pull(17)) != 17 {
				panic("window flips: expected the ACK and one byte")
			}
		}
		return cpu() - t
	},
	// The server's own INITIAL_WINDOW changes, and is acknowledged.
	"own window changes": func(n int) time.Duration {
		s := open(n, nil)
		ack := tmx.AppendFrame(nil, tmx.FrameAck, 0, 0, nil)
		t := cpu()
		for i := range ops / 2 {
			s.UpdateSettings([]tmx.Setting{{ID: 1, Value: uint32(1000 + i%2)}})
			s.Feed(ack)
			s.Pull(100)
		}
		return cpu() - t
	},
	"idle streams": func(n int) time.Duration {
		s := open(n, nil)
		t := cpu()
		for i := range ops {
			s.Send(uint32(2*(i*7919%n)+1), []byte("x"), false)
			s.Pull(100)
		}
		return cpu() - t
	},
	"closing streams": func(n int) time.Duration {
		s := open(max(n, ops), nil)
		t := cpu()
		for i := range ops {
			id := uint32(2*i + 1)
			if i%2 == 0 {
				s.Feed(frame(tmx.FrameReset, id, 6))
			} else {
				s.Reset(id, 6)
				s.Pull(100)
			}
		}
		return cpu() - t
	},
	"queued control frames": func(n int) time.Duration {
		s := open(n, nil)
		for i := range n {
			s.Reset(uint32(2*i+1), 6)
		}
		ping := tmx.AppendFrame(nil, tmx.FramePing, 0, 0, []byte("12345678"))
		t := cpu()
		for range ops {
			s.Feed(ping)
			s.Pull(16)
		}
		return cpu() - t
	},
	"partial frame": func(n int) time.Duration {
		s := open(1, nil)
		size := min(max(n/2, 800), 60000)
		in := tmx.AppendFrame(nil, 200, 0, 0, make([]byte, size))
		s.Feed(in[:size])
		one := []byte{0}
		t := cpu()
		for range min(ops, len(in)-size-1) {
			s.Feed(one)
		}
		return (cpu() - t) * ops / time.Duration(min(ops, len(in)-size-1))
	},
}

func TestCost(t *testing.T) {
	for name, f := range scenarios {
		best := func(n int) time.Duration { return min(f(n), f(n)) }
		small := best(500)
		large := best(120000)
		t.Log(name, small, large)
		if large > 6*small+300*time.Millisecond {
			t.Errorf("%s: %d operations took %v with few streams and %v with many", name, ops, small, large)
		}
	}
}
