# Releasing ocpp-rs

This document is for maintainers. A release is a git tag `vX.Y.Z` on `main` plus a GitHub Release. Crates
are not published to crates.io (see [Publishing to crates.io](#publishing-to-cratesio)).

All five crates inherit their version from `[workspace.package]` in the root `Cargo.toml`, so one edit
bumps them all.

## Steps

1. **Bump the version.** Edit `version` under `[workspace.package]` in the root `Cargo.toml`. Then refresh
   the lock file so the workspace crates carry the new version: `cargo update --workspace` (or any
   `cargo check`), and commit `Cargo.lock` with it.
2. **Update the changelog.** In [CHANGELOG.md](CHANGELOG.md), move the entries under `[Unreleased]` into a new
   `## [X.Y.Z] - YYYY-MM-DD` section, leave an empty `[Unreleased]` heading, and update the link references at
   the bottom (`[Unreleased]` compares `vX.Y.Z...HEAD`; add `[X.Y.Z]` pointing at
   `https://github.com/mobilityhub-vn/ocpp-rs/releases/tag/vX.Y.Z`). If any file listed under "Notes for
   downstream copies" changed, say so in the entry.
3. **Check what else mentions the version.** `rust-version` (MSRV) is kept in the root `Cargo.toml`,
   `clippy.toml` and the `msrv` job of `.github/workflows/ci.yml`; change them together or not at all. The
   README install snippet names the tag (`tag = "vX.Y.Z"`).
4. **Open the release pull request** against `main`, titled `chore(release): X.Y.Z`. Opening it in draft until
   it is finished is fine.
5. **Wait for CI to be green.** All jobs in `.github/workflows/ci.yml` must pass (nightly may fail without
   failing the run). Do not merge before CI has run.
6. **Merge with a squash.** The repository allows only squash merges. Note the SHA of the resulting commit on
   `main`.
7. **Tag the merge commit** and push the tag:

   ```sh
   git fetch origin
   git tag -a vX.Y.Z -m "ocpp-rs X.Y.Z" <merge-commit-sha>
   git push origin vX.Y.Z
   ```

8. **Create the GitHub Release** from the changelog section:

   ```sh
   notes="$(mktemp)"
   awk '/^## \[X\.Y\.Z\]/{f=1;next} /^## \[|^\[[^]]+\]: /{f=0} f' CHANGELOG.md > "$notes"
   gh release create vX.Y.Z --title "ocpp-rs X.Y.Z" --notes-file "$notes"
   ```

   Read `$notes` before publishing; it should start with the "Added" or "Changed" heading of that version
   and end before the link references.
9. **Check the tag from outside.** In a scratch project, depend on
   `ocpp-transport = { git = "https://github.com/mobilityhub-vn/ocpp-rs", tag = "vX.Y.Z" }` and run
   `cargo check`.

There is no release workflow in GitHub Actions. The repository's `GITHUB_TOKEN` does not have
`contents: write`, which is also why the old GitHub Pages deploy of the `docs` job failed with a 403 and was
removed (see the comment in the `docs` job of `.github/workflows/ci.yml`, and #41). Tagging and the
GitHub Release are therefore made by a maintainer with `git` and `gh`, using their own credentials. If the
token's permissions are widened later, a workflow that runs steps 7 and 8 on a pushed `v*` tag can replace
them.

## Publishing to crates.io

Version 1.0.0 is **not** published to crates.io, and every crate has `publish = false` (set once in
`[workspace.package]` and inherited with `publish.workspace = true`). The reason is the name: `ocpp-types`
is already taken on crates.io by an unrelated project (checked on 2026-12-04: version 0.3.0, repository
`flowionab/ocpp-types`). At that date the names `ocpp-messages`, `ocpp-transport`, `ocpp-cp` and
`ocpp-conformance` were not registered.

Whether and under which names to publish is the owner's decision. A future publish would need:

1. A name for the first crate: obtain `ocpp-types` from its owner, or rename the crate (for example to a
   prefix of the project's own) and update every `ocpp-types = { path = ... }` dependency and every `use
   ocpp_types::` in the workspace. Check that all the new names are free at the time.
2. Remove `publish = false` from `[workspace.package]`, except that `ocpp-conformance` stays unpublished:
   set `publish = false` on that crate itself instead of inheriting it.
3. Path dependencies between crates must carry a `version` next to the `path`, as in
   `ocpp-types = { path = "../ocpp-types", version = "1.0.0" }`. Check that every one does, and keep the
   version in step with the workspace version on every bump, or the publish is rejected.
4. Publish in dependency order, waiting for the registry index to show each crate before the next:
   `ocpp-types`, then `ocpp-messages`, then `ocpp-transport`, then `ocpp-cp`. Run `cargo publish --dry-run
   -p <crate>` first for each.
5. Publishing cannot be undone (a version can be yanked, not deleted), so do it from a tagged, merged
   commit and add the install snippet to the README in the same release.

## Downstream copies

The mobility-hub monorepo keeps a vendored copy of `ocpp-types` and parts of `ocpp-messages`, made by its
`scripts/sync-ocpp-rs.sh`. The script copies these files unchanged:

- `crates/ocpp-types/src/lib.rs`, `common.rs`, `error.rs`, `message.rs`, `v16j.rs`
- `crates/ocpp-messages/src/v16j.rs`, `validation.rs`
- `LICENSE`

A change to any of them can break that copy when it is next synced, so call it out in the CHANGELOG entry,
and mention it in the release notes. To see what changed since the last sync, run
`git log --oneline <last-synced-commit>..vX.Y.Z -- crates/ocpp-types/src crates/ocpp-messages/src/v16j.rs crates/ocpp-messages/src/validation.rs`.
