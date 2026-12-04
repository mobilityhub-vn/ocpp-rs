//! Conformance test suite for ocpp-rs.
//!
//! This crate has no library API: the suite lives in `tests/`, one file per
//! area, most of them ported test by test from the
//! [mobilityhouse/ocpp](https://github.com/mobilityhouse/ocpp) reference tests
//! (each file's header names the Python test it ports). It covers framing,
//! schema validation for OCPP 1.6J and 2.0.1, enum and field wire spellings,
//! routing, the connection lifecycle, and end-to-end sessions between a real
//! `OcppServer` and a real `ChargePoint`.
//!
//! Run it with `cargo test -p ocpp-conformance`.
