# SolidCraft 0.60 with the Craft add-in platform (private trial branch)

This branch is SolidCraft 0.60 plus the **Craft add-in platform**: other programs (FieldCraft for
stress and airflow studies is the first) run beside SolidCraft as add-ins, with their own workspace,
ribbon, docked panels, viewport overlays and goals sweeps, talking to the app over a local channel.

> **Draft protocol, major 0. It will change.** The channel, the capability set (`core`, `ui`,
> `design`, `values`, `addin-commands`, `workspace`, `overlay`, `goals`) and the add-in manifest are
> a first prototype, not a stable API. Add-ins built now will need rebuilding, and the design is still
> under review. Do not ship anything against it. Private trial: do not redistribute.

**FieldCraft is included only as a reference add-in. It is extremely far from what it is intended to be, so judge the protocol and the toolkit, not FieldCraft's UI or features.**

Where the protocol is heading (use cases, requirements, layers, the open questions for the app developers):
[`docs/craft/PROTOCOL-DESIGN.md`](docs/craft/PROTOCOL-DESIGN.md).

## Layout

| Path | What |
| --- | --- |
| `crates/ui-egui/src/addins/` | the add-in host in SolidCraft (cargo feature `addins`, off by default) |
| `craft-vendor/` | the Craft platform crates (channel, transport, verify, stdout, add-in SDK, host, testkit, xtask, capability schemas), copied from a private repo at a pinned rev: see `craft-vendor/VENDORED.md` |
| `addins/fieldcraft/` | the FieldCraft add-in's source (its own Cargo workspace): see `addins/fieldcraft/VENDORED.md` |
| `addins/demo/` | what the demo packages add: designs, and the Windows (`windows/`) and macOS (`mac/`) README and launcher; the Windows demo add-ins' manifests |
| `toolkit/` | the add-in toolkit: quickstart, protocol reference, schemas, two example add-ins; its own small workspace on the crates in `craft-vendor/crates/` (SDK `craft-addin`, mock host and conformance suite `craft-host-sim`, `craft-schema`) |
| `docs/craft/PROTOCOL-DESIGN.md` | the protocol design (draft for the app developers): use cases, layers, open questions, versioning plan |
| `tools/` | `revendor-craft.sh`, `revendor-fieldcraft.sh`, `package-craft-win.ps1` (builds and packages the Windows demo), `package-craft-mac.sh` |
| `.github/workflows/craft-mac.yml` | builds and packages the macOS demo on GitHub, only when you push a `craft-mac-*` tag (or start it by hand); it never touches a release |

`craft-vendor/` and `addins/` are excluded from the SolidCraft workspace, so SolidCraft's fmt,
clippy and test runs do not touch them. Nothing in this repository depends on another private
repository: everything the add-in platform needs is in the tree. (FieldCraft still fetches the public
`tangency-labs/solidcraft` v0.57.0 crates and crates.io from GitHub.)

## Build

