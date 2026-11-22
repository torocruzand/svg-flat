# Releasing svg-flat

> [!IMPORTANT]
> **Not done yet.** svg-flat 0.1.0 is prepared but has **not** been
> released: there is no git tag, no GitHub release, nothing on crates.io,
> and the repository is still private. The steps below are for the
> maintainer to run later, after the pre-release audits are finished.

The public API was frozen for 0.1.0 (see `CHANGELOG.md`). From here on,
every pull request is checked against that frozen API by the
"API compatibility (informational)" CI job.

## Before releasing

1. Make sure `main` is green: every CI job, including the API
   compatibility job, and the latest weekly verification and nightly fuzz
   runs.
2. Confirm the version in `Cargo.toml` and the top section of
   `CHANGELOG.md` agree (`0.1.0`), and replace "unreleased" in the
   changelog heading with the release date (`YYYY-MM-DD`), and add link
   references at the bottom of the changelog:

   ```text
   [Unreleased]: https://github.com/torocruzand/svg-flat/compare/v0.1.0...HEAD
   [0.1.0]: https://github.com/torocruzand/svg-flat/releases/tag/v0.1.0
   ```
3. Check the name is still free: `cargo search svg-flat` (it was free on
   2026-11-22).
4. Run the definition of done from `AGENTS.md` on a clean checkout of
   `main`, then inspect the package:

   ```sh
   cargo package --list   # src/, Cargo.toml, README, CHANGELOG, SECURITY.md, licenses
   cargo package          # builds the crate from the packaged tarball
   ```

5. Read the rendered README (it is also the crate documentation on
   docs.rs): the logo and links use absolute GitHub URLs, so they only
   resolve once the repository is public.

## Releasing

Run these in order; each one is hard or impossible to undo.

1. **Make the repository public** (GitHub → Settings → General → Danger
   zone → Change visibility). Do this first so the README images, the
   `repository` link and docs.rs source links work from the start.
2. **Tag the release** on the commit that updates the changelog date:

   ```sh
   git tag -a v0.1.0 -m "svg-flat 0.1.0"
   git push origin v0.1.0
   ```

3. **Publish to crates.io** (a published version can be yanked but never
   deleted or overwritten):

   ```sh
   cargo publish --dry-run
   cargo publish
   ```

4. **Create the GitHub release** from the tag, with the 0.1.0 changelog
   section as its notes:

   ```sh
   gh release create v0.1.0 --title "svg-flat 0.1.0" --notes-file <notes.md>
   ```

5. Check that docs.rs built the documentation
   (<https://docs.rs/svg-flat>).

## After the first release

- Switch the API compatibility job from the recorded git baseline
  (`.github/semver-baseline`) to the published crate: replace
  `--baseline-rev "$(cat .github/semver-baseline)"` with
  `--baseline-version 0.1.0` (or drop the flag to compare against the
  latest crates.io release), and delete `.github/semver-baseline`.
- Make the API compatibility job required (remove `continue-on-error`).
- Follow semantic versioning: while the version is `0.x`, a breaking
  change bumps the minor version (`0.2.0`) and everything else bumps the
  patch version.
