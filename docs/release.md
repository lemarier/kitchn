# Releasing kitchn

kitchn ships as macOS binaries on GitHub releases: one archive for Apple
Silicon (`aarch64-apple-darwin`) and one for Intel (`x86_64-apple-darwin`),
plus `SHA256SUMS`. There is no crates.io or Linux release.
[`install.sh`](../install.sh) installs from the latest published release.

The [release workflow](../.github/workflows/release.yml) runs on a pushed
tag `vX.Y.Z`. It builds both targets on a macOS runner with the locked
dependencies, strips them, packages each as `kitchn-X.Y.Z-<target>.tar.gz`
(the binary, both licenses and the README in a `kitchn-X.Y.Z-<target>/`
folder), writes `SHA256SUMS` and creates a **draft** release. Nothing is
public until you publish the draft. The job fails if the tag is not `v`
followed by the crate version.

## Steps

Examples use `0.3.0`; replace it with the version you are releasing.

1. **Bump the version.** Set `version` under `[workspace.package]` and the
   `kitchn-core` entry under `[workspace.dependencies]` in `Cargo.toml`, run
   `cargo check --workspace` to update `Cargo.lock`, and merge that change
   into `main` through a pull request with `just check` passing.

2. **Dry run.** Run the workflow by hand on `main`:

   ```sh
   gh workflow run release.yml --repo lemarier/kitchn --ref main
   gh run watch --repo lemarier/kitchn
   ```

   It builds, packages and checksums both archives and keeps them as workflow
   artifacts for three days. It creates no release and no tag.

3. **Tag the merged commit** and push only that tag:

   ```sh
   git fetch origin
   git tag -a v0.3.0 -m "kitchn 0.3.0" origin/main
   git push origin v0.3.0
   ```

4. **Check the draft.** When the workflow finishes, the draft is under
   Releases. Download it and install it into a scratch folder:

   ```sh
   dir=$(mktemp -d)
   gh release download v0.3.0 --repo lemarier/kitchn --dir "$dir"
   (cd "$dir" && shasum -a 256 -c SHA256SUMS)
   KITCHN_RELEASE_URL="file://$dir" KITCHN_INSTALL_DIR="$dir/bin" sh install.sh
   "$dir/bin/kitchn" --version
   ```

   On an Apple Silicon Mac you can try the Intel build under Rosetta with
   `arch -x86_64` after unpacking its archive.

5. **Publish.** Edit the generated notes if needed, then publish the draft:

   ```sh
   gh release edit v0.3.0 --repo lemarier/kitchn --draft=false --latest
   ```

   From then on `install.sh` installs 0.3.0 by default.

## When something goes wrong

- **The tag does not match the crate version.** The build fails before
  compiling. Delete the tag (`git push origin :refs/tags/v0.3.0` and
  `git tag -d v0.3.0`), fix the version on `main`, and tag again.
- **A build fails after tagging.** No release is created. Fix the cause on
  `main`, move the tag to the fixed commit (delete it as above, then tag
  again), and push it.
- **The draft is wrong.** Delete the draft
  (`gh release delete v0.3.0 --repo lemarier/kitchn`), delete the tag, and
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
