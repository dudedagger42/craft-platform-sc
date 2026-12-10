# FieldCraft add-in (vendored source)

A copy of the FieldCraft Craft add-in and the FieldCraft crates it links, so a developer with access
to this repository alone can build it.

- Source: private repository `dudedagger42/craft-platform-fc`, branch `craft/addin`
- Rev: `239f65f503b60a79f7496e44fb57033c06f5b2b7`
- Differences from the source: the workspace `members` list is trimmed to the add-in and the 15 crates
  it links (`explicit fcm fcm-step fem fv geometry gpu io lbm lbm-gpu mesh model parallel render solver`),
  and `craft-addin` is a path dependency on `../../craft-vendor` instead of a git dependency.
  `Cargo.lock` is the source's, updated for that one dependency.
- One line of `apps/fieldcraft-addin/src/main.rs`: `values` is required at `design::VALUES_MINOR` (0.1, what its schema says)
  instead of `design::MINOR`; the constant only exists in the vendored `craft-vendor/` crates. The source repository gets the
  same change when it moves to a platform revision that has the constant.
- Still fetched from GitHub when building: FieldCraft depends on the public `tangency-labs/solidcraft`
  repository (tag v0.57.0: geometry, kernel and UI-kit crates) and on crates.io.
- Its own Cargo workspace (excluded from the SolidCraft one); the add-in is its own program.

## Build

    cd addins/fieldcraft
    cargo build --release -p fieldcraft-addin
    cargo test -p fieldcraft-addin

Windows: `target/release/fieldcraft-addin.exe`. macOS (Apple silicon): `target/release/fieldcraft-addin`.
`apps/fieldcraft-addin/addin.json` is the manifest; `.github/workflows/craft-mac.yml` and
`tools/package-craft-mac.sh` show how it is packaged into an add-in folder.

## Re-vendor

    tools/revendor-fieldcraft.sh <path-to-craft-platform-fc-clone> <rev>
