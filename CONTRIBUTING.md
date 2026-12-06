# Contributing to ocpp-rs

Thank you for helping. This document says which OCPP versions the project supports, how to set up a
development machine, which checks a pull request has to pass, and how work is ported from the reference
implementation.

## Supported versions

| OCPP version | Status | Notes |
| --- | --- | --- |
| 1.6J | Supported | All 39 messages (28 base, 11 security extension), CSMS, simulator, schema validation. |
| 2.0.1 | Supported | All 64 CALL messages and CALLRESULTs, CSMS routing, simulator, schema validation against the FINAL schemas. |
| 2.0 | Not a target | Superseded by 2.0.1, which fixed and replaced it. The reference implementation, mobilityhouse/ocpp, has no 2.0 either. The server refuses an `ocpp2.0` subprotocol token because it is not a valid OCPP-J identifier. |
| 2.1 | Not supported yet | Future work. A contribution would add a `v21` module in `ocpp-types` and `ocpp-messages` and a bundled schema set, the way 2.0.1 was added. |
| OCPP-S (SOAP) | Out of scope | |

The same table is in the [README](README.md#status). If you change what is supported, change both.

Scope of the repository: the OCPP protocol, a CSMS building block, a Charge Point simulator and the tests
that tie them to the reference. End-user apps, billing, pricing, roaming (OCPI) and vendor-specific charger
drivers are out of scope.

## Development setup

You need a Rust toolchain at least 1.88 (the minimum supported Rust version, MSRV) and, on Linux, the
OpenSSL development files because the default TLS backend is `native-tls` (`pkg-config` and `libssl-dev`
on Debian and Ubuntu). The `rustls` feature needs a C compiler instead, which the `ring` crate builds with.

```sh
git clone https://github.com/mobilityhub-vn/ocpp-rs
cd ocpp-rs
rustup toolchain install 1.99.0 --component rustfmt --component clippy   # the version CI lints with
cargo build --workspace
cargo test --workspace --all-features
```

The workspace has five crates, listed in the [README](README.md#crates). `clippy.toml` sets the MSRV for
clippy, and `rustfmt.toml` holds the formatting rules (100 columns, four-space indent). The workspace
allows the `clippy::double_must_use` lint because `#[async_trait]` generates code that trips it (#591).

## The checks CI runs

CI (`.github/workflows/ci.yml`) runs on every push to `main` and `develop` and on every pull request
against them. A pull request must be green before it is merged.

| Job | What it runs | Run it locally |
| --- | --- | --- |
| Lint | `cargo fmt --all -- --check`, then `cargo clippy --workspace --all-targets --all-features -- -D warnings`, on the pinned toolchain **1.99.0** | `cargo +1.99.0 fmt --all -- --check` and `cargo +1.99.0 clippy --workspace --all-targets --all-features -- -D warnings` |
| Test Suite | `cargo test --workspace --all-features` on stable, beta and nightly (nightly may fail without failing the run), plus `cargo test --workspace --doc --all-features` on stable | `cargo test --workspace --all-features` |
| Code Coverage | `cargo tarpaulin --workspace --all-features`, uploaded to Codecov (a failed upload does not fail the job) | optional |
| Security Audit | `cargo audit --deny unsound --deny yanked` on the committed `Cargo.lock`; ignored advisories are in `.cargo/audit.toml` | `cargo install cargo-audit && cargo audit --deny unsound --deny yanked` |
| Documentation | `cargo doc --workspace --all-features --no-deps --document-private-items` with `RUSTDOCFLAGS="--deny warnings"`, on the pinned toolchain 1.99.0 (#593) | `RUSTDOCFLAGS="--deny warnings" cargo +1.99.0 doc --workspace --all-features --no-deps --document-private-items` |
| MSRV | `cargo check --workspace --all-targets --all-features` on 1.88.0 | `cargo +1.88.0 check --workspace --all-targets --all-features` |
| Conformance | `cargo test --package ocpp-conformance --all-features` | `cargo test -p ocpp-conformance` |
| Package (crates.io dry run) | `cargo publish --dry-run` of the four `mobilityhub-ocpp-*` crates, on the pinned toolchain 1.99.0 | `cargo +1.99.0 publish --dry-run -p mobilityhub-ocpp-types -p mobilityhub-ocpp-messages -p mobilityhub-ocpp-transport -p mobilityhub-ocpp-cp` |

Test, coverage, documentation, MSRV and conformance wait for Lint, so a formatting or clippy failure shows
up first.

The lint toolchain is pinned, not "stable", so that a new stable release cannot turn `main` red by tightening
a lint (that is what clippy 1.99.0 did in #591). Moving the pin is a deliberate change of its own: bump
`dtolnay/rust-toolchain@1.99.0` in the `lint` and `docs` jobs together, fix what the new lints find, and say so
in the pull request. The MSRV is kept in three places that must agree: `rust-version` in the root
`Cargo.toml`, `msrv` in `clippy.toml`, and the toolchain of the `msrv` job.

Rustdoc runs with warnings denied and with `--document-private-items`, so a broken intra-doc link in a
private item fails the build. Doc examples that cannot run (they need a socket or a peer) are marked
`ignore`.

## Pull requests

- Branch from `main` and open the pull request against `main`. The repository allows squash merges only,
  and the pull request title becomes the commit subject on `main`, so write the title as a commit subject
  (below).
- The template (`.github/pull_request_template.md`) has these sections; keep all of them:
  - **Summary**: one or two sentences, and `Closes #<issue>`.
  - **Real use case** (required): a concrete scenario from the point of view of an operator, a driver or
    a charge point, not of the code. A reader who does not know the internals should be able to see when
    and why the feature is used.
  - **What changed**: the implementation by crate and module, with design decisions, failure modes and
    trust boundaries.
  - **What was ported**: the mobilityhouse/ocpp module you ported from, if any (for example
    `ocpp/v16/call.py` or `examples/v16/charge_point.py`), so a reviewer can check fidelity.
  - **Test plan**: the commands you ran (`cargo fmt --all --check`,
    `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --workspace`) and the new tests
    with what they cover.
  - **Acceptance criteria**: the issue's checklist, with what the pull request satisfies ticked.
  - **Known gaps / notes**: what is deliberately out of scope, with a follow-up issue.
- Add or update tests with the change. A behavior change needs a test that fails without it.
- Add a line to the `[Unreleased]` section of [CHANGELOG.md](CHANGELOG.md) for a change a user can see.
  If you touch `crates/ocpp-types/src/{lib,common,error,message,v16j}.rs` or
  `crates/ocpp-messages/src/{v16j,validation}.rs`, say so in the entry: a downstream project keeps a
  copy of those files.

## Commit and title style

The history uses conventional-commit subjects, with the issue or pull request number at the end:

```
feat(ocpp-cp): wire the v201 GetReport handler (M7) (#487)
fix(transport): resolve pending CALL on an inbound CALLERROR with an out-of-spec error_code (#381) (#382)
test(conformance): property-based decode-robustness sweep (port test_unpack_and_pack) (#408)
port(transport): negotiate ocpp2.0.1 in CSMS handshake (#338) (#339)
harden(transport): reject whitespace-only WS handshake ids (#330) (#331)
```

Types in use: `feat`, `fix`, `test`, `port` (a port from the reference), `harden` (trust-boundary
hardening), `refactor`, `docs`, `ci`, `chore`. The scope is the crate or area (`ocpp-cp`, `transport`,
`csms`, `v201`, `messages`, `types`, `conformance`, `dispatch`, `routing`). Use the imperative mood and keep
the subject on one line.

## Porting from mobilityhouse/ocpp

[mobilityhouse/ocpp](https://github.com/mobilityhouse/ocpp) is the compatibility reference. When a change
ports behavior from it:

- Name the Python source in the doc comment of the Rust item or test file, with a link, and name the
  Python test you ported (`test_messages.py::test_unpack_and_pack`, for example). Reviewers check fidelity
  against it.
- Keep wire strings, field spellings and error semantics identical to the reference. Where Rust has to
  differ, or where the reference is wrong against the official schemas, write the divergence down in the
  code and pin it with a test (the `ConnectorEnumType` `OppCharge` divergence in #377 is an example).
- 1.6J and 2.0.1 payloads are checked against the schemas bundled in
  `crates/ocpp-messages/schemas/{v16j,v201}`. A new message needs its struct, its `OcppAction`
  implementation, its schema in the validator's registry, and a round-trip test.
- Port a large test file in slices, one pull request per slice, as the data-type and enum sweeps were.

## Questions and security

Open an issue for a question or a bug. For a vulnerability, follow [SECURITY.md](SECURITY.md) and do not
open a public issue.
