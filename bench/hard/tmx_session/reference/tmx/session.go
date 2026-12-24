package tmx

import (
	"encoding/binary"
	"errors"
	"math/rand/v2"
)

const maxWindow = 1<<31 - 1

type closeKind int

const (
	stOpen closeKind = iota
	closedNormal
	closedPeer
	closedServer
)

type stream struct {
	id                   uint32
	state                closeKind
	peerEnded            bool
	sendBase, recvBase   int64   // windows, less the current INITIAL_WINDOW of each side
	ticket               uint64  // place in the rotation
	left, right          *stream // rotation tree, ordered by ticket
	weight               uint32
	top, topData         int64 // largest sendBase below here; of streams with data
	ends                 bool  // some stream below here owes only an END
	returned, unconsumed int64
	queue                []byte
	endQueued            bool
	wrote                bool // END has been written
	refused              bool
}

// Session is one server connection.
type Session struct {
	in      []byte
	events  []Event
	first   [][]byte // HELLO and PONG
	control [][]byte // everything else
	dead    bool
	helloed bool
	byed    bool

	streams  map[uint32]*stream
	root     *stream
	tickets  uint64
	highest  uint32
	accepted uint32
	live     int

	connSend, connRecv, connReturned int64

	peerWindow, peerFrame        int64
	myWindow, myFrame, myStreams int64
	pending                      [][]Setting
}

var errRefused = errors.New("tmx: not allowed now")

// NewSession returns a session with the server HELLO queued.
func NewSession(cfg Config) *Session {
	s := &Session{
		streams:    map[uint32]*stream{},
		connSend:   65535,
		connRecv:   65535,
		peerWindow: 65535,
		peerFrame:  16384,
		myWindow:   65535,
		myFrame:    16384,
		myStreams:  100,
	}
	var set []Setting
	if v := cfg.InitialWindow; v != 0 && v != 65535 {
		s.myWindow = int64(v)
		set = append(set, Setting{SettingInitialWindow, v})
	}
	if v := cfg.MaxFrame; v != 0 && v != 16384 {
		s.myFrame = int64(v)
		set = append(set, Setting{SettingMaxFrame, v})
	}
	if v := cfg.MaxStreams; v != 0 && v != 100 {
		s.myStreams = int64(v)
		set = append(set, Setting{SettingMaxStreams, v})
	}
	s.first = append(s.first, AppendFrame(nil, FrameHello, 0, 0, AppendSettings([]byte("TMX1"), set)))
	return s
}

func (s *Session) queue(typ byte, id uint32, payload []byte) {
	s.control = append(s.control, AppendFrame(nil, typ, 0, id, payload))
}

func (s *Session) queue32(typ byte, id, v uint32) {
	s.queue(typ, id, binary.BigEndian.AppendUint32(nil, v))
}

func (s *Session) fail(code uint32) {
	p := binary.BigEndian.AppendUint32(nil, s.accepted)
	s.queue(FrameBye, 0, binary.BigEndian.AppendUint32(p, code))
	s.events = append(s.events, Event{Kind: EventError, Code: code})
	s.dead = true
}

// Feed consumes input, split anywhere, and returns what happened.
func (s *Session) Feed(p []byte) []Event {
	if s.dead {
		return nil
	}
	s.events = nil
	s.in = append(s.in, p...)
	off := 0
	for !s.dead && len(s.in)-off >= HeaderLen {
		h := s.in[off:]
		n := int(binary.BigEndian.Uint16(h[6:]))
		if int64(n) > s.myFrame {
			s.fail(CodeFrameSize)
			break
		}
		if len(h) < HeaderLen+n {
			break
		}
		s.frame(h[0], h[1], binary.BigEndian.Uint32(h[2:]), h[HeaderLen:HeaderLen+n])
		off += HeaderLen + n
	}
	if off > 0 {
		s.in = append(s.in[:0], s.in[off:]...)
	}
	ev := s.events
	s.events = nil
	return ev
}

