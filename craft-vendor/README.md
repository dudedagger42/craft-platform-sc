# craft-platform

Private. The contract between SolidCraft (the host) and Craft add-ins (FieldCraft first): each
add-in is its own process, started by the host, talking over its stdin/stdout.

| Path | What |
|---|---|
| `crates/craft-channel` | framing, `core@1` messages, failures, negotiation (no I/O runtime; builds for wasm32) |
| `crates/craft-addin` | SDK for add-ins (empty until P07) |
| `crates/craft-addin-host` | host-side supervisor (empty until P14) |
| `crates/craft-addin-testkit` | fake host and conformance runner (empty until P08) |
| `capabilities/` | one JSON Schema per capability major, with fixtures; see its README |
| `profiles/`, `blocks/` | per-app channel profiles and platform block reasons (later items) |
| `xtask` | `cargo xtask layers`, `check-schemas`, `diff-schema`, `ci` |

`cargo xtask ci` runs everything CI would: fmt, clippy (`-D warnings`, no unwrap/expect/panic/indexing
outside tests), tests, the wasm32 build of the channel and SDK, layers, schemas, and the additive
diff against `origin/main`.
