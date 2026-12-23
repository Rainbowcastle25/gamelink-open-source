`storage-go-original.json` was captured by running the original Go `slugify`,
`security.Unseal`, and `DefaultSettings` functions in an isolated `git archive`
checkout before replacing them with Rust adapters. Inputs contain synthetic
values only. The unseal success rows describe the non-Windows format; Windows
DPAPI round trips are covered by the Rust storage tests.

Rust `config::tests::original_go_fixtures` consumes this snapshot.
