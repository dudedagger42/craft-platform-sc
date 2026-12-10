# craft-vendor: the Craft add-in platform crates

These are copies, not forks. Do not edit them here without also changing the source repository
(see "Local changes" below).

- Source: private repository `dudedagger42/craft-platform`, branch `craft/toolkit` (merged from `craft/transport`)
- Rev: `6c9cbe8c48e5de584b813c2e2f079a400359fd1c` on `craft/toolkit` (= `craft/transport` plus the add-in toolkit: `craft-schema`, `craft-host-sim`,
  `craft-addin::App`, `toolkit/`). This is the one revision the toolkit documents, the schemas, the simulator and the
  toolkit zip's `START-HERE.txt` refer to.
  The toolkit itself is not in this folder: `tools/revendor-craft.sh` puts it at `../toolkit/` (its own workspace on these crates)
- Draft protocol, major 0: it will change. See `../CRAFT-README.md`.

What is here: `crates/` (craft-schema, craft-host-sim, craft-channel, craft-transport, craft-verify, craft-stdout, craft-addin,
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

None against the rev above. Fixes found on macOS are made upstream first, in `craft/transport`, then merged into
`craft/toolkit` and re-vendored (`tools/revendor-craft.sh` also copies `toolkit/` to the repository root and the design doc to `docs/craft/`).
