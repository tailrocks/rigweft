# Create your config

A config repository holds everything specific to your Mac. Start from the starter in this repository.

Use `OWNER/rigweft-config` as the default name under your own GitHub account or organization. Other names work when you pass the exact repository to `--config`. Use modules to cover different machines or roles in one repository. If you maintain separate setups, use names such as `rigweft-config-personal` and `rigweft-config-work`.

## 1. Copy the starter

```bash
cp -R /path/to/rigweft/templates/config-starter ~/rigweft-config
cd ~/rigweft-config
git init -b main
```

The starter contains a `config.toml` with a repository header, shared settings, a `foundation` base module, an example `terminal` module with one dotfile, and a `PIN-EXCEPTIONS.md` file. See [the contract](config-repo.md) for every field.

## 2. Edit the headers

In `config.toml`, set `name` in the `#:` header; add `#: min_console = "0.2.0"` if your config needs that console or newer. Keep `#: base = true` in `config.foundation.toml`. Start each `config.<name>.toml` you create with a `#: description = "..."` line (and `#: order = <number>` to place it in the list). Write modules as described in [Writing modules](writing-modules.md).

## 3. Lint

Lint needs the console binary. Either use a binary the launcher already cached, or download the release asset and verify it:

```bash
# After a first bootstrap run on this Mac:
emc="$(ls "${XDG_CACHE_HOME:-$HOME/.cache}"/essential-mise/essential-mise-console-v* | grep -v '\.tar\.gz$' | tail -n 1)"

# Or download a release from v0.6.0 onward and verify its GitHub build provenance (Apple silicon):
dir="$(mktemp -d)"
archive=essential-mise-console-aarch64-apple-darwin.tar.gz
version=v0.6.0  # set to the release you want to use
gh release download "$version" --repo tailrocks/rigweft \
  --pattern "$archive" --pattern SHA256SUMS --dir "$dir"
gh attestation verify "$dir/$archive" --repo tailrocks/rigweft
(cd "$dir" && shasum -a 256 -c SHA256SUMS)
tar -xzf "$dir/$archive" -C "$dir"
emc="$dir/essential-mise-console"
```

```
# Historical v0.5.1 release only: download and verify the Cosign signature (Apple silicon):
dir="$(mktemp -d)"
archive=essential-mise-console-aarch64-apple-darwin.tar.gz
gh release download v0.5.1 --repo tailrocks/rigweft \
  --pattern "$archive" --pattern "$archive.bundle" --dir "$dir"
cosign verify-blob --bundle "$dir/$archive.bundle" \
  --certificate-identity https://github.com/donbeave/essential-mise/.github/workflows/binary-release.yml@refs/heads/main \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  "$dir/$archive" &&
  tar -xzf "$dir/$archive" -C "$dir"
emc="$dir/essential-mise-console"
```

The v0.5.1 signature identifies the release workflow at the former repository address, where that release was produced. Releases from v0.6.0 onward are attested by the current `release.yml` workflow and verified with `gh attestation verify`.

Then:

```bash
"$emc" lint --config-dir .
```

Fix every reported problem. Exit code 0 prints `lint: . is valid` and means the repository satisfies the contract. Contributors to the engine can run `cargo run -q -- lint --config-dir <dir>` in `apps/essential-mise-console` instead.

## 4. Publish it privately

```bash
git add -A && git commit -m "feat: initial machine configuration"
gh repo create OWNER/rigweft-config --private --source . --push
```

## 5. Run bootstrap on the Mac

```bash
/bin/bash -c "$(/usr/bin/curl -fsSL https://raw.githubusercontent.com/tailrocks/rigweft/main/bootstrap.sh)" bootstrap --config OWNER/rigweft-config
```

Because the repository is private, stage 4 (repository access) may ask you to sign in through the GitHub CLI that mise provides; see [First Mac setup](first-mac.md).

## Keep secrets out

`.gitignore` must cover `miserc.local.toml` (lint checks this). Do not commit tokens, keys, or account identifiers you consider private; reference them from a secret manager.

## Pin versions

Pin every version that can be pinned and document the rest; see [Pinning](config-repo.md#pinning).
