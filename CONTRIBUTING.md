# Contributing

Reason Network tries to stay small and to just work: a change that removes code or a step is worth more than a new
option. [docs/architecture.md](docs/architecture.md) explains how the pieces fit, and the README says how to build and test.

- Pull requests should explain what they change and why. CI runs fmt and clippy on Linux, macOS and
  Windows, and the tests on Linux and Windows; the macOS tests run in the release workflow, so run `cargo test` on a
  Mac yourself when you change macOS-only code.
- Match the code around you: plain names, few comments, and comments that say why.
- Never change the wire identifiers in `src/network/net.rs`, `src/network/team.rs` and `src/network/invite.rs`: every peer speaks them.
- Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you,
  as defined in the Apache-2.0 license, shall be dual licensed as MIT OR Apache-2.0, without any additional terms or
  conditions.

Security issues go through private reporting instead: see [SECURITY.md](SECURITY.md).
