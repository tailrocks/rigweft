# Releasing

How a console release (`essential-mise-console vX.Y.Z`) and the launcher pin to it are produced. Only maintainers with access to the `release` environment can do this.

## One-time repository provisioning

Before the first release through the generated workflow, an administrator provisions the repository:

- The `release` environment with its required reviewers and the secrets `RELEASE_APP_ID` and `RELEASE_APP_PRIVATE_KEY` for the `velnor-release` GitHub App. The App must be installed on this repository with `contents: write` and `pull requests: write`.
- The two tag rulesets produced by the generator: `velnor-gen --root . release ruleset` prints them, one JSON object per line, for `refs/tags/v*` and `refs/tags/*-v*`. Create each ruleset with one request:

  ```bash
  velnor-gen --root . release ruleset | while IFS= read -r ruleset; do
    printf '%s' "$ruleset" | gh api --method POST repos/tailrocks/rigweft/rulesets --input - || exit 1
  done
  ```

  Check the live tag rulesets against the generated ones with `velnor-gen --root . release ruleset-drift <file>`, where `<file>` is a JSON array of every full live ruleset object returned by `GET repos/tailrocks/rigweft/rulesets/<id>`. The release workflow refuses to continue when the active tag rulesets lack the creation, update, or deletion rules for the tag patterns.

## Overview

| Step | Result | Where |
| --- | --- | --- |
| 1. Release workflow opens or updates the release PR | Version bump and changelog in a pull request | `Release` workflow, `release-pr` job |
| 2. Review and squash-merge the release PR | Version bump and changelog reach `main` | Pull request opened by release-plz (branch `release-plz-...`) |
| 3. Wait for green `CI` on the merge commit | Successful `CI` run on that exact commit | Actions |
| 4. Release workflow tags and publishes | Tag `vX.Y.Z`, attested archive, published GitHub release | `Release` workflow, `tag` → `build` → `publish` jobs |
| 5. Pin the launcher | `bootstrap.sh` points at the new release | PR titled `chore: pin launcher to console vX.Y.Z` |
| 6. Bump `min_console` in config repositories that need it | Older consoles are refused | Your config repositories |

The release workflow runs automatically after `CI` completes on a push to `main`; there is no manual dispatch. Its `gate` job verifies that every required check passed on that exact commit. The `release-pr` job runs `release-plz release-pr` in `git_only` mode and opens or updates the release pull request when commits since the last tag warrant a release. The `tag` job checks with `velnor-ci release preflight` that `release-plz release` would tag the verified commit, then runs `release-plz release` to create the `vX.Y.Z` tag and a draft release as the `velnor-release` App; `release_always = false` makes release-plz do nothing when the verified commit is not a merged release pull request. The build, checksum, attestation, verification and publish jobs then produce the release.

Every push-triggered release job runs only when the verified commit is the current `main` commit (`github.event.workflow_run.head_sha == github.sha`); a later push stops the run before tagging, building, attesting, verifying, or publishing.

The `release-pr` and `tag` jobs use the `release` environment. A maintainer must approve each pending deployment as it appears: on the run page (**Review deployments**), or with `gh api repos/OWNER/REPO/actions/runs/<id>/pending_deployments`.

## 1. Review and merge the release PR

When release-plz opens a release pull request after a push to `main`:

1. Approve the pending `release-pr` deployment if the pull request is not yet open.
2. Review `apps/essential-mise-console/CHANGELOG.md`, and the version bump in `apps/essential-mise-console/Cargo.toml` with its matching `Cargo.lock` update when release-plz changed them. The migration release already has version 0.6.0 in the manifest, so its first release pull request updates the changelog only. The crate is pre-1.0: bump the minor version for a change to the config contract or the console behavior, the patch version for fixes.
3. Wait for `Required` on the release PR.
4. Squash-merge it. Release PRs must be squash-merged so the tag names the verified commit; the release gate refuses a release pull request whose last commit is inside the verified commit.

## 2. Wait for green CI

The release operation releases the exact commit that `CI` verified. Wait for the `CI` run on the merge commit of step 1 to finish green before approving the `tag` deployment. A failed flaky job (for example the visual test `s3_failure_modal_matches_baseline`) can be rerun once; a repeat failure needs a fix first.

Rules while the release run is in progress:

- Do not merge anything to `main` until the run finishes. The run releases one source commit and requires green `CI` on exactly that commit; a merge in the middle makes the released commit ambiguous.
- Approve the `tag` deployment when the run reaches it. Once the tag job succeeds, the macOS build, checksum, attestation, verification and publish jobs proceed without another environment approval.
- If the release fails before publishing, push a new commit or rerun the release workflow; the submitted tag and draft release are recorded in the run summary.

## 3. What the release publishes

The build job runs on `macos-15` and builds `aarch64-apple-darwin` natively with the pinned Rust and `mbx` toolchain. It checks the Mach-O signature and minimum macOS version, packs the archive, and the `sums` job writes `SHA256SUMS` and attests build provenance. The `verify` job verifies both attestations before `publish` publishes the draft release. The release has these assets:

