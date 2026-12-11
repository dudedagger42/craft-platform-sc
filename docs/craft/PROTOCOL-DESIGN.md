# Craft protocol: design (draft for app developers)

December 2026. A written design; no code was changed for it.

Why this exists. The add-in protocol was built first as a working prototype and now needs a proper
design pass before more apps build on it. This document is that pass: use cases, requirements,
layers, the questions that were open and the positions taken on them, and a versioning plan. What is
built today (framed JSON messages plus binary buffers over a per-launch authenticated named pipe or
Unix socket, versioned additive capabilities, a host-drawn described UI, the demo 5 build) is the
**reference prototype**. It is evidence for what works, not the answer. Nothing in it is frozen
except the framing and `core@1`, and section 5 says what may freeze next and on what conditions.

Where to look in the code: the Craft platform crates (`craft-vendor/crates/` in the SolidCraft demo
branch; `crates/` in the toolkit zip: `craft-channel`, `craft-transport`, `craft-addin`,
`craft-addin-host`, `craft-host-sim`), the capability schemas (`toolkit/schemas/`) and the protocol
reference (`toolkit/PROTOCOL.md`, whose section 2 summarises the transport and authentication
design). In the SolidCraft branch: the add-in host in `crates/ui-egui/src/addins.rs`, the MCP
command search in `crates/mcp/src/find.rs`, the plugin shader checker in
`crates/craft-plugin/src/shader.rs`, and the document blob and newer-file handling in
`crates/doc/src/{blob,newer_file}.rs`. The design of the transport and authentication, of the
workspace model and of the results / goals prototype lives in internal notes that are not part of
this repository; what matters from them is restated where it is used below. CamCraft and PCBCraft
were not examined for this document; what is said about them is an assumption taken from
SolidCraft's own RFCs about those apps, and is marked as one.

Words: **host** = the program that owns the window and the document (SolidCraft today).
**add-in** = a Craft app's headless program running under a host. **peer** = either end.
**capability** = a small versioned interface, `name@major.minor`. **command** = a named action
with a parameter schema and a result schema.

Decisions already taken by the project owner, which this document treats as fixed:

- D2: the MCP server must work for each layer. Every layer is commandable by agents.
- D3: SolidCraft's shaders should work with the other apps, but if another app needs a shader for
  something like streamlines it should be able to overlay.
- D5: SolidCraft as an add-in inside the other apps: yes in principle, as a cut-down SolidCraft;
  on hold now because SolidCraft is large.
- Earlier: one process per add-in; every add-in is a full workspace; add-ins install and update on
  their own; maintainers get as little extra work as possible.

---

## 1. Use cases and requirements

### 1.1 Use cases

**U1. FieldCraft study with goals (built, demo 5).** Open the FieldCraft workspace, pick fixed
faces and a load, solve, see the von Mises map and streamlines, sweep a parameter against a goal,
apply the best value. Needs: body meshes with persistent face names, selection, long cancellable
work, per-vertex fields, line and glyph result geometry, the design's parameters, trial bodies
that never touch the real design, a study that survives save, reopen and a killed add-in.

**U2. CamCraft toolpaths and simulation (assumption, from RFC 0015 section 7).** Setups,
operations, tools, a toolpath per operation (hundreds of thousands of moves), stock simulation
with a time slider, collision marks, post to G-code. Needs beyond U1: exact geometry or finer
meshes than the display mesh, a tree and tables with many rows, a timeline scrubber driven at
frame rate, stock as a changing mesh, big results kept with the design (a toolpath is expensive
and users expect it to be there on reopen), file export through a post processor, a tool library
that is shared across designs.

**U3. PCBCraft board in an enclosure (assumption, from RFC 0001).** A board is designed in
PCBCraft; its 3D body sits in a SolidCraft enclosure; the outline and mounting holes go back as a
proposal. Editing copper is a 2D editor the host has no widgets for. Needs: a linked external
document, a round trip of an exchange file, and for in-host editing a **full UI** surface (the
add-in draws its own 2D view).

**U4. An agent drives a study.** "Check this bracket at 1 kN and make the arm as thin as stays
under 100 MPa." The agent, connected to SolidCraft's MCP server, finds FieldCraft's commands,
sets supports by face reference, runs the solve, reads numbers (not pixels), runs the sweep,
applies the result. Needs: add-in commands in the same catalogue as SolidCraft's, with schemas;
state readable as data; long calls with progress, cancel and "still running"; no step that only
exists as a click.

**U5. A script or CI run.** `solidcraft-cli run study.json --in bracket.solidcraft` in a headless
job: start the add-in, replay commands, assert on results, write a report. Also the app
maintainer's own CI: run the add-in against a fake host (`craft-host-sim script`, `craft-conform`
exist). Needs: no window, deterministic commands, exit codes from the failure classes, no dialogs
(file targets given as arguments inside an allowed folder).

**U6. The same app standalone.** FieldCraft, CamCraft and PCBCraft keep their own windows. The
study or job made in the host opens there ("Open in FieldCraft") and comes back.

### 1.2 Functional requirements

| # | Requirement | From |
|---|---|---|
| F1 | One command layer per program: every user action that changes study or design state is a command with a schema. UI, scripts and agents call the same commands. | U4, U5, D2 |
| F2 | The host's catalogue lists each running or installed add-in's commands as `<addin>.<name>`; an agent reaches them through the host's MCP server with no extra connection. | U4, D2 |
| F3 | An add-in can run host commands it was granted (read geometry, change a parameter, add a body), inside one undoable transaction bound to a document revision. | U1 (apply best), U2, U3 |
| F4 | State is readable as data: study contents, results, job status. Not only as UI snapshots. | U4, U5 |
| F5 | Design data to the add-in: meshes with persistent face ids, and later exact geometry; selection; parameters; change notices with revisions. | U1-U3 |
| F6 | Results to the host: fields on meshes, lines, glyphs, meshes of the add-in's own (stock, board), time-varying sets. | U1, U2 |
| F7 | Two UI modes: **described** (host draws from a description) and **full** (the add-in draws a surface the host places). | U1 vs U2/U3 |
| F8 | The host's renderer and shaders are usable for add-in content; an add-in can add its own overlay shader, sandboxed. | D3 |
| F9 | Add-in data is saved with the design, versioned by the add-in, kept intact when the add-in is missing. Exports go through the host. | U1, U2, Q4 |
| F10 | Long work: progress, cancel, keeps running when the workspace is left, result kept. | U1, U2 |
| F11 | Lifecycle: start on first use, stop when idle, restart after a crash without losing the study. | U1, U2 |
| F12 | Either end can be the host of a session (roles, not program names), so a later "SolidCraft inside CamCraft" is a new profile, not a new protocol. | D5 |
| F13 | The host tells each add-in its look: locale, theme tokens (colours, spacing, type), units and text scale, pushed at hello and again on every change (`look@0`). Add-in-side text, any full-UI surface and any file the add-in exports for display follow it. | N9 |

### 1.3 Non-functional requirements

