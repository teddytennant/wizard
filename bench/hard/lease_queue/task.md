Consumers of this work queue report duplicate processing, out-of-order handling per key, stuck publishers and
receivers, and deadlocks in the dead-letter handler. The contract is the package documentation at the top of
`queue.go`. Make the implementation satisfy all of it. Keep the exported API.

`go test -race` runs the existing tests.
