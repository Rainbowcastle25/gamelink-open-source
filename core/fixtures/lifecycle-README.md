`lifecycle-go-6c89f64.json` was generated before changing manager.go by running
`go test ./internal/client -run TestFreezeOriginalLifecycle -count=1` against
6c89f64. The generator is preserved as `lifecycle-freeze_original_go_test.go.txt` (copy
back into internal/client only on the original revision). Inputs are synthetic;
the timestamp, status counters, errors and transition pairs are fixed. No
networking, keys or addresses other than synthetic loopback endpoints are used.

These files lived in `tests/testsupport/client/testdata/` until the legacy Go
hosts were deleted; the move left the bytes of the JSON and generator unchanged.
One result was changed by hand since: a message that starts with a non-ASCII
letter is capitalised instead of garbled.
