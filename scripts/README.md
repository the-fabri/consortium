# Preparing a cstm release

Keep the READMEs focused on current usage. Draft release-specific changes, backup requirements and one-time upgrade steps in `docs/releases/next.md`. When the version is set, rename the draft to `docs/releases/vX.Y.Z.md` and include it in the commit being packaged. Use the matching [release notes](../docs/releases/) for the GitHub release.

Run [Package cstm](../.github/workflows/package.yml) manually on the commit you intend to release. The workflow has read-only repository access. It runs native tests, builds each binary with the lockfile, extracts it from the archive and checks its version. The final job collects five archives, `SHA256SUMS` and a generated Homebrew formula into the `cstm-release` artifact.

1. Check that the run's commit matches the intended tag and that the tag is `v` followed by the version in [Cargo.toml](../Cargo.toml). The cargo-binstall metadata uses that version to locate the archives. Its `--git` mode reads the default branch, so keep that branch on the released version until the next release is ready.
2. Download the artifact from that run into a fresh directory. Verify it with `sha256sum -c SHA256SUMS` or `shasum -a 256 -c SHA256SUMS`.
3. Attach the five archives and `SHA256SUMS` to the matching GitHub release draft. Check the target commit and update the release notes before publishing. Keep the exact filenames and bytes.
4. After publication, put the generated `cstm.rb` in `Formula/cstm.rb` in the separate `the-fabri/homebrew-tap` repository. Review the release URLs and checksums before publishing the tap update. Run `brew install the-fabri/tap/cstm` and `brew test the-fabri/tap/cstm` in a clean environment. Also check the cargo-binstall command in the README.
5. Verify that the release notes, tag, archives and checksums agree. Update the READMEs when installation commands or supported platforms change.

To test a single archive locally, run `cargo build --release --locked`, then `python3 scripts/package.py TARGET` with the host triple from `rustc -vV`. Use Python 3.12 or later. The archive goes into `target/dist/`. Assemble only archives from the same run.

## Publishing updates to crates.io

After the first manual publication, add the GitHub team with
`cargo owner --add github:the-fabri:maintainers cstm` and check `cargo owner --list cstm`.
Keep at least one individual owner. Configure the GitHub environment `crates-io`
for release tags and register `the-fabri/cstm`, workflow `crates-io.yml`, and
environment `crates-io` as a trusted publisher in the crate settings.

For subsequent releases, verify the published GitHub assets first. Run
`gh workflow run crates-io.yml --repo the-fabri/cstm --ref vX.Y.Z` on the matching
release tag. The tag must contain the workflow. Check the publish job for success,
then verify `cargo binstall cstm` in a clean environment. A published crate
version cannot be overwritten.
