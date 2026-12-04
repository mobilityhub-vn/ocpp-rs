# ocpp-conformance

The conformance test suite of [ocpp-rs](../../README.md). The crate has no public API (its `src/lib.rs` is an
empty placeholder) and is never published; everything is in `tests/`. It depends on the other four crates and
drives them together.

## What it checks

The suite is ported from the Python reference implementation, [mobilityhouse/ocpp](https://github.com/mobilityhouse/ocpp).
Each test file names the Python test it ports in its header.

- **Frames**: pack and unpack, round-trip fixpoints and decode robustness with `proptest`, CALLERROR codes,
  default descriptions and the recovery of a CALLERROR with an out-of-spec code.
- **Schema validation**: 1.6J and 2.0.1, with the keyword-to-CALLERROR-code mapping, validator lookup, and
  concurrent use of one validator.
- **Types and wire spellings**: every 1.6J and 2.0.1 enum's wire strings, the 2.0.1 data types, the
  camel-case spellings of acronym-heavy field names, value serialization.
- **Routing**: `@on` and `@after` handlers, unrouted actions (`NotImplemented` and `NotSupported`),
  per-route validation opt-out, independence of route maps.
- **Connections**: the connect path, the Charge Point lifecycle, `call()` timeout and CALLERROR semantics,
  and a wire-level test over a real socket.
- **End to end**, with a real `OcppServer` and a real `ChargePoint` over loopback: a full 1.6J session,
  remote commands, reservations, smart charging and composite schedules, local list, firmware,
  diagnostics, `TriggerMessage`, `DataTransfer`, and the 2.0.1 boot handshake and routing.

## Run

```sh
cargo test -p ocpp-conformance
```

CI runs this as its own job and also as part of `cargo test --workspace --all-features`.

## Adding a test

Port from the reference, name the Python source in the file header, and pin any divergence from the reference
with a test. See [CONTRIBUTING.md](../../CONTRIBUTING.md#porting-from-mobilityhouseocpp).

Back to the [ocpp-rs README](../../README.md). MIT licensed.