| # | Requirement | Target |
|---|---|---|
| N1 | **Compatibility across versions.** An add-in released against capability `x@1.3` works with every host that serves `x@1.n`, n >= 3, and the reverse for hosts. Checked by machine: additive schema diff, behaviour fixtures, previously released add-in binaries run against each new host. | no break inside a major, ever |
| N2 | **Saved data outlives both programs.** A design saved with add-in data opens in a host without the add-in, in an older add-in, and in a newer one, without loss. | section 3, Q4 |
| N3 | **Security.** The host is never made to do more than the add-in's manifest grants; an add-in cannot crash, hang or exhaust the host; nothing reachable from the network or another user. A native add-in still runs with the user's rights: this is crash isolation plus scoping, not a sandbox (`toolkit/PROTOCOL.md` section 2). Shaders from add-ins are sandboxed for real (they run in the host's GPU process). | as the transport design |
| N4 | **Performance.** Handshake under 20 ms on top of process start (measured 16-18 ms on the prototype). A described-UI intent round trip under one frame at 60 Hz for small panels. A 1 M triangle mesh or a 2 M point result crosses in under 100 ms. A full-UI surface reaches 60 fps at 4K without a CPU copy per frame (this is the only item that needs GPU sharing). | measured in the conformance kit |
| N5 | **Platforms.** Desktop first (Windows, Linux, macOS). The contract must not assume a process, a pipe or a filesystem: web (wasm worker), Android and VR hosts get a transport binding later, not a second protocol. `craft-channel` already builds for wasm32 and has no I/O. | no desktop-only concept above the transport layer |
| N6 | **Developer experience.** An add-in author needs the schemas, one SDK crate, a simulator and a conformance command, and nothing from SolidCraft's source tree. Any language can implement it from the schema files. A maintainer's steady-state work is: review a thin crate, bump an SDK pin, cut releases. | `toolkit/QUICKSTART.md` stays under an hour |
| N7 | **Debuggable.** Every message is loggable as text; a session can be recorded and replayed against either end. | the reason control messages are JSON |
| N8 | **Does not depend on agents.** Nothing in the protocol exists only for agents, and nothing needs an agent to work (section 3, Q1). | - |
| N9 | **UI consistency.** The UI must stay consistent across all Craft apps, with SolidCraft as the reference: when SolidCraft's language, theme, units or UI conventions change, the change propagates to every add-in and app. Per layer: described-UI add-ins get it for free (the host draws); add-in-side text and full-UI surfaces follow `look@0`; full-UI apps use the shared ui-kit and theme tokens, and take strings from the shared locale keys where they overlap. | a SolidCraft language, theme or units change needs no add-in release for described UI, and only a rebuild against the new kit for full UI |

---

## 2. Architecture

Ten layers. Each owns one thing and knows nothing about the layers above it. The last column is
where an agent, a script or MCP attaches.

| # | Layer | Owns | Prototype today | Agent / MCP attach point |
|---|---|---|---|---|
| L0 | Transport | An ordered, reliable byte stream between two peers and the peer's identity. | `craft-transport` (`local-1`: two named pipes or a Unix socket per launch), `stdio-1`, in-process `pair.rs` | none (agents never open the channel) |
| L1 | Framing | Message frames and bulk buffer frames, size limits. | `frame.rs`, `outbox.rs`: 4 frame kinds, `Limits` | none |
| L2 | Envelope | request / response / notify, ids, cancel, progress, the failure model. | `message.rs` (`Envelope`, `Failure`) | 1:1 mapping to JSON-RPC, so to MCP (2.3) |
| L3 | Session | Hello, authentication, negotiation, roles, liveness, shutdown. | `core@1.1`, `auth.rs`, `negotiate.rs`, watchdog | - |
| L4 | Capability model | What a capability is, versions, additive rules, profiles, grants. | `capabilities/README.md`, `xtask diff-schema`, `grant.rs` | an agent's rights = the caller's grants |
| L5 | **Command layer** | The catalogue: every action of every peer as a command with schemas. | `addin-commands@0` (list, run); host commands not reachable from add-ins | **the main attach point**: host MCP `find_commands` / `call_command` |
| L6 | UI | Described mode (`workspace`, `ui`) and full mode (`surface`). | `workspace@0`, `ui@0`; no full mode | agent presenter of `ui` (read a panel as data); never required |
| L7 | Rendering | What the add-in puts in the viewport: data the host draws, host looks, add-in overlay shaders. | `values@0`, `overlay@0` | results readable as numbers through commands; pictures through the host's `look` |
| L8 | Data and files | Design data in, add-in data saved in the design, caches, exports. | `design@0` (JSON meshes); `CRAFT_DATA_DIR`; no storage, no exports | file targets from the caller's allowed folders |
| L9 | Lifecycle and errors | Install, trust, start, idle stop, restart, platform blocks; failure classes end to end. | manifest, pins, `trust.rs`, run policies, Block / Refusal / Stopped / Defect | platform commands (`addins.*`) in the same catalogue |

### 2.1 L0 Transport

Keep `local-1` as built (per-launch endpoint, owner-only access, token passed
on stdin, peer PID check). Keep `stdio-1` as the developer transport (the simulator falls back to it; SolidCraft launches the first transport an add-in lists and does not retry). The rule that makes other
platforms possible: **a transport binding provides a byte stream (or whole frames) and a peer
identity, nothing else.** Planned bindings, none designed in detail here:

- `worker-1` (web): frames as `postMessage` array buffers between the host page and a wasm worker.
  Identity is the origin of the script the host loaded. No process, no files.
- `inproc-1` (Android, VR, tests): the pair in `pair.rs` with the add-in linked as a library or a
  wasm module. Same frames.
- `attach-1` (a running standalone app connects to a running host): later.
- A remote solver is a different design (TLS, accounts) and out of scope.

Bulk data has one optional fast path at this layer: a **shared-memory buffer** (L1). It is an
optimisation a transport may offer, never something a capability depends on.

### 2.2 L1 Framing

Keep: `kind: u8, len: u32 LE, payload`; kinds 1 message (UTF-8 JSON), 2 buffer begin, 3 buffer
chunk, 4 buffer abort; limits announced in hello and checked from the header alone
(`frame.rs`). This answers the usual question "why JSON and not a binary short form": control
messages are small, schema-checked and readable in a log, so JSON; bulk data never goes through
JSON. That answer is only true once the bulk actually uses buffers, which it does not today
(`design.bodies`, `values.show` and `overlay.show` carry arrays inline; `capabilities/design/0.json`
says so). Changes:

1. **Typed buffer references.** A JSON field that stands for bulk data is
   `{"buffer": <id>, "dtype": "f32|f64|u32|u8", "count": n, "stride": k}`, little-endian, the
   buffer sent before the message that names it. One `$defs` entry (`BufferRef`) in a shared types
   file. Every array over about 4 KiB moves to it before its capability reaches major 1.
2. **Shared-memory buffers (optional, negotiated in hello).** A fifth frame kind "buffer by
   region": `id, length, region name, offset`. The sender writes into a host-created region and
   sends only the reference. Removes the copy through the pipe for meshes and CPU-frame surfaces.
   Draft only; needs measurements first (a pipe moves about 1-2 GB/s, which already meets N4 for
   meshes).
3. No compression, no encryption, no message-level MAC: the stream is local and authenticated at
   the session (`toolkit/PROTOCOL.md` section 2).

### 2.3 L2 Envelope

Keep the three kinds and the `Failure` object (class, stable code, message, remedy). Changes:

1. **Requests in both directions.** Today the add-in may only notify the host (and answer); the
   host's `read_loop` serves nothing but `core.ping` (`connection.rs`, `Incoming` has no request
   variant). The envelope already allows requests both ways; the host side must serve them. Needed
   for F3 (host commands), storage and exports. Ids are unique per sender.
