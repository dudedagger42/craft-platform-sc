# hello-workspace

> DRAFT: the Craft add-in protocol is at major 0 and may change in any way until a design is agreed.

The smallest add-in that puts something on SolidCraft's screen: a **Hello** workspace with one ribbon
button (`Greet`) and one docked panel (a name field, a Greet button and two readouts).

The manifest lists Windows x86_64, macOS aarch64 and x86_64, and Linux x86_64; other platforms (Linux arm64, Windows arm64) are
"not available here" until you add a `platforms` entry for them.

| file | what it is |
|---|---|
| `src/main.rs` | the add-in: `craft_addin::App` with one typed command, one panel, one workspace (about 90 lines) |
| `addin.json` | the manifest: id, platforms (one program per OS and CPU), `transports`, `requires`, and the workspace repeated so the host can draw it before the program starts |
| `conform.json` | a scenario for `craft-host-sim script` / `craft-conform --script` |
| `tests/conform.rs` | builds the program, packages it and requires `craft-conform` to pass |

Build, run and package it with the steps in `toolkit/QUICKSTART.md`; in short (from the `toolkit` folder):

(Under your own profile, not in the repository: the launch check refuses folders other accounts can write; `$HOME` is `%USERPROFILE%` on Windows. See QUICKSTART.)

(Binaries in `target/debug`; add `.exe` on Windows.)

```
cargo build -p craft-host-sim
cargo build -p hello-workspace
target/debug/craft-host-sim package examples/hello-workspace --exe target/debug/hello-workspace --out "$HOME/addins/hello"
target/debug/craft-host-sim run "$HOME/addins/hello" --dev
target/debug/craft-conform "$HOME/addins/hello" --script examples/hello-workspace/conform.json
```

Files `package` ships: `addin.json` (with the `files` list it writes), `README.md`, your program at the
path `platforms` names.
