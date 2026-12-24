# Releasing kitchn

kitchn ships as macOS binaries on GitHub releases: one archive for Apple
Silicon (`aarch64-apple-darwin`) and one for Intel (`x86_64-apple-darwin`),
plus `SHA256SUMS`. There is no crates.io or Linux release.
[`install.sh`](../install.sh) and `kitchn update` install from the latest
published release, and both rely on these file names.

The [release workflow](../.github/workflows/release.yml) runs on a pushed
tag `vX.Y.Z`. It builds both targets on a macOS runner with the locked
dependencies, strips them, packages each as `kitchn-X.Y.Z-<target>.tar.gz`
(the binary, both licenses and the README in a `kitchn-X.Y.Z-<target>/`
folder), writes `SHA256SUMS` and creates a **draft** release. Nothing is
public until you publish the draft. It builds with `KITCHN_BUILD=release`,
which tells `kitchn update` that it may replace the binary; a build without
it is a source build, which `kitchn update` leaves alone. The job fails if
the tag is not `v` followed by the crate version.

## Steps

Examples use `0.0.1`; replace it with the version you are releasing.

1. **Bump the version.** Set `version` under `[workspace.package]` and the
   `kitchn-core` entry under `[workspace.dependencies]` in `Cargo.toml`, run
   `cargo check --workspace` to update `Cargo.lock`. Then run
   `just changelog`: it moves the notes in `changes/` into `CHANGES.md` under
   that version and deletes their files. Read the section it wrote, commit
   both, and merge that change into `main` through a pull request with
   `just check` passing. kitchn is built with `CHANGES.md`, so notes still in
   `changes/` are not in the release.

2. **Dry run.** Run the workflow by hand on `main`, wait for it, and record
   the commit it built:

   ```sh
   gh workflow run release.yml --repo lemarier/kitchn --ref main
   sleep 10   # let the run register
   run=$(gh run list --repo lemarier/kitchn --workflow release.yml \
     --event workflow_dispatch --branch main --limit 1 --json databaseId --jq '.[0].databaseId')
   gh run watch "$run" --repo lemarier/kitchn --exit-status
   sha=$(gh run view "$run" --repo lemarier/kitchn --json headSha --jq .headSha)
   echo "$sha"
   ```

   Check that `$sha` is the version bump you merged. The run builds,
   packages and checksums both archives inside the job and uploads nothing:
   no artifacts, no release, no tag.

3. **Tag the commit the dry run built**, not whatever `main` is now, and push
   only that tag:

   ```sh
   git fetch origin
   git tag -a v0.0.1 -m "kitchn 0.0.1" "$sha"
   git push origin v0.0.1
   ```

4. **Check the draft.** When the workflow finishes, the draft is under
   Releases. Download it and install it into a scratch folder:

   ```sh
   dir=$(mktemp -d)
   gh release download v0.0.1 --repo lemarier/kitchn --dir "$dir"
   (cd "$dir" && shasum -a 256 -c SHA256SUMS)
   KITCHN_RELEASE_URL="file://$dir" KITCHN_INSTALL_DIR="$dir/bin" sh install.sh
   "$dir/bin/kitchn" --version
   ```

   On an Apple Silicon Mac you can try the Intel build under Rosetta with
   `arch -x86_64` after unpacking its archive.

5. **Publish.** Edit the generated notes if needed, then publish the draft:

   ```sh
   gh release edit v0.0.1 --repo lemarier/kitchn --draft=false --latest
   ```

   From then on `install.sh` installs 0.0.1 by default, and `kitchn update`
   finds it.

## When something goes wrong

- **The tag does not match the crate version.** The build fails before
  compiling. Delete the tag (`git push origin :refs/tags/v0.0.1` and
  `git tag -d v0.0.1`), fix the version on `main`, and start again from the
  dry run (step 2).
- **A build fails after tagging.** No release is created. Fix the cause on
  `main`, delete the tag as above, and start again from the dry run (step 2)
  so the new tag names a commit that passed it.
- **The draft is wrong.** Delete the draft
  (`gh release delete v0.0.1 --repo lemarier/kitchn`), delete the tag, and
  start again from step 3. Never replace assets of a published release;
  release a new patch version instead.

## Limits

- The binaries are not signed or notarized. `curl` does not set the
  quarantine attribute, so `install.sh` installs run; an archive downloaded
  through a browser may need `xattr -d com.apple.quarantine kitchn`.
- `SHA256SUMS` comes from the same release as the archives. It catches a
  corrupted or truncated download, not a compromised release.
- Only the Apple Silicon binary runs in CI (`kitchn --version`); the Intel
  binary is cross-compiled and checked only by its architecture.