2. **Cancel and progress are symmetric.** `core.cancel {request}` and `core.progress {request,...}`
   work for a request in either direction (a host command an add-in asked for can be slow too).
3. **A deadline hint** `timeout_ms` on requests (optional), so a peer can refuse early.
4. **Stated mapping to JSON-RPC 2.0 / MCP**, so nobody has to invent one per app:

   | Craft | JSON-RPC / MCP |
   |---|---|
   | request `{id, method, params}` | request |
   | response `result` | result |
   | response `error` (Failure) | for MCP tool calls: a tool result with `isError: true` and the Failure as structured content (class, code, message, remedy); `core.unknown_method` and `core.bad_params` map to JSON-RPC -32601 / -32602 |
   | notify | notification |
   | `core.progress` | `notifications/progress` |
   | `core.cancel` | `notifications/cancelled` |

   We do **not** switch the wire to JSON-RPC: the `kind` field and the Failure classes carry more
   than JSON-RPC's error object, and the framing differs anyway. The mapping is what matters.

### 2.4 L3 Session

Keep: `core.hello` / answer / `core.ready`, HMAC challenge-response on `local-1`, handshake limits,
ping watchdog, exit on end of stream. Change (additive, `core@1.2`): **roles instead of program
names.**

- Today the host sends `offers` and the add-in answers `requires` / `optional`
  (`HostHello`, `AddinHello` in `message.rs`). That hard-codes "the host provides everything".
- New optional fields: each peer lists what it **provides** and what it **uses**. A capability has
  two roles, *provider* and *consumer* (2.5). In today's session SolidCraft provides `design`,
  `storage`, `files`, `render`; the add-in provides `commands`, `ui`, `workspace`; `commands` is
  provided by both.
- The peer that started the session is the **session host**: it owns the window, the document and
  the grants. That is a session property, not a property of SolidCraft.

This is the whole cost of symmetry at this layer (section 3, Q5).

### 2.5 L4 Capability model

Keep: `name@major.minor`; one JSON Schema file per major in the restricted dialect; a major only
grows; drafts are major 0; `diff-schema --strict` holds drafts to the additive rule unless waived;
receivers ignore unknown fields; an app's profile lists the versions it uses; the manifest is the
ceiling of what an add-in may ask for (`grant.rs`). Changes:

1. **Direction in the schema.** `toolkit/PROTOCOL.md` section 5 says "Direction is not part of
   the schemas". Add `x-craft.methods: {"<name>": {"kind": "request|notify", "from":
   "provider|consumer"}}`. The generator, the simulator and both dispatch tables read it. This is
   what lets a capability be served by either program.
2. **A shared types file** `capabilities/types/1.json` (`BufferRef`, `BodyRef`, `FaceRef`,
   `Quantity {value, unit}`, `Vec3`, `Revision`, `Failure`). Today `$ref` cannot cross files, so
   `Body` was copied by hand into `goals/0.json`. Keep the one-file-per-capability rule for
   readers and let `xtask` bundle the shared `$defs` into each file, checked for drift.
3. **Behaviour, not only shape.** Each capability at major 1 has a written semantics page
   (ordering, what a revision mismatch does, what survives a restart) and conformance scenarios
   in `craft-conform`. A schema alone does not make two implementations compatible.
4. **Grants are named in the capability**, not ad hoc: `commands` groups (`design.read`,
   `design.write`, `parameters.write`), storage quota, export kinds, shader kinds. Shown at
   install, enforced by the host at dispatch.

### 2.6 L5 Command layer (the centre of the design)

One capability, **`commands`**, replaces `addin-commands@0` and the unbuilt host-side `commands`.
It is symmetric: whoever provides it publishes a catalogue and runs commands from it.

```
commands.list     consumer -> provider   -> { commands: [CommandSpec], revision }
commands.changed  provider -> consumer   notify (the catalogue or an enabled state changed)
commands.run      consumer -> provider   { name, params, document?, origin? } -> result | Failure

