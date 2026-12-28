package tmx

import "errors"

// Session is one server connection. It does no I/O: the caller hands it the
// bytes it read and writes the bytes Pull returns.
type Session struct {
	buf []byte
	out []byte
	// TODO: everything else
}

var errTODO = errors.New("tmx: not implemented")

// NewSession returns a session with the server HELLO queued.
func NewSession(cfg Config) *Session {
	s := &Session{}
	s.out = AppendFrame(s.out, FrameHello, 0, 0, []byte("TMX1"))
	return s
}

// Feed consumes input, split anywhere, and returns what happened. The slice
// passed in may be reused by the caller afterwards.
func (s *Session) Feed(p []byte) []Event {
	s.buf = append(s.buf, p...)
	return nil
}

// Send queues data, and optionally the end of the server's direction. The
// session must not keep a reference to data.
func (s *Session) Send(id uint32, data []byte, end bool) error { return errTODO }

// Consume tells the session the application is done with n delivered bytes.
func (s *Session) Consume(id uint32, n int) error { return errTODO }

// Reset aborts a stream.
func (s *Session) Reset(id uint32, code uint32) error { return errTODO }

// UpdateSettings announces new server settings.
func (s *Session) UpdateSettings(entries []Setting) error { return errTODO }

// Pull returns up to max bytes of whole frames to write.
func (s *Session) Pull(max int) []byte {
	if max < len(s.out) {
		return nil
	}
	out := s.out
	s.out = nil
	return out
}
