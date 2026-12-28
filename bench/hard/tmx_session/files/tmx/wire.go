// Package tmx is the server side of TMX/1, see SPEC.md.
package tmx

import "encoding/binary"

const (
	FrameHello    = 0
	FrameOpen     = 1
	FrameData     = 2
	FrameCredit   = 3
	FrameReset    = 4
	FramePing     = 5
	FramePong     = 6
	FrameSettings = 7
	FrameAck      = 8
	FrameBye      = 9

	FlagEnd    = 0x01
	FlagPadded = 0x02

	HeaderLen = 8
)

const (
	CodeNone         = 0
	CodeProtocol     = 1
	CodeFlow         = 2
	CodeStreamClosed = 3
	CodeFrameSize    = 4
	CodeRefused      = 5
	CodeCancel       = 6
)

const (
	SettingInitialWindow = 1
	SettingMaxFrame      = 2
	SettingMaxStreams    = 3
)

// AppendFrame appends one encoded frame to dst.
func AppendFrame(dst []byte, typ, flags byte, stream uint32, payload []byte) []byte {
	dst = append(dst, typ, flags)
	dst = binary.BigEndian.AppendUint32(dst, stream)
	dst = binary.BigEndian.AppendUint16(dst, uint16(len(payload)))
	return append(dst, payload...)
}

// Setting is one entry of a HELLO or SETTINGS payload.
type Setting struct {
	ID    uint16
	Value uint32
}

// AppendSettings appends the encoded entries to dst.
func AppendSettings(dst []byte, s []Setting) []byte {
	for _, e := range s {
		dst = binary.BigEndian.AppendUint16(dst, e.ID)
		dst = binary.BigEndian.AppendUint32(dst, e.Value)
	}
	return dst
}
