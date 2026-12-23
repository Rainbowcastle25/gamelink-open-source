`pure.json` records the original Go APIs at phase-1 commit `f607be0`.
`internal/purefixtures/generate.go` produced it before the APIs switched to Rust.
Additional cases were recorded against that same commit using Go's `-overlay`
feature to map original security/invite/games/identity sources into the current
checkout. The generator is no
longer in the tree.

The addresses, keys and secret strings are synthetic test inputs, generated only
for this file and never used to authenticate any real service. No private node
key is retained. Fixtures cover error quoting, IP parsing,
relay policy, invitation encoding/decoding, game metadata, public-key formats,
and redaction. Rust's pure module tests read this exact JSON. The display-name cases were removed when the Rust rules stopped
copying Go's `unicode.IsPrint`; `pure.rs` now tests them directly. Two groups of results were changed by
hand: hidden characters in error messages use Rust's escapes, and an invitation
followed by a stray `}` or `]` is refused like any other trailing data.
