# craft-platform

Private. The contract between a host (SolidCraft) and Craft add-ins (FieldCraft first): each add-in is its
own process, started and supervised by the host, talking over a per-launch authenticated channel (a private
named pipe on Windows, a Unix socket elsewhere; `stdio-1` for development). The protocol is a draft (major 0).

| Path | What |
|---|---|
| `crates/craft-channel` | framing, `core@1` messages, every capability's message types, failures, negotiation (no I/O runtime; builds for wasm32) |
| `crates/craft-transport` | the `local-1` transport: per-launch endpoint, owner-only access, token handshake, peer checks |
| `crates/craft-verify` | the launch check: manifest, pins, the files list, folder permissions |
| `crates/craft-stdout` | keeps stray prints off the channel |
| `crates/craft-schema` | the capability schemas as data, and the validator for the restricted JSON Schema dialect |
| `crates/craft-addin` | SDK for add-ins (`App`, typed commands, `serve()`) |
| `crates/craft-addin-host` | host-side supervisor: discovery, trust, launching, the connection |
| `crates/craft-addin-testkit` | fake host, sample add-ins and the conformance tests |
| `crates/craft-host-sim` | the mock host: REPL, scripted scenarios, `package`, and the `craft-conform` conformance command |
| `capabilities/` | one JSON Schema per capability major, with fixtures; see its README |
| `toolkit/` | the add-in toolkit for outside developers: quickstart, protocol reference, schemas, two example add-ins |
| `docs/PROTOCOL-DESIGN.md` | the protocol design: use cases, requirements, layers, open questions, versioning plan |
| `blocks/`, `profiles/` | reserved for per-app channel profiles and platform block reasons (not used yet) |
| `xtask` | `cargo xtask layers`, `check-schemas`, `diff-schema`, `toolkit`, `ci` |

`cargo xtask ci` runs everything CI would: fmt, clippy (`-D warnings`, no unwrap/expect/panic/indexing
outside tests), tests, the wasm32 build of the channel and SDK, layers, schemas, and the additive
diff against `origin/main`.