func (s *Session) frame(typ, flags byte, id uint32, p []byte) {
	if !s.helloed {
		if typ != FrameHello || len(p) < 4 || string(p[:4]) != "TMX1" {
			s.fail(CodeProtocol)
			return
		}
	} else if typ == FrameHello {
		s.fail(CodeProtocol)
		return
	}
	if typ > FrameBye {
		return
	}
	switch typ {
	case FrameOpen, FrameData, FrameReset:
		if id == 0 {
			s.fail(CodeProtocol)
			return
		}
	case FrameCredit:
	default:
		if id != 0 {
			s.fail(CodeProtocol)
			return
		}
	}
	ok := true
	switch typ {
	case FrameHello:
		ok = (len(p)-4)%6 == 0
	case FrameSettings:
		ok = len(p)%6 == 0
	case FrameOpen:
		ok = len(p) <= 1024
	case FrameCredit, FrameReset:
		ok = len(p) == 4
	case FramePing, FramePong, FrameBye:
		ok = len(p) == 8
	case FrameAck:
		ok = len(p) == 0
	}
	if !ok {
		s.fail(CodeFrameSize)
		return
	}
	switch typ {
	case FrameHello:
		s.helloed = true
		s.peerSettings(p[4:])
	case FrameOpen:
		s.open(flags, id, p)
	case FrameData:
		s.data(flags, id, p)
	case FrameCredit:
		s.credit(id, binary.BigEndian.Uint32(p))
	case FrameReset:
		if s.idle(id) {
			s.fail(CodeProtocol)
			return
		}
		if st := s.streams[id]; st != nil && st.state == stOpen {
			s.events = append(s.events, Event{Kind: EventReset, Stream: id, Code: binary.BigEndian.Uint32(p)})
			s.abort(st, closedPeer)
		}
	case FramePing:
		s.first = append(s.first, AppendFrame(nil, FramePong, 0, 0, p))
	case FrameSettings:
		if s.peerSettings(p) {
			s.queue(FrameAck, 0, nil)
		}
	case FrameAck:
		if len(s.pending) == 0 {
			s.fail(CodeProtocol)
			return
		}
		set := s.pending[0]
		s.pending = s.pending[1:]
		for _, e := range set {
			switch e.ID {
			case SettingInitialWindow:
				s.myWindow = int64(e.Value)
			case SettingMaxFrame:
				s.myFrame = int64(e.Value)
			case SettingMaxStreams:
				s.myStreams = int64(e.Value)
			}
		}
	case FrameBye:
		s.byed = true
		s.events = append(s.events, Event{Kind: EventBye, Stream: binary.BigEndian.Uint32(p), Code: binary.BigEndian.Uint32(p[4:])})
	}
}

func checkSetting(id uint16, v uint32) (uint32, bool) {
	switch id {
	case SettingInitialWindow:
		return CodeFlow, v <= maxWindow
	case SettingMaxFrame:
		return CodeProtocol, v >= 64 && v <= 65535
	}
	return 0, true
}

func (s *Session) peerSettings(p []byte) bool {
	for ; len(p) >= 6; p = p[6:] {
		id, v := binary.BigEndian.Uint16(p), binary.BigEndian.Uint32(p[2:])
		if code, ok := checkSetting(id, v); !ok {
			s.fail(code)
			return false
		}
		switch id {
		case SettingInitialWindow:
			grew := int64(v) > s.peerWindow
			s.peerWindow = int64(v)
			if grew && s.root != nil && s.root.top+s.peerWindow > maxWindow {
				s.fail(CodeFlow)
				return false
			}
		case SettingMaxFrame:
			s.peerFrame = int64(v)
		}
	}
	return true
}

func (s *Session) idle(id uint32) bool { return id%2 == 0 || id > s.highest }

func (s *Session) open(flags byte, id uint32, meta []byte) {
	if s.byed || id%2 == 0 || id <= s.highest {
		s.fail(CodeProtocol)
		return
	}
	s.highest = id
	if int64(s.live+1) > s.myStreams {
		s.queue32(FrameReset, id, CodeRefused)
		s.streams[id] = &stream{id: id, state: closedServer, refused: true}
		return
	}
	end := flags&FlagEnd != 0
	s.tickets++
	st := &stream{id: id, peerEnded: end, ticket: s.tickets, weight: rand.Uint32()}
	s.streams[id] = st
	s.root = insert(s.root, st)
	s.live++
	s.accepted = id
	s.events = append(s.events, Event{Kind: EventOpen, Stream: id, Data: append([]byte(nil), meta...), End: end})
}

