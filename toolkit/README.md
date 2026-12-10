# Craft add-in toolkit

> **DRAFT: the Craft add-in protocol is at major 0 and may change in any way until a design is agreed.**
> Nothing in this toolkit is a stable interface. Build against it to try the idea and tell us what is missing;
> do not ship products on it yet.

Licence: to be decided by the owner; private draft, do not redistribute.

Version: the simulator, schemas and reference match one craft-platform revision, the one recorded in `craft-vendor/VENDORED.md` (in the toolkit zip: `START-HERE.txt`).

An add-in is a separate program SolidCraft starts and talks to over a private channel: it computes, SolidCraft
draws (panels, a ribbon, colours and overlays on bodies). This toolkit is everything needed to write one,
try it without SolidCraft, check it, and package it.

| what | where | for |
|---|---|---|
| **QUICKSTART.md** | `toolkit/QUICKSTART.md` | start here: build, run, check, package, install, troubleshoot |
| **Rust SDK** | `craft-vendor/crates/craft-addin` | `craft_addin::App` (closures and typed commands), the `Addin` trait, `serve()`. The crate docs have a 20-line add-in |
| **`craft-host-sim`** | `craft-vendor/crates/craft-host-sim` | a mock SolidCraft: starts your folder the same way (manifest, trust checks, `local-1` with the token handshake, `stdio-1`, negotiation, watchdog); a line REPL (`call <method> <json>`), scripted scenarios, `package` |
| **`craft-conform`** | same crate | the conformance suite: handshake, auth, framing, every capability against the schemas, errors, cancel, watchdog, shutdown. Text or `--json`; exit codes for CI |
| **Schemas** | `toolkit/schemas/` | the capability JSON Schemas (copies of `capabilities/`, kept in step by `cargo xtask toolkit --check`) |
| **Protocol design (draft)** | `docs/craft/PROTOCOL-DESIGN.md` | where the protocol is heading: use cases, requirements, layers, five open questions, versioning plan |
| **Protocol reference** | `toolkit/PROTOCOL.md` | transport and authentication, framing, failures, every capability; generated from the schemas |
| **Examples** | `toolkit/examples/` | `hello-workspace` (a workspace, a ribbon command, a panel) and `results-overlay` (a scalar field as colours and an overlay with a legend); each passes `craft-conform` in its own test |

Shape of the repository: the crates (the SDK, the simulator, the schemas) are in `crates/` (`craft-vendor/crates/` in the
SolidCraft demo branch); `toolkit/` is the entry point and holds the documents, schemas and examples. Work from the
`toolkit` folder. The examples are workspace members there, so `cargo test --workspace` runs their conformance tests.
Build the mock host with its own command (`cargo build -p craft-host-sim`): cargo 1.99 stops on a single command that
names the simulator together with the examples.

Other languages: the channel is plain frames of JSON (see `PROTOCOL.md`); any language can be an add-in. The SDK is
Rust today. `craft-conform` and `craft-host-sim` work on any folder with an `addin.json` and a program.
