# craft-vendor: the Craft add-in platform crates

These are copies, not forks. Do not edit them here without also changing the source repository
(see "Local changes" below).

- Source: private repository `dudedagger42/craft-platform`, branch `craft/transport`
- Rev: `6f788ba1e02204c09ea27856cc002dc0be5c806e` = `2ce92bd` (one reviewed commit after `9341b9e`: craft-verify
  accepts an OWNER RIGHTS ACE only when the owner is trusted) plus one macOS fix (below)
- Draft protocol, major 0: it will change. See `../CRAFT-README.md`.

What is here: `crates/` (craft-channel, craft-transport, craft-verify, craft-stdout, craft-addin,
craft-addin-host, craft-addin-testkit), `xtask/` (`cargo xtask add-files | sign-files | check-schemas |
diff-schema | layers`), `capabilities/` (the capability schemas), plus the upstream workspace files.
The upstream repository has no licence file; this is a private trial, shared by the owner with SolidCraft
app developers only.

Not here: `fuzz/` (cargo-fuzz targets; needs nightly) and the upstream history.

## Use

This directory is its own Cargo workspace. The SolidCraft workspace excludes it (`exclude` in the root
`Cargo.toml`), so SolidCraft's own fmt, clippy and tests never see it; `crates/ui-egui` depends on
`craft-addin-host` (feature `addins`) and `craft-addin` by path, and `addins/fieldcraft` on `craft-addin`.

    cd craft-vendor
    cargo test --workspace          # channel, transport, verify, host, testkit conformance
    cargo xtask add-files <addin-dir>   # list an add-in folder's files with their SHA-256 in its addin.json

## Re-vendor

    tools/revendor-craft.sh <path-to-craft-platform-clone> <rev>

Then, if a crate's dependencies changed, `cargo update -p craft-addin-host -p craft-addin` in the repository root,
build with `--features addins`, run the tests above, and update the rev here.

## Local changes

None against the rev above. The one change since `2ce92bd` is upstream commit `6f788ba`: a manifest
path with a drive letter, a backslash or a colon is refused on every OS (`discovery::inside`; the first
macOS run found `C:/...` passing as a relative path there). Fixes found on macOS are made upstream
first, in `craft/transport`, then re-vendored.
