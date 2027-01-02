# Contributing

## Check a change

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
scripts/check-public.py
```

No recorder is needed: the tests run the drivers against simulated ones. `testing/run.sh` also builds the Swift and Kotlin bindings and drives them. It needs macOS, Xcode, a JDK, and the Kotlin compiler. To check the Plaud driver against the firmware of the recorder, see [docs/plaud/firmware.md](docs/plaud/firmware.md).

Write the pull request title as a [Conventional Commit](https://www.conventionalcommits.org), such as `fix(plaud): resume after a lost chunk`. It becomes the commit message, and the changelog and the next version come from it.

## Cache local builds with sccache (optional)

If you have `sccache` installed, run these commands before the checks above. They disable incremental compilation for the current shell so `sccache` can cache Rust builds.

```sh
export RUSTC_WRAPPER=sccache
export CARGO_INCREMENTAL=0
```

After the checks, run `sccache --show-stats` to see cache hits and misses.

## Keep it public

Do not add manufacturer firmware, application packages, keys, serial numbers, account data, or recordings of people. `scripts/check-public.py` looks for them in every pull request.

## Release

All crates share one version. The release workflow keeps a pull request open with the next version and the changelog. It also updates the lock files of `examples/bindings` and `testing/app` there. Merging it publishes the crates to crates.io, creates a tag such as `v0.1.0`, and creates the GitHub release with the changelog. Do not create version tags by hand.

Versions follow [Semantic Versioning as Cargo reads it](https://doc.rust-lang.org/cargo/reference/semver.html):

| Change | Title | From 0.1.0 | From 1.0.0 |
| --- | --- | --- | --- |
| Breaking | `feat!: …`, `fix!: …` | 0.2.0 | 2.0.0 |
| Feature | `feat: …` | 0.1.1 | 1.1.0 |
| Fix | `fix: …` | 0.1.1 | 1.0.1 |

`cargo-semver-checks` compares the public API with the last release, and raises the version when a title missed a breaking change. It does not find every one, so mark those you know. The `_testing` features are not public API.

The `propose` job uses a GitHub App token so CI starts automatically when the job opens or updates a release pull request. The `publish` job uses `GITHUB_TOKEN`.

To set up releases:

1. Install a GitHub App on this repository. Grant it read and write access to **Contents** and **Pull requests**. Leave all other optional permissions disabled.
2. Create an environment named `release`, limited to the `main` branch. Add the App’s client ID as `CLIENT_ID` and its private key in PEM format as `APP_PRIVATE_KEY` under environment secrets.
3. On crates.io, add a trusted publisher to each crate: this repository, the workflow `release.yml`, and the environment `release`. The `publish` job then gets a short-lived token from crates.io, so the repository stores none.

crates.io can only trust a workflow for a crate that exists. Before you merge the first release pull request that contains a new crate, publish that crate by hand with a token that has the `publish-new` scope. Then add its trusted publisher and revoke the token.
