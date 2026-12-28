package oracle

// Test-only helpers for the generator.

// Kind reports 0 idle, 1 open, 2 closed normally, 3 reset by the peer,
// 4 reset by the server.
func (s *Session) Kind(id uint32) int {
	if s.idle(id) {
		return 0
	}
	st := s.streams[id]
	switch {
	case st == nil || st.state == closedNormal:
		return 2
	case st.state == stOpen:
		return 1
	case st.state == closedPeer:
		return 3
	}
	return 4
}

// PeerEnded reports whether the peer's direction of an open stream has ended.
func (s *Session) PeerEnded(id uint32) bool {
	st := s.streams[id]
	return st != nil && st.peerEnded
}

// Room is how much DATA payload the stream could take now.
func (s *Session) Room(id uint32) int {
	n := s.connRecv
	if st := s.streams[id]; st != nil && st.state == stOpen {
		n = min(n, st.recvBase+s.myWindow)
	}
	return int(max(n, 0))
}