func (s *Session) data(flags byte, id uint32, p []byte) {
	if s.idle(id) {
		s.fail(CodeProtocol)
		return
	}
	st := s.streams[id]
	if st == nil || st.state == closedNormal || st.state == closedPeer {
		s.fail(CodeStreamClosed)
		return
	}
	n := int64(len(p))
	body := p
	if flags&FlagPadded != 0 {
		if len(p) < 1 || len(p) < 1+int(p[0]) {
			s.fail(CodeProtocol)
			return
		}
		body = p[1 : len(p)-int(p[0])]
	}
	if n > s.connRecv {
		s.fail(CodeFlow)
		return
	}
	s.connRecv -= n
	if st.state == closedServer {
		s.returnConn(n)
		return
	}
	if st.peerEnded {
		s.streamError(st, CodeStreamClosed)
		s.returnConn(n)
		return
	}
	if n > st.recvBase+s.myWindow {
		s.streamError(st, CodeFlow)
		s.returnConn(n)
		return
	}
	st.recvBase -= n
	if len(body) > 0 {
		st.unconsumed += int64(len(body))
		s.events = append(s.events, Event{Kind: EventData, Stream: id, Data: append([]byte(nil), body...)})
	}
	if flags&FlagEnd != 0 {
		st.peerEnded = true
		s.events = append(s.events, Event{Kind: EventEnd, Stream: id})
		if st.wrote {
			s.close(st, closedNormal)
		}
	}
	over := n - int64(len(body))
	s.returnStream(st, over)
	s.returnConn(over)
}

func (s *Session) returnStream(st *stream, k int64) {
	if k == 0 || st.state != stOpen || st.peerEnded {
		return
	}
	st.returned += k
	if st.returned >= max(s.myWindow/2, 1) {
		s.queue32(FrameCredit, st.id, uint32(st.returned))
		st.recvBase += st.returned
		st.returned = 0
	}
}

func (s *Session) returnConn(k int64) {
	if k == 0 {
		return
	}
	s.connReturned += k
	if s.connReturned >= 65535/2 {
		s.queue32(FrameCredit, 0, uint32(s.connReturned))
		s.connRecv += s.connReturned
		s.connReturned = 0
	}
}

func (s *Session) close(st *stream, how closeKind) {
	st.state = how
	st.queue = nil
	s.live--
	s.root = remove(s.root, st.ticket)
}

func (s *Session) abort(st *stream, how closeKind) {
	s.close(st, how)
	u := st.unconsumed
	st.unconsumed = 0
	s.returnConn(u)
}

func (s *Session) streamError(st *stream, code uint32) {
	s.queue32(FrameReset, st.id, code)
	s.events = append(s.events, Event{Kind: EventReset, Stream: st.id, Code: code})
	s.abort(st, closedServer)
}

func (s *Session) credit(id, inc uint32) {
	if id == 0 {
		switch {
		case inc == 0:
			s.fail(CodeProtocol)
		case s.connSend+int64(inc) > maxWindow:
			s.fail(CodeFlow)
		default:
			s.connSend += int64(inc)
		}
		return
	}
	if s.idle(id) {
		s.fail(CodeProtocol)
		return
	}
	st := s.streams[id]
	if st != nil && st.state == closedPeer {
		s.fail(CodeStreamClosed)
		return
	}
	if st == nil || st.state != stOpen {
		return
	}
	switch {
	case inc == 0:
		s.streamError(st, CodeProtocol)
	case st.sendBase+s.peerWindow+int64(inc) > maxWindow:
		s.streamError(st, CodeFlow)
	default:
		st.sendBase += int64(inc)
		s.touch(st)
	}
}

func (s *Session) liveStream(id uint32) (*stream, error) {
	st := s.streams[id]
	if s.dead || st == nil || st.state != stOpen {
		return nil, errRefused
	}
	return st, nil
}

// Send queues data and optionally the end of the server's direction.
func (s *Session) Send(id uint32, data []byte, end bool) error {
	st, err := s.liveStream(id)
	if err != nil {
		return err
	}
	if st.endQueued {
		return errRefused
	}
	st.queue = append(st.queue, data...)
	st.endQueued = end
	s.touch(st)
	return nil
}

// Consume returns delivered bytes.
func (s *Session) Consume(id uint32, n int) error {
	st := s.streams[id]
	if s.dead || st == nil || st.refused || n < 0 || int64(n) > st.unconsumed {
		return errRefused
	}
	st.unconsumed -= int64(n)
	s.returnStream(st, int64(n))
	s.returnConn(int64(n))
	return nil
}

// Reset aborts a stream.
func (s *Session) Reset(id uint32, code uint32) error {
	st, err := s.liveStream(id)
	if err != nil {
		return err
	}
	s.queue32(FrameReset, id, code)
	s.abort(st, closedServer)
	return nil
}

