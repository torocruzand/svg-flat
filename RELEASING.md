# Releasing svg-flat

The steps a maintainer follows to cut a release. The commands use `0.1.2`
as the example version; substitute the version being released.

The public API was frozen for 0.1.0 (see `CHANGELOG.md`). Every pull
request is checked against that frozen API by the
"API compatibility (informational)" CI job.

## Before releasing

1. Make sure `main` is green: every CI job, including the API
   compatibility job, and the latest weekly verification and nightly fuzz
   runs.
2. Check that the version in `Cargo.toml` matches the newest section of
   `CHANGELOG.md`. Date that heading (`YYYY-MM-DD`) and update the link
   references at the bottom of the changelog:

   ```text
   [Unreleased]: https://github.com/torocruzand/svg-flat/compare/v0.1.2...HEAD
   [0.1.2]: https://github.com/torocruzand/svg-flat/compare/v0.1.0...v0.1.2
   ```
3. Run the definition of done from `AGENTS.md` on a clean checkout of
   `main`, then inspect the package:

   ```sh
   cargo package --list   # src/, tests/, examples/, assets/, Cargo.toml, README, CHANGELOG, SECURITY.md, licenses
   cargo publish --dry-run
   ```

4. Read the rendered README (it is also the crate documentation on
   docs.rs and the crates.io page): images and links use absolute GitHub
   URLs, so check they resolve from `main`.

## Releasing

Run these in order; each one is hard or impossible to undo.

1. **Tag the release** on the final commit of `main`:

   ```sh
   git tag -a v0.1.2 -m "svg-flat 0.1.2"
   git push origin v0.1.2
   ```

2. **Publish to crates.io** (a published version can be yanked but never
   deleted or overwritten):

   ```sh
   cargo publish
   ```

3. **Create the GitHub release** from the tag, with the version's
   changelog section as its notes:

   ```sh
   gh release create v0.1.2 --title "svg-flat 0.1.2" --notes-file <notes.md>
   ```

4. Check that docs.rs built the documentation for every target listed in
   `[package.metadata.docs.rs]` (<https://docs.rs/svg-flat>).

## Pending since the first release

- Switch the API compatibility job from the recorded git baseline
  (`.github/semver-baseline`) to the published crate: replace
  `--baseline-rev "$(cat .github/semver-baseline)"` with
  `--baseline-version 0.1.0` (or drop the flag to compare against the
  latest crates.io release), and delete `.github/semver-baseline`.
- Make the API compatibility job required (remove `continue-on-error`).

## Versioning

Follow semantic versioning: while the version is `0.x`, a breaking change
bumps the minor version (`0.2.0`) and everything else bumps the patch
version.