You need Rust through rustup (`rust-toolchain.toml` pins 1.99.1 and installs it), and on a first build
a lot of time and disk (the app's own `target` is several GB). Windows 10/11 x64 needs the MSVC build
tools; macOS needs the Xcode command-line tools (`xcode-select --install`).

The commands below are the same in cmd, PowerShell and a POSIX shell unless two forms are shown.

SolidCraft with the add-in host (the app is built by the same command on both systems):

    cargo build --release -p solidcraft --features addins
    # Windows: target\release\solidcraft.exe     macOS: target/release/solidcraft

The FieldCraft add-in:

    cd addins/fieldcraft
    cargo build --release -p fieldcraft-addin
    cd ../..
    # Windows: addins\fieldcraft\target\release\fieldcraft-addin.exe     macOS: addins/fieldcraft/target/release/fieldcraft-addin

Tests (each from the repository root; the `cd` lines work in cmd, PowerShell and POSIX shells):

    cargo test -p solidcraft-ui-egui --features addins --lib addins::     # the host (26 tests)
    cd craft-vendor
    cargo test --workspace                                                # channel, transport, verify, host, testkit conformance
    cd ../toolkit
    cargo test --workspace                                                # the two example add-ins, each through the conformance suite
    cd ../addins/fieldcraft
    cargo test -p fieldcraft-addin                                        # the add-in
    cd ../..

### Install an add-in you built

An add-in is a folder with an `addin.json` and its program. SolidCraft looks for add-in folders in
`SOLIDCRAFT_ADDINS` (a path list: `;` on Windows, `:` on macOS), else in an `addins` folder next to
the executable. For FieldCraft, make `addins/fieldcraft/` there. On **Windows**, the exact steps (PowerShell; use a folder under your
profile, not another drive; `addins/fieldcraft` below is this repository's, `$D` your add-ins folder):

    $D = "$env:USERPROFILE\craft-addins\fieldcraft"
    New-Item -ItemType Directory -Force "$D\bin" | Out-Null
    Copy-Item addins\fieldcraft\apps\fieldcraft-addin\addin.json "$D\addin.json"     # already names bin\fieldcraft-addin.exe for Windows x64
    Copy-Item addins\fieldcraft\assets\app-icon\icon.png "$D\icon.png"
    Copy-Item addins\fieldcraft\target\release\fieldcraft-addin.exe "$D\bin\"
    cd craft-vendor
    cargo xtask add-files "$D"                                                            # writes the `files` list (SHA-256 of each file) into addin.json
    cd ..
    $env:SOLIDCRAFT_ADDINS = "$env:USERPROFILE\craft-addins"

`tools\package-craft-win.ps1 -Build` does all of it, builds SolidCraft too and writes the whole demo zip (it also builds
with `--remap-path-prefix` so the programs carry no paths of the build machine). On **macOS**, `tools/package-craft-mac.sh`
does the same for the Apple silicon add-in. Add-ins you build are unsigned: turn on **Preferences > Add-ins >
Developer add-ins**.

## Run demo 5 (no build)

Download from the release **craft-demo-5-0.60.0** of this repository:

- Windows x64: `craft-platform-demo-5.zip`: unzip into a folder under your user folder, for example
  `C:\Users\<you>\craft-demo` (not on another drive: a folder on `D:\` usually inherits write access for other
  accounts and the add-in launch check refuses it; not OneDrive, not a zipped folder), run `Start SolidCraft demo.cmd`.
  It also holds four small demo add-ins (a CAM demo, an Echo add-in and two that show what Preferences > Add-ins says for
  an add-in that cannot run); the macOS zip has FieldCraft only.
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

An add-in is a separate program SolidCraft starts; it computes, SolidCraft draws (a workspace, ribbon
commands, docked panels, colours and overlays on bodies). The toolkit lets you write one in Rust, run it
against a mock SolidCraft without this app, check it for protocol conformance, and package it. It is a
**draft (protocol major 0)**: expect to rebuild.

The toolkit is the `toolkit/` folder (its own Cargo workspace; run cargo from there). Start at
`toolkit/QUICKSTART.md`. The SDK and the mock host are crates in `craft-vendor/crates/`.

| What | Where |
| --- | --- |
| Quickstart: build, run, check, package, install, troubleshoot | `toolkit/QUICKSTART.md` |
| Rust SDK (`craft_addin::App`, 20-line example in the crate docs) | `craft-vendor/crates/craft-addin` |
| Mock host `craft-host-sim` (REPL, scripts, `package`) and the conformance suite `craft-conform` | `craft-vendor/crates/craft-host-sim` |
| Protocol reference (transport, auth, framing, every capability) and the schemas | `toolkit/PROTOCOL.md`, `toolkit/schemas/` |
| Two examples that pass `craft-conform`: `hello-workspace`, `results-overlay` | `toolkit/examples/` |

In short (build the mock host and the examples in two commands: cargo 1.99 stops on one that names both):

    # macOS / Linux
    cd toolkit
    cargo build -p craft-host-sim
    cargo build -p hello-workspace -p results-overlay
    target/debug/craft-host-sim package examples/hello-workspace --exe target/debug/hello-workspace --out ~/addins/hello
    target/debug/craft-conform ~/addins/hello

    # Windows PowerShell
    cd toolkit
    cargo build -p craft-host-sim
    cargo build -p hello-workspace -p results-overlay
    target\debug\craft-host-sim.exe package examples\hello-workspace --exe target\debug\hello-workspace.exe --out "$env:USERPROFILE\addins\hello"
    target\debug\craft-conform.exe "$env:USERPROFILE\addins\hello"

    rem Windows cmd: the same with %USERPROFILE%\addins\hello instead of "$env:USERPROFILE\addins\hello"

(Package under your own profile, not inside this repository: SolidCraft refuses add-in
folders other accounts can write to.) Then point `SOLIDCRAFT_ADDINS` at the folder that holds your add-in
folder and turn on **Preferences > Add-ins > Developer add-ins** (add-ins you build are unsigned).

The toolkit also ships as `craft-toolkit-0.1-draft.zip` on the release `craft-demo-5-0.60.0`: a standalone source
workspace for people who do not need the app. The simulator offers the capability versions of the vendored
schemas, which is what this app offers (a test in `craft-host-sim` keeps the schemas and the version constants the app and
add-ins use equal); the app's host and the simulator share the same crates. **No licence is set for `craft-vendor/`,
`toolkit/` or `docs/craft/`** (private draft, do not redistribute): the `LICENSE-APACHE` and `LICENSE-MIT` files at the
root of this repository are SolidCraft's and do not apply to those folders. FieldCraft (`addins/fieldcraft/`) has its own
`LICENSE-APACHE`, `LICENSE-MIT` and `NOTICE`. Section 6 of the quickstart (running your
add-in in the app) needs the demo build of this branch.

## Known open items (security)

The transport and trust layer had three security reviews; the findings that were fixed are in the commit history. What
remains are nits, none of them a way in for another user or a remote machine, all to be fixed before the protocol is frozen:

- Windows: the file open checks for a link by path and then opens following links (two steps). The folder check that runs
  first closes the gap in practice; the fix is to open the reparse point itself and read its tag from the handle.
- Linux: the program is held through `/proc/self/fd/N` unless it starts with `#!`; it should be held that way only when it
  starts with the ELF magic and fall back to the path otherwise (other binfmt_misc types, no `/proc`).
- Unix: the one-line bootstrap read on the add-in's stdin does not retry after `EINTR`, so a signal at the wrong moment
  ends the add-in with a start-up error.
- Windows: the strict resume of the suspended add-in rejects a thread count other than 1, so a thread injected by security
  software or a debugger makes the launch fail; the detail of that failure should say so.
- There is no test that shows the checked files stay held until the handshake is done (an add-in that opens its own program
  for writing in its hello handler should get a sharing violation).

## Updating the vendored crates

See `craft-vendor/VENDORED.md` and `addins/fieldcraft/VENDORED.md`: both are produced by a script in
`tools/` from a pinned rev of a private repository.
