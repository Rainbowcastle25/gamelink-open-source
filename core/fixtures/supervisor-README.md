# Supervisor compatibility evidence

`supervisor-go-original.txt` is the unmodified `internal/transport/supervisor.go`
from commit `6c89f64`, retained as non-executable provenance for this migration.
Fingerprints of a game's tunnel settings are compared only within one run and
never stored, so they no longer match the Go values.

The Rust reducer tests freeze the corresponding decision branches: unchanged
and display-only edits, stop-before-start revocation, empty/invalid approvals,
removed games, invalid config and recovery, ten-second retry at nanosecond
precision, retained retry deadlines across removal, final-state runtime write
comparison, generation exhaustion and shutdown. Go integration tests remain the
proof that closing a game actually terminates existing revoked sessions.

The state contains control-plane metadata only. Go validates Tailcat public
keys, supplies configured key strings and key-file mtime, and executes ordered
resource effects. The reducer's Commit event compares final visible metadata
with the last published snapshot; transient start states and live counters do
not trigger extra runtime writes.
