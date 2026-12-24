Implement the server side of the TMX/1 protocol in Go. `SPEC.md` is the protocol;
`tmx/session.go` is a stub to fill in. The exported API in `tmx/api.go`, `tmx/wire.go`
and the method signatures in `session.go` must stay as they are. You may add files to
the `tmx` package. Standard library only.

The implementation will be driven with long sequences of calls (`Feed`, `Send`,
`Consume`, `Reset`, `UpdateSettings`, `Pull`) from well-behaved and misbehaving
peers, and both the events and the exact bytes returned by `Pull` are compared with
what the spec requires (the cost requirements in section 10 are timed too). Where a method "returns an error", any non-nil error will do.
`go test ./...` runs the few tests that are here.
