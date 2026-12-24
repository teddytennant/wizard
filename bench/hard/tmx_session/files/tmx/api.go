package tmx

// The exported API below is what callers use. Keep the signatures.

type EventKind int

const (
	EventOpen EventKind = iota + 1
	EventData
	EventEnd
	EventReset
	EventBye
	EventError
)

// Event is one thing that happened while reading input. Fields that do not
// apply to a kind are zero.
type Event struct {
	Kind   EventKind
	Stream uint32 // open, data, end, reset; bye: the last stream id
	Data   []byte // open: metadata; data: the bytes. Owned by the caller.
	End    bool   // open: the END flag
	Code   uint32 // reset, bye, error
}

// Config holds the server's own settings at the start. Zero means the
// protocol default for that field.
type Config struct {
	InitialWindow uint32
	MaxFrame      uint32
	MaxStreams    uint32
}