| Asset | Purpose |
| --- | --- |
| `essential-mise-console-aarch64-apple-darwin.tar.gz` | The binary. Its SHA-256 is the launcher pin. |
| `SHA256SUMS` | The archive's checksum list. |

Attestations are stored by GitHub, not published as release assets. Earlier releases also published `*.sbom.json`, a release manifest, and a Cosign `.bundle`; the generated workflow does not produce those files. Verify the published assets with `gh attestation verify` and their digests in `SHA256SUMS`.

## 4. Pin the launcher

`bootstrap.sh` pins one console release with two variables. Until you change them, users keep getting the old console.

1. Download the archive in a clean directory, verify its attestation, and compute the checksum:

   ```bash
   dir="$(mktemp -d)"
   gh release download vX.Y.Z --repo tailrocks/rigweft \
     --pattern 'essential-mise-console-aarch64-apple-darwin.tar.gz' --pattern SHA256SUMS --dir "$dir"
   gh attestation verify "$dir/essential-mise-console-aarch64-apple-darwin.tar.gz" --repo tailrocks/rigweft
   shasum -a 256 "$dir/essential-mise-console-aarch64-apple-darwin.tar.gz"
   grep ' essential-mise-console-aarch64-apple-darwin.tar.gz$' "$dir/SHA256SUMS"
   ```

   Verify that the archive digest from `shasum` matches its entry in `SHA256SUMS`. The attestation command in this step is for releases produced under `tailrocks/rigweft`. For v0.5.1, verify the published signature against the former repository identity using [the instructions for downloading the console](create-your-config.md#3-lint).
2. On a new branch, edit the two lines at the top of `bootstrap.sh`:

   ```bash
   EMC_VERSION='vX.Y.Z'
   EMC_SHA256='<64 hex characters>'
   ```

3. Open a PR titled `chore: pin launcher to console vX.Y.Z`. State in the body that the SHA-256 matches the published `SHA256SUMS` entry and that the attestation verified.
4. Because the launcher runs on Macs, test the change in a disposable VM before you merge:

   ```bash
   VM_NAME=essential-mise-test-stage0 \
     testing/vm/run-test-scenario.sh --bootstrap bootstrap.sh --config OWNER/REPO stage0
   ```

   The VM must be a fresh registered clone; see [VM testing](vm-testing.md).
5. Merge when CI is green. The launcher on `main` is what the public one-liner downloads, so this merge is the moment users move to the new console.

## 5. Bump `min_console` in config repositories

A config repository that uses a feature of the new console should require it. In each such repository, set the header in `config.toml` to the released version and run lint with the new console:

```toml
#: min_console = "X.Y.Z"
```

Consoles older than that stop at setup stage 5 and tell the user to rerun the latest `bootstrap.sh`. See [Bumping `min_console`](config-repo.md#bumping-min_console).

## Repository layout and release-plz bootstrap tag

The Cargo workspace is at the repository root (`Cargo.toml`, `Cargo.lock`); the console crate is the workspace member in `apps/essential-mise-console/`. The test configuration lives in `.config/nextest.toml` at the workspace root. The CI also audits compile-time reads against the committed `.velnor/rust-inputs.lock`; after changing dependencies or compile-time reads, rebuild it with the pinned Velnor helper:

```bash
velnor-ci inputs build -- cargo clippy --workspace --all-targets
velnor-ci inputs build -- cargo build --workspace --all-targets
velnor-ci inputs audit --write
```

release-plz reads the package manifest at the previous release tag. Releases up to `v0.5.1` predate the root workspace, so the one-time `v0.5.2` tag marks a synthetic bootstrap commit based on the `v0.5.1` tree that adds the root workspace so release-plz can read a previous manifest at the root. It is not a published release and is not an ancestor of `main`; it gives release-plz the baseline needed to prepare the first release after the migration (`v0.6.0`). After `v0.6.0` is tagged, all later releases use normal tags on `main`.

## Generated workflows

Everything in `.github/workflows/` is generated by `velnor-gen` from `.velnor/rust-ci.toml`, `.velnor/release.toml`, `.velnor/rust-ci.lock`, `mise.toml`, `mise.lock` and `release-plz.toml`. Never edit a workflow by hand, and do not add custom files to that directory. Generated files also include `.velnor/rust-metadata.json`.

To change CI or release behavior:

1. Edit the Velnor configuration, `mise.toml` or `release-plz.toml`.
2. Pin or update the Velnor helper with `velnor-gen --root . pin-helper <version>` when changing the helper version.
3. Regenerate with the Velnor generator: `velnor-gen --root . generate`. Check that the tree is current with `velnor-gen --root . check`.
4. Commit the configuration change and the regenerated files together. The generator version is pinned in `.velnor/rust-ci.lock`.

If the generated output is wrong, fix the generator upstream in [tailrocks/velnor-new](https://github.com/tailrocks/velnor-new) rather than patching the workflow.