CommandSpec {
  name, title, description,
  params:  <JSON Schema, craft dialect>,      // already in addin-commands@0
  result:  <JSON Schema, craft dialect>,      // new: agents and scripts need to know what comes back
  effect:  "read" | "study" | "design" | "export",   // new: what it may change
  cancellable, long,                           // long = runs as a job, survives leaving the workspace
  enabled: { ok: bool, reason? },              // new: disabled-with-reason is data, not a grey button
  placements: [ ... ]                          // ribbon / menu hints; the workspace layout refers to names
}
```

Rules:

1. **Every state change is a command.** A `ui` action node names a command and its parameters; a
   field edit in a panel is `study.set {path, value}` or a specific command. The add-in may keep
   its handler code as it is; the contract is that nothing can be done through `ui.intent` that
   cannot be done through `commands.run`. This is what makes F1 true and is the answer to "are
   agents a bubble": the same layer serves the ribbon, a script and an agent.
2. **State is read through commands too** (`effect: "read"`): `study.get`, `results.summary`,
   `results.probe {point}`, `jobs.list`. Results an agent or a CI job needs are numbers with units
   in a declared result schema, never something to scrape from a snapshot.
3. **The host merges catalogues.** An add-in command `solve` of add-in `fieldcraft` is
   `fieldcraft.solve` in the host's command registry, with its schema. SolidCraft's MCP server
   already exposes the whole registry through two tools, `find_commands` and `call_command`
   (`crates/mcp/src/find.rs` takes a list of `CommandSpec`s and checks parameters against the
   schema before running). Add-in commands become rows in that list. An agent does not need a
   second MCP server, a second connection or new tools.
4. **Known before the add-in runs.** The manifest carries a generated copy of the catalogue, as
   it already does for `workspaces` (the workspace model). `find_commands` can list
   `fieldcraft.*` with the add-in stopped; `call_command` starts it (the same launch-on-first-use
   path as opening the workspace). A test in the add-in's CI fails when the copy differs.
5. **Host commands for add-ins** are the same capability in the other direction: the add-in is
   the consumer, the host the provider, filtered by the add-in's granted groups. A write runs in
   one transaction bound to `{document, revision}`, is one undo step labelled with the add-in's
   name, and is refused if the revision moved.
6. **`origin`** (`ui`, `script`, `agent`) is passed for logging and undo labels only. A command
   must not behave differently by origin; conformance checks a sample.
7. **Platform commands** (`addins.list`, `addins.start`, `addins.stop`, `addins.status`,
   `addins.enable`) are ordinary host commands. That is "MCP for the platform layer".

How an agent reaches each layer (D2), concretely:

| Layer | Through | Example |
|---|---|---|
| SolidCraft | SolidCraft MCP, as today | `call_command {"id": "solid.box", ...}` |
| An add-in under SolidCraft | SolidCraft MCP, same two tools | `find_commands {"query": "fieldcraft stress"}` then `call_command {"id": "fieldcraft.solve", "params": {...}}` |
| The platform | SolidCraft MCP | `call_command {"id": "addins.status"}` |
| An app standalone (no SolidCraft) | the app's own MCP server over the **same catalogue**. The SDK can generate one: `craft-addin` already holds the command table (`app.rs` `command(...)`), so `<app>-addin --mcp` serving `tools/list` / `tools/call` from it is a thin adapter using the mapping in 2.3. | FieldCraft in CI without SolidCraft |
| A script / CI | `solidcraft-cli run` with add-in commands in the replay file; or `craft-host-sim script` against the add-in alone | U5 |

Long calls: MCP clients time out. The host's MCP server already has the pattern (`still running:`
then `pending`); add-in jobs use it unchanged because they are host commands from the agent's side.

### 2.7 L6 UI modes

**Described mode** (built): the add-in declares workspaces (ribbon tabs of command names, docked
panels) and sends panel trees in a pinned node vocabulary; the host draws with its own widgets and
sends intents back with sequence numbers (`workspace@0`, `ui@0`). Keep. It is what gives a native
look, every presenter (desktop, touch, VR, agent, test) from one implementation, and no way to
pass as host UI. Missing nodes that U1 and U2 already hit: table
with many rows (virtualised: the host asks for row ranges), tree with icons and drag order, chart,
switch, slider / timeline scrubber, tabs. These are vocabulary growth, reviewed with the SolidCraft UI maintainers.

**Full mode** (not built; needed for U3 and probably parts of U2): the add-in owns the pixels of a
rectangle the host places. New capability `surface@0`, three steps of increasing cost:

| Step | What crosses | When |
|---|---|---|
| S1 draw list | The add-in sends a retained 2D display list (paths, text runs, images, transforms) and gets input events; the host rasterises with its own renderer. Works on every platform, including web. Fits a PCB layout or a schematic view; not a 3D CAM simulation. | first |
| S2 CPU frames | The add-in renders and shares frames through a shared-memory buffer (L1). SolidCraft's plugin `screen@0.1` already draws "a plugin's latest frame" (`crates/craft-plugin/src/shader.rs`, `ShaderKind::Screen`), so the host half has a precedent. Fine up to about 1080p at 30-60 fps. | second |
| S3 GPU texture | A shared texture handle per frame (DXGI shared handle / NT handle, IOSurface, dma-buf) composited by the host. The only way to meet N4 at 4K. Per-platform, driver-sensitive, impossible on web. | later, optional, behind the same `surface` messages |

Rules for full mode: a surface lives only inside a panel or the central view area the add-in's
workspace declared; never over host chrome, dialogs or another add-in; the host draws a thin
labelled frame it controls; input is forwarded as events (pointer, keys, text, scale factor,
focus), and host shortcuts win. Everything that changes state still goes through commands (2.6
rule 1), so an agent can drive a full-UI add-in without seeing its pixels. Accessibility and
agent "reading" of a surface is an open item; the mitigation is that state is readable through
commands.

This changes one rule of the original plan ("no pixels from add-ins"). It becomes: no pixels
from add-ins **outside a declared surface**.

The depth per app, as a working assumption: FieldCraft described only. CamCraft described plus
rendering tier R2/R3 below (toolpaths and stock in the shared viewport), no surface at first.
PCBCraft: exchange depth first (opening and handing off files), then S1 for an in-host board view.

**UI consistency (N9), per layer.** SolidCraft is the reference; nothing here lets an add-in keep
its own copy of a convention.

| Layer | How it stays consistent |
|---|---|
| Described UI | Free: the host draws every node with its own widgets, theme, locale and units. A change in SolidCraft reaches the add-in's panels with no add-in release. |
| Add-in-side text and values | The add-in produces strings and numbers the host does not draw (messages in results, exported labels, logs shown to the user). `look@0` (host to add-in): locale, theme tokens (named colours, spacing, type scale), unit system and display precision, text scale. Pushed at hello and again as `look.changed`; additive minors only, unknown tokens ignored. The add-in formats values in the host's units and chooses text in the host's language. |
| Full UI (`surface@0`) | The surface draws with the tokens from `look@0`, never hard-coded colours or sizes; the host's conformance check flags a surface that ignores a token change. A full-UI app (CamCraft, PCBCraft) builds on the shared ui-kit crate and the same theme tokens SolidCraft uses, so the controls, spacing and icon set are the same code, not a copy. |
| Strings | One set of locale keys, owned by the reference app, for every phrase that overlaps (units, common verbs, errors, ribbon vocabulary). An add-in ships keys only for its own domain terms; the host's catalogue wins on overlap. |
| Units | Quantities cross the wire in SI or the schema's stated unit, never pre-formatted; the receiving end formats using the `look@0` unit system. |

### 2.8 L7 Rendering

Four tiers. An add-in uses the lowest tier that does the job.

| Tier | What the add-in sends | Who writes the shader | Status |
|---|---|---|---|
| R1 described results | Fields on a body's mesh (`values`), polylines and glyphs with per-point fields (`overlay`), legends. | host | built (`values@0`, `overlay@0`) |
| R2 host renderer as a service | The add-in's **own geometry** (stock, a board body, fixtures, a deformed shape) as mesh / line / point sets with attributes, each drawn with a **named host look**: `shaded`, `analysis-ramp`, `xray`, `section`, `wire`, `toolpath`, plus the user's theme and any installed shader plugin. This is "SolidCraft's shaders work for the other apps" inside SolidCraft. | host | new, `scene@0` (may fold into `overlay`) |
| R3 add-in overlay shaders | A WGSL **function** shipped in the add-in package, bound to an R1/R2 set: it gets the interpolated per-point attributes and the host's uniforms and returns a colour (and, for lines, a width / dash phase). The host checks it and wraps it, exactly as it does for plugin shaders today. | add-in, sandboxed | new, `shaders` kinds for add-ins |
| R4 surface | Pixels (2.7, S2/S3). | add-in, own renderer | later |

R3 in detail, because it is the streamlines case:

- SolidCraft already has the mechanism: capability `shaders@0.2`, where a plugin writes one WGSL
  function (`background`, `tint`, `panel`, `screen`) and "the host checks it and adds the entry
  points, uniforms, samplers, textures, settings and a loop cap" (`crates/craft-plugin/src/shader.rs`:
  64 KiB source cap, 8 shaders, `LOOP_BUDGET` 1024, no bindings of its own).
- Add two kinds for add-ins: `overlay_line(p: ScLinePoint) -> ScLineOut` and
  `overlay_surface(p: ScSurfacePoint) -> vec4<f32>`. Inputs: position, normal or tangent, arc
  length along the line, up to 4 named float attributes from the set's fields, `sc.time`,
  `sc.settings` (up to 4 sliders shown in the add-in's Results panel), the legend ramp as a
  function. Animated streamlines are a dash phase from arc length and `sc.time`.
- The source is a file in the add-in folder, listed and hashed in the manifest like every other
  file, so it is covered by the launch pin. The set names it: `overlay.show {..., "shader":
  "streamlines"}`.
- **Fallback is mandatory**: a host that lacks the shader kind (older host, agent presenter, web
  without the feature) draws the set with the default look. So R3 is always optional in a profile.
- This tier is a real sandbox (WGSL through the host's checker), unlike native add-in code. It is
  also portable to web, which texture sharing is not. That is the reason to prefer R3 over R4
  wherever it is enough.

"SC shaders work with the other apps" also has a **standalone** half: when FieldCraft runs by
itself, it has its own renderer. Sharing there means a shared crate, not a protocol: the look and
shader-checker crates (`crates/look`, `crates/craft-plugin` shader part, the analysis ramp) pulled
out so the apps can depend on them, and the same shader plugin packages load in each app.
FieldCraft already pins SolidCraft crates to read designs, so the dependency direction exists.
This is a repository question for the maintainers (section 6), not a wire question.

### 2.9 L8 Data and files

Three flows; section 3 (Q4) holds the options and the recommendation.

- **Design data to the add-in** (`design`): bodies as buffers with persistent face names,
  selection, parameters (today inside `goals`), revision on everything, change notices instead of
  re-sending every tick (`sync_design` in the spike re-sends on any difference). Later variants:
  finer tessellation on request, exact geometry as a STEP or kernel blob for CAM.
- **Add-in data saved with the design** (`storage`, new).
- **Files in and out** (`files`, new), which covers exports, imports and the hand-off to the
  standalone app.

### 2.10 L9 Lifecycle and errors

Keep all of it: manifest, platform blocks before install, pins and the launch check, start on
first open with the manifest's copy of the workspace, idle stop, run policies, the watchdog
(the workspace model and transport design). Keep the four failure classes. Additions the other layers force:

1. **An add-in is restartable by contract.** After a kill or an idle stop, a new process given the
   same document rebuilds its study from `storage`. Session state that is not in storage is lost
   by definition; results come back from the cache if the revision still matches (Q4).
2. **Documents are explicit.** `design.opened / closed / active {document}`; every stateful
   message names its document. Today there is one implied document.
3. **Jobs are first-class** (`jobs`): a `long` command returns a job id; `jobs.list`,
   `jobs.status`, `jobs.cancel` are commands, so the operations panel, an agent and CI see the
   same thing. The spike's bottom-right line is a presenter of this.
4. **Failure classes map to process results** for U5: Block -> exit 3, Refusal -> 2, Stopped ->
   130, Defect -> 1, with the Failure as JSON on stdout.

---

## 3. The five questions

These five questions came from the app developers' review of the prototype. Each has the options
considered, the position taken and what stays open.

### Q1. Are agents a bubble that will disappear?

Open question: no decision has been taken, so what follows is a position, not a decision.

| Option | What it means | Trade-off |
|---|---|---|
| A. Agent-first | Build agent features (planning hooks, natural-language command descriptions, agent-only tools) into the protocol. | Wasted and in the way if usage drops; shapes the protocol around today's clients. |
| B. Ignore agents | UI-only add-ins; agents click pixels or get nothing. | Contradicts D2; also loses scripts and CI, which are not a bubble. |
| C. One command layer | Commands with schemas are the only way to change state. UI, scripts, tests and agents are four callers of it. MCP is one adapter over the catalogue. | Costs discipline in add-ins (no UI-only actions). |

**Position: C.** The design must not depend on the answer. What an agent needs (a catalogue,
schemas, results as data, progress, cancel) is exactly what a script, a CI job, a macro recorder,
undo labels and a test kit need. If agents went away tomorrow, nothing in section 2 would be
removed; only the MCP adapter would go unused. If MCP is replaced by another protocol, the adapter
is replaced and the catalogue stays. The one thing we refuse to do is put anything agent-specific
below the adapter.

Open: none that blocks. A check for the conformance kit: "every action node in every `ui`
snapshot names a command in the catalogue".

### Q2. Can the MCP server command the apps?

Decision (project owner): yes, MCP works for each layer.

| Option | How an agent reaches `fieldcraft.solve` | Trade-off |
|---|---|---|
| A. One MCP server per program | The agent connects to SolidCraft's server and to FieldCraft-add-in's server. | Two connections, two tool lists, no shared transaction or document context; the add-in needs a listening endpoint, which the transport design deliberately avoids. |
| B. Host proxies raw MCP | SolidCraft forwards `tools/call` to an MCP server inside the add-in. | Two protocols on the channel; grants and undo are bypassed unless re-implemented. |
| C. One catalogue, host is the gateway | Add-in commands are entries in the host's registry; the existing `find_commands` / `call_command` reach them. The channel carries `commands.run`, not MCP. | The host must be running. Standalone use needs the SDK's own adapter (2.6 table). |

**Decision: C, plus the SDK adapter for standalone.** How schemas are shared:

- Command parameter and result schemas are JSON Schema in the craft dialect
  (`capabilities/README.md`, checked by `craft-schema`), which is a subset of what MCP's
  `inputSchema` / `outputSchema` accept. No translation step.
- The catalogue is generated from the add-in's code into `addin.json`, so the host can list
  commands of a stopped add-in.
- Common parameter types (`FaceRef`, `BodyRef`, `Quantity`) come from the shared types file (2.5),
  so "a face" means the same thing in `solid.fillet` and `fieldcraft.fixed`.
- Each catalogue has a short `skill` text (how to run a stress check, the traps), served like
  SolidCraft's `skill_reference`. Optional; it is documentation, not protocol.

State of the prototype: `addin-commands@0` has `list` and `run` with a `params` schema, and the
spike runs them from the ribbon (`addins.rs` `run_command`). There is no registration of add-in
commands in the engine registry or in `crates/mcp`, so an agent cannot reach them today.

Open: (a) how an agent passes a selection: by `FaceRef` (body + persistent face name) and by
world point snapped to a face, as SolidCraft's own commands do; needs `design` to expose names
both ways. (b) Does FieldCraft standalone already have, or want, its own MCP server (question for the
FieldCraft developers)? (c) Confirmation prompts for `effect: "design"` commands called by an agent: host policy,
not protocol.

### Q3. Sharing shaders so what the app renders shows in SolidCraft

Decision (project owner): SolidCraft's shaders work with the other apps; an app that needs its own (for
example streamlines) can overlay.

| Option | Trade-off |
|---|---|
| A. Data only: the add-in sends fields and lines, the host draws with fixed looks (today). | Simple, safe, every platform. An app cannot invent a new visual. |
| B. Host looks by name over add-in geometry (R2). | The app's stock or board looks like SolidCraft's bodies, follows the theme and shader plugins. Still no new visuals. |
| C. Add-in overlay shaders as checked WGSL functions (R3). | New visuals, real sandbox, works on web, one mechanism with `shaders@0.2`. The add-in is limited to the inputs the host gives. |
| D. Cross-process GPU texture: the app renders, the host composites (R4). | Anything the app can draw. Per-OS, driver risk, no depth-correct mixing with the host's scene unless depth is shared too, no web, no agent readability. |
| E. Give add-ins the host's GPU device or let them send arbitrary pipelines. | Rejected: no sandbox, a bad shader hangs the host's GPU. |

**Decision: A + B + C now (in that order), D later and optional, for full-UI apps only.**
Mapping to the wording of that decision: "shaders from SC should work with the other apps" = B inside the host,
and shared look / shader crates for the standalone apps; "should be able to overlay" = C.

Open: (a) the exact inputs and limits of the two overlay kinds: needs one real case from
FieldCraft (animated streamlines) and one from CAM (toolpath coloured by feed, stock with
gouge marks) before any schema. (b) Depth: overlays are depth-tested against the host scene by
default with an `on_top` switch, as `SceneLine` has today. (c) Whether SolidCraft's maintainers
accept extracting the look / shader crates. (d) Time-varying sets (a CAM simulation at 60 Hz):
send keyframes and let the host interpolate, or stream updates; undecided.

### Q4. Where are files generated by an add-in saved within SolidCraft?

No decision has been taken on this question, so it is designed here. First, what kinds of data exist:

| Kind | Examples | Size | Must travel with the design? | Rebuildable? |
|---|---|---|---|---|
| K1 definition | study: supports, loads, goals; CAM setups, operations, tool choices; PCB link and placement | KB | **yes** | no |
| K2 result summary | peak stress, reaction, goal table, cycle time, warnings, the revision they were computed at | KB | yes | yes, slowly |
| K3 bulk results | fields, streamlines, velocity grid, toolpaths, stock mesh | MB to GB | sometimes (toolpaths: yes; a velocity grid: no) | yes, slowly |
| K4 exports | G-code, a report PDF, a picture, a `.fieldcraft` file, a `.craftx` | any | no: they leave | yes |
| K5 library | materials, tool library, post processors, user defaults | KB to MB | no: shared across designs | no |
| K6 scratch | solver temp files, shader caches, logs | any | no | yes |

Options for K1-K3:

| Option | For | Against |
|---|---|---|
| A. A typed field in SolidCraft's document per app (a typed `StressStudy` field in `document.json`, as the FieldCraft design proposed). | Undo, validation and file-format rules for free. | SolidCraft must know every app's data model; a study change is a SolidCraft release. Contradicts updatable add-ins. |
| B. **Opaque add-in sections inside the design file**, owned and versioned by the add-in, stored and returned by the host. | Travels with the design; the add-in evolves its format alone; the host needs no knowledge. | The host cannot validate or merge the contents; migration is the add-in's duty. |
| C. Sidecar files next to the design (`bracket.fieldcraft-study`). | No design-format change. | Gets lost on copy, email, PDM check-in; needs path access; two-file saves are not atomic. |
| D. A per-user store keyed by design id. | Nothing in the design. | Does not travel at all; a colleague opens the design and the study is gone. |

**Recommendation: B for K1 and K2, a host-managed cache for K3 with an opt-in to keep chosen
results in the design, host dialogs for K4, a host-managed per-user store for K5, `CRAFT_DATA_DIR`
for K6. No free filesystem access in the contract.** In detail:

1. **`storage` capability: add-in sections in the design.**
   - Address: `addins/<addin-id>/<key>`; the host adds the namespace, the add-in never names
     another add-in's section.
   - Each section: `{schema: "<addin's own name>", version: n, written_by: "<addin version>",
     revision: <design revision it refers to>, encoding: "json" | "bytes"}` plus the payload. JSON
     for K1/K2 (diffable, readable by other tools), bytes for kept K3 (stored as a blob part of
     the container; `crates/doc/src/blob.rs` exists for exactly "binary data a design keeps").
   - Writes are requests to the host (`storage.put`, `storage.delete`) and run in a document
     transaction: one undo step, labelled, refused on a revision mismatch. Reads are
     `storage.get` / `storage.list`; the host sends `storage.changed` after undo, redo or reopen
     so the add-in reloads. **Storage is the source of truth for the study**; the add-in's memory
     is a cache of it (2.10 item 1).
   - **A missing add-in never loses data**: a host without the add-in (or with it disabled) keeps
     the sections byte for byte on save and shows "This design has FieldCraft data" in the
     Add-ins page. Same rule SolidCraft applies to features from a newer version
     (`crates/doc/src/newer_file.rs`).
   - **Migration** is the add-in's: on load it may read version n and write n+1, and must keep
     the original until the user saves (so "do not save" is a full undo). An add-in that sees a
     version newer than it knows refuses to write that section and says "update FieldCraft";
     it never downgrades data.
   - Quotas, declared in the manifest and shown at install: JSON sections small (suggest 1 MiB
     per key, 16 MiB per add-in); bytes sections a per-design budget the user can see (suggest a
     256 MiB default with a "results kept in this design: 180 MB" line and a Clear button).
   - References into the design are by persistent names (faces, bodies, parameters), never
     indices. The prototype's FieldCraft add-in stored face indices until a later fix replaced them with
     persistent names; the conformance kit should refuse index-shaped references.

2. **K3 results: cache by default, keep by choice.**
   - Default: a host-managed cache outside the design, `<host data dir>/<addin-id>/cache/`, keyed
     by `{document id, design revision hash, study hash}`, size-capped with least-recently-used
     eviction, cleared from Preferences. Reopening an unchanged design shows results at once; a
     changed design shows "results are out of date" with the K2 summary still readable.
   - Opt-in per result ("Keep with the design"): written as a bytes section. Toolpaths default to
     kept (users expect them and posting needs them); a velocity grid defaults to not kept.
     The add-in declares the default per result kind; the user can change it.
   - A kept result records the revision it belongs to and is shown stale, never silently
     reapplied, when the design moved.

3. **K4 exports and imports: `files` capability, the host owns the path.**
   - `files.export {title, suggested_name, kinds: [{name, extensions}]}` -> the host shows its
     save dialog (or, for a script or agent, resolves the target given in the command's params
     inside the caller's allowed folders; SolidCraft's MCP server already has a `PathScope`) ->
     the add-in receives a **ticket**, streams the bytes as a buffer, the host writes the file and
     answers with a display name. The add-in never sends or learns a path.
   - `files.import` is the mirror: the host picks, the add-in gets bytes and a display name.
   - "Open in FieldCraft" (a hand-off) is an export to a host-chosen location followed
     by the host starting the standalone app named in the verified manifest. The `.fieldcraft`
     file design of the FieldCraft project is the content.
   - Post processors that write several files export a folder ticket (the host creates the
     folder; names inside are checked: no separators, no reserved names).

4. **K5 libraries: `storage` with scope `user`** instead of `design`: same calls, stored by the
   host under the user's data folder, optionally exported and imported as a file through `files`.
   A team-shared tool library (a network folder, PDM) is an open item.

5. **K6 scratch: `CRAFT_DATA_DIR`** (exists in the prototype). Not user data, may be deleted
   by the host at any time while the add-in is stopped.

Honest limit: a native add-in *can* write anywhere the user can; the contract cannot stop it.
What makes the rule real is (a) the SDK offers no path API, (b) conformance watches the add-in's
file activity during the scripted run and fails on writes outside `CRAFT_DATA_DIR`, (c) on web and
mobile bindings there is no filesystem at all, so an add-in that obeys the contract ports and one
that does not, does not.

Trade-offs accepted: design files get bigger when results are kept (visible budget); the host
cannot repair a corrupt add-in section (it can only offer "remove FieldCraft data from this
design"); two add-ins cannot read each other's sections (deliberate; a shared need becomes a
capability).

Open: (a) assemblies and linked parts: does a study on an assembly live in the assembly's file
and refer into parts by path + persistent name (interacts with DM-4.4 per-part timelines)?
(b) Does kept K3 participate in undo (large) or only its presence flag? Suggest: presence only.
(c) Does FieldCraft standalone read the study straight from the design's add-in section, making
the `.fieldcraft` hand-off file optional? (d) Who signs off the on-disk section envelope in
SolidCraft's file format (a maintainers' decision; one new pending-format file by their rule).

### Q5. Can the reverse work (SolidCraft as an add-in inside the apps)?

Decision (project owner): yes in principle, as a cut-down SolidCraft; hold for now.

| Option | Trade-off |
|---|---|
| A. Keep host and add-in as fixed program roles. | Simplest wording. The reverse would later need a second protocol or a breaking `core@2`. |
| B. Make the protocol fully symmetric now and spec SolidCraft-as-add-in. | Large: SolidCraft's modelling surface as capabilities, a headless SolidCraft build, embedded timeline UI. Speculative. |
| C. **Symmetric where it is free; nothing specified for the reverse.** | A few naming and schema choices now; no new work. |

**Decision: C.** What "free" covers, all of it already in section 2:

1. Roles in the session (session host / guest; provider / consumer per capability), not program
   names, in schemas, SDK types and error text (2.4).
2. Requests, cancel and progress in both directions (2.3).
3. `commands` is one capability either side can provide (2.6). SolidCraft's command registry is
   already the thing a "SolidCraft add-in" would publish.
4. `design`, `storage`, `files`, `render`, `ui`, `workspace` are defined by role. In a
   CamCraft-hosted session CamCraft would provide `storage` and `workspace` hosting, and a
   cut-down SolidCraft would provide `commands` (modelling), `ui` (its panels) and results as
   geometry. No capability says "SolidCraft".
5. The SDK splits along roles: `craft-addin` (guest side) and `craft-addin-host` (host side) are
   already separate crates; the apps could take the host crate later.

What stays asymmetric on purpose: trust (the launcher pins and verifies the launched program, not
the reverse), ownership of the window and the document, and who may refuse a grant.

Not specified, by decision: the cut-down SolidCraft executable, its capability profile, how a
parametric timeline shows inside another app, licensing of such a build. A cheap check that we did
not paint ourselves into a corner: one conformance scenario where the *simulator* plays guest and
the sample add-in plays session host for `commands` only.

---

## 4. Gap analysis against the prototype

In build order. "File" is where it lives in the Craft platform crates unless marked SC (the SolidCraft branch).

### Keep (no design change)

| What | File |
|---|---|
| One supervised process per add-in; crash isolation | `craft-addin-host/src/process.rs`, `craft-transport/src/job.rs`, `pdeath.rs` |
| `local-1` transport, bootstrap line on stdin, HMAC handshake, handshake limits | `craft-transport`, `craft-channel/src/auth.rs` |
| Framing: 4 kinds, limits from the header, poison on error; fuzz targets | `craft-channel/src/frame.rs`, `outbox.rs`, `fuzz/` |
| Envelope and the Failure model (block / refusal / stopped / defect, remedies) | `craft-channel/src/message.rs` |
| Capability files in the restricted dialect, additive diff, strict mode for drafts | `capabilities/README.md`, `xtask`, `craft-schema/src/dialect.rs` |
| Manifest, platform blocks, pins and launch check, developer add-ins | `craft-addin-host/src/discovery.rs`, `trust.rs`, `craft-verify` |
| Default-deny receive limits from grants | `craft-channel/src/grant.rs` |
| Workspace model: static copy in the manifest, launch on open, idle stop, run policies | `workspace.rs` |
| Described UI with sequence-numbered intents | `ui.rs`, `craft-addin/src/node.rs` |
| Simulator, script runner, conformance command | `craft-host-sim` (`script.rs`, `conform.rs`) |

### Change

| # | What | Why | Where |
|---|---|---|---|
| C1 | `addin-commands@0` becomes `commands`: add `result` schema, `effect`, `enabled`, `long`, `commands.changed`; role-based direction. | 2.6; today a command has no result schema and an agent cannot know what comes back. | `capabilities/addin-commands/0.json`, `commands.rs` |
| C2 | Register add-in commands in the host's command registry so `find_commands` / `call_command`, command search and `solidcraft-cli run` see them. | D2. Not done in the prototype. | SC `addins.rs`, `crates/mcp/src/find.rs` |
| C3 | UI actions name commands; conformance check "no UI-only actions". | F1. | `ui/0.json`, `conform.rs` |
| C4 | The host serves requests from the add-in (today notify and ping only). | F3, storage, files. | `craft-addin-host/src/connection.rs` (`Incoming`), SDK `Context` |
| C5 | Direction metadata in schemas; provider / consumer wording; `provides` / `uses` in hello (`core@1.2`, additive). | Q5, and the generator needs it anyway. | `capabilities/*/N.json` `x-craft`, `message.rs`, `negotiate.rs` |
| C6 | Bulk arrays move to typed buffer references. | The "JSON only for control" claim is not yet true; `design.bodies` carries up to 400k triangles as JSON. | `design/0.json`, `values/0.json`, `overlay/0.json`, `goals/0.json` |
| C7 | `design`: explicit documents, change notices instead of re-send on difference, parameters moved in from `goals`, persistent face names as the only reference form. | 2.9, 2.10. | `design.rs`, SC `sync_design` |
| C8 | Shared types file bundled into each capability; remove the hand copy of `Body` in `goals`. | 2.5. | `capabilities/types/`, `xtask` |
| C9 | Project rule wording: "no pixels outside a declared surface". | 2.7. | project plan |
| C10 | Project rule wording: "UI consistent across all Craft apps, SolidCraft as the reference"; conformance check that a full-UI surface honours `look@0` tokens, and that add-in strings use the shared locale keys where they overlap. | N9, 2.7. | project plan, `conform.rs` |

### Add

| # | What | Needed by | Depends on |
|---|---|---|---|
| A1 | `storage@0` (design and user scope, JSON and bytes sections, transactions, quotas, missing-add-in retention) and the section envelope in SolidCraft's file format. | every app; the prototype's open item "the study is lost when the add-in stops" | C4 |
| A2 | `files@0` (export / import tickets, hand-off). | CamCraft post, reports, "Open in FieldCraft" | C4 |
| A3 | Host commands for add-ins with grant groups and revision-bound transactions. | goals "apply best" done by the add-in, CAM, PCB proposals | C1, C4 |
| A4 | `jobs@0` (or `commands` `long` + job commands). | CI, agents, operations panel | C1 |
| A5 | Query commands and result schemas in the FieldCraft add-in (`study.get`, `results.summary`, `results.probe`). | U4, U5 | C1 |
| A6 | SDK `--mcp` adapter and exit-code mapping. | standalone agents, CI | C1 |
| A7 | UI vocabulary growth: table (row ranges), tree, chart, switch, slider / timeline. | goals table (drawn host-side today), CAM | UI maintainers' review |
| A8 | `scene@0`: add-in geometry with named host looks (R2). | CAM stock, PCB body, deformed shape | C6 |
| A9 | Overlay shader kinds for add-ins (R3) with mandatory fallback. | animated streamlines, feed-coloured toolpaths | A8, SolidCraft shader checker |
| A10 | `surface@0` S1 draw list, then S2 CPU frames. | PCBCraft in-host view | A7 experience first |
| A11 | Semantics page and conformance scenarios per capability. | any major 1 | - |
| A12 | Transport bindings `worker-1` / `inproc-1`; shared-memory buffers; S3 GPU texture. | web / mobile; 4K surfaces | later |
| A13 | `look@0`: locale, theme tokens, units, text scale, pushed at hello and on change; SDK helpers to format values and look up shared locale keys; the shared ui-kit and theme tokens made usable by full-UI apps. | N9; any add-in that produces its own text; CamCraft and PCBCraft full UI | C5 (hello), the ui-kit extraction on the SolidCraft side |

Suggested order: C1-C5 (the command layer and two-way requests; this is the spine) -> A1, A5 ->
C6-C8 -> A2-A4, A6 -> A13 (small; needed before any add-in ships its own text) -> A11 for the first freeze -> A7, A8 -> A9 -> A10 -> A12.

---

## 5. Versioning plan

### 5.1 The rule for leaving major 0

A capability becomes `@1` only when **all** of these hold:

1. Two consumers that are not the same code have used it end to end: FieldCraft plus one of the
   CAM fixture, the PCB fixture, or the simulator's independent implementation.
2. It has a semantics page and conformance scenarios, and a second-language client has been
   written from the schema alone at least as a smoke (Python against `craft-host-sim`).
3. It has been unchanged (strict additive diff, no waiver) across at least two host releases.
4. The FieldCraft developers and the SolidCraft maintainers have reviewed the schema and the project owner has said go.
5. For anything that writes to disk: the format has passed a save -> older host -> newer add-in
   round trip.

After `@1`: additive minors only; a break is `@2` served beside `@1` for a stated window (two host
minors at least); previously released add-in binaries run in the compat lane on every host change.
That is the answer to "how do results stay compatible across versions": the result
carriers (`values`, `overlay`, `scene`) only grow inside a major, a kept result on disk records
the capability version and its own schema version, and old binaries are part of CI.

### 5.2 What freezes, in order

No dates: each step is gated by the rule above, not by a calendar. "Wave" is the order.

| Wave | Capability | Why this position | State today |
|---|---|---|---|
| 0 | framing 1, `core@1` | Already declared; small; exercised by every test. `core@1.2` adds roles additively. Before anyone outside ships against it, re-read `core/1.json` once for anything role-specific in required fields; if there is, a `core@2` now is cheaper than later. | `core@1.1` |
| 1 | `commands@1` | Everything hangs off it: ribbon, agents, scripts, jobs. Smallest surface with the largest payoff. | `addin-commands@0.1` |
| 1 | `storage@1` **on-disk envelope** (the section header in the design file), then the `storage@1` messages | Files outlive programs: the envelope is the least reversible thing in this document. Freeze it early and tiny (address, schema name, version, revision, encoding); the messages can follow. | not built |
| 2 | `design@1` | After buffers, documents, change notices and persistent names; CAM's need for exact geometry is an additive variant later. | `design@0.2` |
| 2 | `workspace@1` | Stable since demo 2; needs the CAM fixture as second consumer (the `cam-demo` add-in is a start). | `workspace@0.1` |
| 2 | `look@1` | Small and additive, and every add-in with its own text depends on it; freeze the envelope (locale, units, token map) early, let the token names keep growing as additive minors. Needs the SolidCraft maintainers' agreement on the token set, since SolidCraft is the reference. | not built |
| 3 | `values@1`, `overlay@1` | After toolpaths have gone through `overlay` once (second consumer) and arrays are buffers. | `values@0.1`, `overlay@0.0` |
| 3 | `files@1`, `jobs@1` | After one post-processor export and one CI run exist. | not built |
| 4 | `ui@1` | Last of the basics on purpose: it follows the UI maintainers' `ui-intent` work, which is days old (a known risk). Freeze the wire profile only when their intent contract is stable. | `ui@0.1` |

### 5.3 What stays draft

- `goals@0`: one consumer, one app, and the driver logic sits in the host; revisit after a second
  analysis type or CAM "optimise" uses it. May stay FieldCraft-namespaced.
- `scene@0`, add-in overlay shader kinds: until one FieldCraft and one CAM visual exist.
- `surface@0` (all steps), shared-memory buffers, `worker-1`, `inproc-1`, `attach-1`.
- The theme token vocabulary inside `look`: names and meanings stay draft until the shared ui-kit
  exists; a SolidCraft theme change must never need a `look` major.
- `exchange`, `formats` (PCB and CAM specifics): until those apps' owners engage.
- The reverse direction (Q5): no profile exists.

The toolkit keeps its banner ("DRAFT: major 0 may change in any way") until wave 1 lands. Nothing
is presented as stable before that.

---

## 6. Open questions

For the **FieldCraft developers**:

1. Is "one command layer; every UI action is a command with a result schema" acceptable for
   FieldCraft's add-in, and does FieldCraft's engine already have a command layer we should map
   to instead of the add-in's own table? Does FieldCraft standalone have or want an MCP server?
2. Study storage: do you accept the study as a FieldCraft-owned, FieldCraft-versioned section in
   the design (Q4 option B) instead of a typed `StressStudy` field in SolidCraft's document
   (as the FieldCraft design proposed)? Should FieldCraft standalone read that section directly?
3. Which results must be kept in the design, and which may be a cache (K3)?
4. What does the first overlay shader need as inputs (animated streamlines: arc length, time,
   speed)? Is a checked WGSL function with those inputs enough, or do you need geometry
   generation (ribbons, tubes) on the host?
5. Would FieldCraft take SolidCraft's look / shader-checker crates as a dependency for its own
   renderer, if they were extracted?

For the **SolidCraft platform maintainers**:

6. Compatibility: is the rule in 5.1 (additive minors, old binaries in CI, schema version on
   every kept result) what you meant, or do you need results readable by *another app* (a
   neutral result format such as VTK-style sections)?
7. Bulk transport: typed buffers over the pipe now, shared memory as an optional later fast path.
   Do you have numbers or a use case (blend studies, large grids) that needs shared memory first?
8. Roles in `core.hello` as additive `core@1.2`, or do it as a clean `core@2` now while there is
   one add-in?
9. GPU texture sharing (S3): worth a spike on Windows (DXGI shared handles with wgpu) before we
   promise full-UI at 4K, or defer until PCBCraft asks?

For **both groups and the project owner**:

10. Design files with kept results get large. Is a visible per-design budget (suggested 256 MiB)
    right, and should kept results be excluded from undo history?
11. Who owns the CamCraft and PCBCraft answers that sections 1 (U2, U3) and 2.7 assume? Until
    someone does, `surface`, `scene` and `exchange` stay drafts by rule 5.1.