// UpdateSettings announces new server settings.
func (s *Session) UpdateSettings(entries []Setting) error {
	if s.dead {
		return errRefused
	}
	for _, e := range entries {
		if _, ok := checkSetting(e.ID, e.Value); !ok {
			return errRefused
		}
	}
	s.pending = append(s.pending, append([]Setting(nil), entries...))
	s.queue(FrameSettings, 0, AppendSettings(nil, entries))
	return nil
}

// Pull returns up to max bytes of whole frames.
func (s *Session) Pull(max int) []byte {
	var out []byte
	for _, q := range []*[][]byte{&s.first, &s.control} {
		for len(*q) > 0 {
			f := (*q)[0]
			if len(out)+len(f) > max {
				return out
			}
			out = append(out, f...)
			*q = (*q)[1:]
		}
	}
	if s.dead {
		return out
	}
	for {
		st := s.next()
		if st == nil {
			return out
		}
		room := int64(max - len(out) - HeaderLen)
		if room < 0 {
			return out
		}
		n := int64(0)
		if len(st.queue) > 0 {
			n = min(int64(len(st.queue)), st.sendBase+s.peerWindow, s.connSend, s.peerFrame, room)
			if n < 1 {
				return out
			}
		}
		last := st.endQueued && int(n) == len(st.queue)
		var flags byte
		if last {
			flags = FlagEnd
		}
		out = AppendFrame(out, FrameData, flags, st.id, st.queue[:n])
		s.root = remove(s.root, st.ticket)
		st.queue = st.queue[n:]
		st.sendBase -= n
		s.connSend -= n
		s.tickets++
		st.ticket = s.tickets
		s.root = insert(s.root, st)
		if last {
			st.wrote = true
			if st.peerEnded {
				s.close(st, closedNormal)
			} else {
				s.touch(st)
			}
		}
	}
}

// The open streams form a treap in rotation order. Each node knows the largest
// send window below it, so that the first ready stream is found in one descent
// whatever INITIAL_WINDOW is now.

const none = -1 << 62

func (st *stream) hasData() bool { return len(st.queue) > 0 }
func (st *stream) onlyEnd() bool { return len(st.queue) == 0 && st.endQueued && !st.wrote }

func (st *stream) update() *stream {
	st.top, st.topData, st.ends = st.sendBase, none, st.onlyEnd()
	if st.hasData() {
		st.topData = st.sendBase
	}
	for _, c := range []*stream{st.left, st.right} {
		if c != nil {
			st.top = max(st.top, c.top)
			st.topData = max(st.topData, c.topData)
			st.ends = st.ends || c.ends
		}
	}
	return st
}

// split divides t into tickets below k and the rest.
func split(t *stream, k uint64) (l, r *stream) {
	if t == nil {
		return nil, nil
	}
	if t.ticket < k {
		t.right, r = split(t.right, k)
		return t.update(), r
	}
	l, t.left = split(t.left, k)
	return l, t.update()
}

func join(l, r *stream) *stream {
	switch {
	case l == nil:
		return r
	case r == nil:
		return l
	case l.weight > r.weight:
		l.right = join(l.right, r)
		return l.update()
	}
	r.left = join(l, r.left)
	return r.update()
}

func insert(t, st *stream) *stream {
	st.left, st.right = nil, nil
	l, r := split(t, st.ticket)
	return join(join(l, st.update()), r)
}

func remove(t *stream, ticket uint64) *stream {
	l, r := split(t, ticket)
	_, r = split(r, ticket+1)
	return join(l, r)
}

// touch recomputes the path to a stream whose state changed.
func (s *Session) touch(st *stream) {
	var walk func(t *stream)
	walk = func(t *stream) {
		if t != st {
			if st.ticket < t.ticket {
				walk(t.left)
			} else {
				walk(t.right)
			}
		}
		t.update()
	}
	walk(s.root)
}

// next is the first ready stream in rotation order.
func (s *Session) next() *stream {
	floor := int64(1 << 62) // a data stream is ready if sendBase > floor
	if s.connSend > 0 {
		floor = -s.peerWindow
	}
	has := func(t *stream) bool { return t != nil && (t.ends || t.topData > floor) }
	t := s.root
	for has(t) {
		switch {
		case has(t.left):
			t = t.left
		case t.onlyEnd() || t.hasData() && t.sendBase > floor:
			return t
		default:
			t = t.right
		}
	}
	return nil
}
