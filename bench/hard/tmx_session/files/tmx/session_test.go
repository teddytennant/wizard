package tmx

import (
	"bytes"
	"testing"
)

func hello() []byte { return AppendFrame(nil, FrameHello, 0, 0, []byte("TMX1")) }

func TestHelloAndEcho(t *testing.T) {
	s := NewSession(Config{})
	in := hello()
	in = AppendFrame(in, FrameOpen, 0, 1, []byte("meta"))
	in = AppendFrame(in, FrameData, FlagEnd, 1, []byte("ping"))
	ev := s.Feed(in)
	if len(ev) != 3 || ev[0].Kind != EventOpen || ev[1].Kind != EventData || ev[2].Kind != EventEnd {
		t.Fatalf("events: %+v", ev)
	}
	if err := s.Send(1, []byte("pong"), true); err != nil {
		t.Fatal(err)
	}
	want := AppendFrame(hello(), FrameData, FlagEnd, 1, []byte("pong"))
	if got := s.Pull(1 << 20); !bytes.Equal(got, want) {
		t.Fatalf("got %x want %x", got, want)
	}
}

func TestByteAtATime(t *testing.T) {
	s := NewSession(Config{})
	in := AppendFrame(hello(), FramePing, 0, 0, []byte("12345678"))
	for _, b := range in {
		s.Feed([]byte{b})
	}
	want := AppendFrame(hello(), FramePong, 0, 0, []byte("12345678"))
	if got := s.Pull(1 << 20); !bytes.Equal(got, want) {
		t.Fatalf("got %x want %x", got, want)
	}
}
