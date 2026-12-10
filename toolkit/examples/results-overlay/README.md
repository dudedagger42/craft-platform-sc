# results-overlay

> DRAFT: the Craft add-in protocol is at major 0 and may change in any way until a design is agreed.

Computes a scalar field (the height, z) on a body the host sends and shows it two ways:

- `values.show`: one value per mesh position; the host colours the body on its analysis ramp and draws the legend.
- `overlay.show`: an arrow on a sample of the triangles along the surface normal, coloured by the same field,
  with its own legend.

Commands (shown in the host's catalog as `results.<name>`): `height-field` (optional `body`) and `clear`.
The panel has "Show height" and "Clear" buttons.

The manifest lists Windows x86_64, macOS aarch64 and x86_64, and Linux x86_64; other platforms (Linux arm64, Windows arm64) are
"not available here" until you add a `platforms` entry for them.

| file | what it is |
|---|---|
| `src/main.rs` | the add-in (`compute` is the pure part, unit-tested) |
| `addin.json` | manifest: `requires` design, values and overlay as well as ui and addin-commands |
| `conform.json` | a scenario: sends a body (`design.bodies`), runs `height-field`, expects `values.show` and `overlay.show` |
| `tests/conform.rs` | builds the program, packages it and requires `craft-conform` to pass |

What to copy for your own result: the shape of `height_field` (find the body, compute, send values, send the
overlay, bind both to `body.revision`) and the `on_notify("design.bodies", ...)` handler that keeps the meshes.

Try it without SolidCraft (from the `toolkit` folder):

(Under your own profile, not in the repository: the launch check refuses folders other accounts can write; `$HOME` is `%USERPROFILE%` on Windows. See QUICKSTART.)

(Binaries in `target/debug`; add `.exe` on Windows.)

```
cargo build -p craft-host-sim
cargo build -p results-overlay
target/debug/craft-host-sim package examples/results-overlay --exe target/debug/results-overlay --out "$HOME/addins/results"
target/debug/craft-host-sim script "$HOME/addins/results" examples/results-overlay/conform.json --dev
```
