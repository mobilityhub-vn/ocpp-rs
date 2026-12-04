# Security policy

## Supported versions

| Version | Supported |
| --- | --- |
| 1.0.x | Yes |
| Earlier than 1.0.0 | No |

Fixes are made on the latest 1.0.x release. A fix is released as a new patch version, tagged and published
as a GitHub Release (see [RELEASING.md](RELEASING.md)).

## Reporting a vulnerability

Please report a vulnerability privately. Do not open a public issue or a public pull request for it.

1. Open the repository's **Security** tab on GitHub:
   <https://github.com/mobilityhub-vn/ocpp-rs/security>.
2. Choose **Report a vulnerability** and fill in the form. Only the maintainers can see the report.

If the button is not available to you, open a public issue that says only that you have a security report,
with no technical detail, and a maintainer will arrange a private channel.

Please include:

- the crate and version (or the git tag or commit) you tested;
- what is wrong, and what an attacker can do with it (crash, memory growth, bypass of schema validation,
  confusing one charge point for another, and so on);
- steps or a small program that reproduces it, and the OCPP version (1.6J or 2.0.1) involved;
- how you found it, and whether you plan to publish it.

## What to expect

ocpp-rs is maintained by a small team and has no support contract. We will read your report, tell you whether
we think it is a vulnerability, and work on a fix. We do not promise a response or fix time. We will
credit you in the release notes if you want to be credited.

## Scope

In scope: the library crates (`ocpp-types`, `ocpp-messages`, `ocpp-transport`, packaged as
`mobilityhub-ocpp-types`, `mobilityhub-ocpp-messages` and `mobilityhub-ocpp-transport`) when used as documented:
frame parsing and schema validation of untrusted input, the handshake and routing in `OcppServer`, and
pending-call correlation. Resource exhaustion and panics reachable from a network peer count.

Not in scope, or treated as a deployment concern:

- **The server has no TLS and no HTTP authentication.** `OcppServer` accepts plain `ws://` connections and
  does not check HTTP Basic Auth or client certificates. A production deployment must terminate TLS and
  enforce authentication (OCPP security profiles 1 to 3) in a reverse proxy in front of `OcppServer`, and
  must not expose the plain listener to the internet. The charge point id in the URL path is a routing key,
  not a credential.
- **The Charge Point simulator (`ocpp-cp`) is a test tool.** It is meant to exercise a CSMS in development
  and CI, not to run on real charging hardware. Its certificate, key and firmware handling is simulated.
- The demo `csms` example and the Dockerfile are demonstrations; they are not hardened.
- Vulnerabilities in dependencies are tracked with `cargo audit` in CI. Report one here only if ocpp-rs
  uses the dependency in a way that makes it exploitable.
