# Releasing ocpp-rs

This document is for maintainers. A release is a git tag `vX.Y.Z` on `main`, a GitHub Release, and, from
1.0.1, the four `mobilityhub-ocpp-*` packages on crates.io (see
[Publishing to crates.io](#publishing-to-cratesio)).

All five crates inherit their version from `[workspace.package]` in the root `Cargo.toml`, so one edit
bumps them all.

## Steps

1. **Bump the version.** Edit `version` under `[workspace.package]` in the root `Cargo.toml`, and the
   `version = "X.Y.Z"` next to each `path` in the crates' dependencies on each other (crates.io rejects a
   package whose path dependency names another version). Then refresh
   the lock file so the workspace crates carry the new version: `cargo update --workspace` (or any
   `cargo check`), and commit `Cargo.lock` with it.
2. **Update the changelog.** In [CHANGELOG.md](CHANGELOG.md), move the entries under `[Unreleased]` into a new
   `## [X.Y.Z] - YYYY-MM-DD` section, leave an empty `[Unreleased]` heading, and update the link references at
   the bottom (`[Unreleased]` compares `vX.Y.Z...HEAD`; add `[X.Y.Z]` pointing at
   `https://github.com/mobilityhub-vn/ocpp-rs/releases/tag/vX.Y.Z`). If any file listed under "Notes for
   downstream copies" changed, say so in the entry.
3. **Check what else mentions the version.** `rust-version` (MSRV) is kept in the root `Cargo.toml`,
   `clippy.toml` and the `msrv` job of `.github/workflows/ci.yml`; change them together or not at all. The
   README's git example names the tag (`tag = "vX.Y.Z"`); the crates.io snippets say `"1.0"` and change
   only for a new major or minor version.
4. **Open the release pull request** against `main`, titled `chore(release): X.Y.Z`. Opening it in draft until
   it is finished is fine.
   The repository is public and a crates.io upload cannot be taken back, so before asking for the merge,
   check what the release adds for secrets and private information:

   ```sh
   gitleaks git --log-opts="--all" .                 # secrets in every commit on every branch
   cargo package --list -p mobilityhub-ocpp-types    # and the other three: the files crates.io receives
   ```

   Then search the tree and the new commits, including their messages and the pull request text, for
   personal names and e-mail addresses, local paths (`/Users/`, `/home/`), and names of projects outside
   this repository. Commits use the author's GitHub noreply address, not a personal one.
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
9. **Publish to crates.io** from the tag, with the owner's crates.io token saved by `cargo login`:

   ```sh
   git switch --detach vX.Y.Z
   pkgs="-p mobilityhub-ocpp-types -p mobilityhub-ocpp-messages -p mobilityhub-ocpp-transport -p mobilityhub-ocpp-cp"
   cargo publish --dry-run $pkgs
   cargo publish $pkgs
   ```

   Cargo publishes them in dependency order and waits for each to appear in the index. This cannot be
   undone: a version can be yanked, not deleted.
10. **Check from outside.** In a scratch project, depend on `mobilityhub-ocpp-transport = "=X.Y.Z"` and, in
    a second run, on `{ git = "https://github.com/mobilityhub-vn/ocpp-rs", tag = "vX.Y.Z" }`, and run
    `cargo check` each time.

There is no release workflow in GitHub Actions. The repository's `GITHUB_TOKEN` does not have
`contents: write`, which is also why the old GitHub Pages deploy of the `docs` job failed with a 403 and was
removed (see the comment in the `docs` job of `.github/workflows/ci.yml`, and #41). Tagging and the
GitHub Release are therefore made by a maintainer with `git` and `gh`, using their own credentials. If the
token's permissions are widened later, a workflow that runs steps 7 and 8 on a pushed `v*` tag can replace
them.

## Publishing to crates.io

1.0.0 exists only as the git tag `v1.0.0`. From 1.0.1 every release is published to crates.io (step 9
above). The names were chosen by the owner on 2026-12-05: `ocpp-types` on crates.io belongs to an
unrelated project (repository `flowionab/ocpp-types`) and `ocpp_rs` to another, so the packages carry the
organization's prefix while the library (import) names stay as they were:

| Directory | Package | Import name |
| --- | --- | --- |
| `crates/ocpp-types` | `mobilityhub-ocpp-types` | `ocpp_types` |
| `crates/ocpp-messages` | `mobilityhub-ocpp-messages` | `ocpp_messages` |
| `crates/ocpp-transport` | `mobilityhub-ocpp-transport` | `ocpp_transport` |
| `crates/ocpp-cp` | `mobilityhub-ocpp-cp` | `ocpp_cp` |
| `crates/ocpp-conformance` | `ocpp-conformance` (`publish = false`) | `ocpp_conformance` |

Each crate's `[lib] name` keeps the import name, so no `use` changes with the package name. Each
published crate carries its own copy of the root `LICENSE`; change them together.

The token is the owner's: a crates.io API token with only the `publish-new` and `publish-update` scopes,
limited to the crate pattern `mobilityhub-ocpp-*`, saved on the publishing machine with `cargo login` (it
lands in `~/.cargo/credentials.toml`). Tokens expire; make a new one on crates.io (Account Settings → API
Tokens) when `cargo publish` reports an expired or missing token. The CI job "Package (crates.io dry run)"
runs `cargo publish --dry-run` on every pull request, so packaging problems show up before a release.

## Downstream copies

A downstream project keeps a vendored copy of `ocpp-types` and parts of `ocpp-messages`, made by a sync
script that copies these files unchanged:

- `crates/ocpp-types/src/lib.rs`, `common.rs`, `error.rs`, `message.rs`, `v16j.rs`
- `crates/ocpp-messages/src/v16j.rs`, `validation.rs`
- `LICENSE`

A change to any of them can break that copy when it is next synced, so call it out in the CHANGELOG entry,
and mention it in the release notes. To see what changed since the last sync, run
`git log --oneline <last-synced-commit>..vX.Y.Z -- crates/ocpp-types/src crates/ocpp-messages/src/v16j.rs crates/ocpp-messages/src/validation.rs`.
