# SolidCraft 0.60 with the Craft add-in platform (private trial branch)

This branch is SolidCraft 0.60 plus the **Craft add-in platform**: other programs (FieldCraft for
stress and airflow studies is the first) run beside SolidCraft as add-ins, with their own workspace,
ribbon, docked panels, viewport overlays and goals sweeps, talking to the app over a local channel.

> **Draft protocol, major 0. It will change.** The channel, the capability set (`core`, `ui`,
> `design`, `values`, `addin-commands`, `workspace`, `overlay`, `goals`) and the add-in manifest are
> a first prototype, not a stable API. Add-ins built now will need rebuilding, and the design is still
> under review. Do not ship anything against it. Private trial: do not redistribute.

## Layout

| Path | What |
| --- | --- |
| `crates/ui-egui/src/addins/` | the add-in host in SolidCraft (cargo feature `addins`, off by default) |
| `craft-vendor/` | the Craft platform crates (channel, transport, verify, stdout, add-in SDK, host, testkit, xtask, capability schemas), copied from a private repo at a pinned rev: see `craft-vendor/VENDORED.md` |
| `addins/fieldcraft/` | the FieldCraft add-in's source (its own Cargo workspace): see `addins/fieldcraft/VENDORED.md` |
| `addins/demo/` | what the demo package adds: designs, the macOS README and launcher |
| `toolkit/` | the add-in toolkit (SDK, mock host, conformance suite, examples, quickstart): coming |
| `tools/` | `revendor-craft.sh`, `revendor-fieldcraft.sh`, `package-craft-mac.sh` |
| `.github/workflows/craft-mac.yml` | builds and packages the macOS demo on GitHub |

`craft-vendor/` and `addins/` are excluded from the SolidCraft workspace, so SolidCraft's fmt,
clippy and test runs do not touch them. Nothing in this repository depends on another private
repository: everything the add-in platform needs is in the tree. (FieldCraft still fetches the public
`tangency-labs/solidcraft` v0.57.0 crates and crates.io from GitHub.)

## Build

You need Rust through rustup (`rust-toolchain.toml` pins 1.99.1 and installs it), and on a first build
a lot of time and disk (the app's own `target` is several GB). Windows 10/11 x64 needs the MSVC build
tools; macOS needs the Xcode command-line tools (`xcode-select --install`).

SolidCraft with the add-in host (the app is built by the same command on both systems):

    cargo build --release -p solidcraft --features addins
    # Windows: target\release\solidcraft.exe     macOS: target/release/solidcraft

The FieldCraft add-in:

    cd addins/fieldcraft
    cargo build --release -p fieldcraft-addin
    # Windows: target\release\fieldcraft-addin.exe     macOS: target/release/fieldcraft-addin

Tests:

    cargo test -p solidcraft-ui-egui --features addins --lib addins::     # the host (26 tests)
    (cd craft-vendor && cargo test --workspace)                           # channel, transport, verify, host, testkit conformance
    (cd addins/fieldcraft && cargo test -p fieldcraft-addin)              # the add-in

### Install an add-in you built

An add-in is a folder with an `addin.json` and its program. SolidCraft looks for add-in folders in
`SOLIDCRAFT_ADDINS` (a path list: `;` on Windows, `:` on macOS), else in an `addins` folder next to
the executable. For FieldCraft, make `addins/fieldcraft/` there with `addin.json`
(from `addins/fieldcraft/apps/fieldcraft-addin/addin.json`, with `platforms` naming your build, and the
`files` list from `cd craft-vendor && cargo xtask add-files <addin folder>`), `icon.png` and `bin/`.
`tools/package-craft-mac.sh` does exactly this for macOS; the demo zip below has it done.
Add-ins you build are unsigned: turn on **Preferences > Add-ins > Developer add-ins**.

## Run demo 5 (no build)

Download from the release **craft-demo-5-0.60.0** of this repository:

- Windows x64: `craft-platform-demo-5.zip`: unzip into a normal folder (not OneDrive, not a zipped
  folder), run `Start SolidCraft demo.cmd`.
- macOS Apple silicon: `craft-platform-demo-5-macos-arm64.zip` (unsigned): `xattr -dr com.apple.quarantine`
  on the unzipped folder, run `Start SolidCraft demo.command`. Details in its `README-mac.txt`.

Both start an isolated SolidCraft: the launcher sets `SOLIDCRAFT_SETTINGS_DIR` and
`SOLIDCRAFT_RECOVERY_DIR` (and the add-in folder, `SOLIDCRAFT_ADDINS`) to folders inside the demo's
`data/`, so your installed SolidCraft's settings and recovery files are not touched. To launch your own
build the same way, set those variables before running it. The demo turns **Developer add-ins** on
(`data/settings/addins.json`: `{"developer_addins": true}`) because its add-ins are unsigned; with
the switch off, unsigned add-ins do not start. After replacing an add-in's files use "Forget pin" on
its card in Preferences > Add-ins.

Then open a design from `designs/`, choose the FieldCraft workspace from the workspace menu: Stress and
Airflow studies, streamlines and vectors in the viewport, and the Goals sweep (`bracket-goals`,
`duct-goals`).

## Build your own add-in

*(placeholder: the toolkit lands in `toolkit/`; start at `toolkit/QUICKSTART.md` once it is there.)*

## Updating the vendored crates

See `craft-vendor/VENDORED.md` and `addins/fieldcraft/VENDORED.md`: both are produced by a script in
`tools/` from a pinned rev of a private repository.
