# Quickstart

> **DRAFT: the Craft add-in protocol is at major 0 and may change in any way until a design is agreed.**
> `craft-host-sim --version` and `craft-conform --version` say so too.
> Where the protocol is heading (use cases, layers, the open questions for the app developers): [`docs/craft/PROTOCOL-DESIGN.md`](../docs/craft/PROTOCOL-DESIGN.md).

You need Rust (1.95 or newer, edition 2024) and this repository. **Commands run from the `toolkit` folder** (`cd toolkit`; it has its
own `target` folder, so the binaries are in `toolkit/target/debug`). Every command is shown three ways: **cmd**
(Windows Command Prompt), **PowerShell** (Windows) and **POSIX** (macOS and Linux, bash or zsh). Windows programs end in `.exe`;
on macOS and Linux they do not.

## 1. Build the tools and the examples

```
cargo build -p craft-host-sim
cargo build -p hello-workspace -p results-overlay
```

This makes `craft-host-sim`, `craft-conform`, `hello-workspace` and `results-overlay` under `target/debug/` (inside `toolkit`;
`--release` makes optimised builds under `target/release/`). If you set `CARGO_TARGET_DIR`, the binaries are in
`%CARGO_TARGET_DIR%\debug` instead. The commands below use a variable for that folder:

```
rem cmd
set T=target\debug
set A=%USERPROFILE%\addins
```
```
# PowerShell
$T = "target\debug"
$A = "$env:USERPROFILE\addins"
```
```
# POSIX (macOS, Linux)
T=target/debug
A=$HOME/addins
```

The commands below use `%T%` / `%A%` (cmd), `$T` / `$A` (PowerShell and POSIX).

## 2. Package an add-in folder

An add-in folder is `addin.json` plus the program and any files it needs. `package` assembles one from a source
folder (the one with your `addin.json`) and your built program, and writes the `files` list (every shipped file
with its SHA-256) that SolidCraft pins and checks at each launch. **Package to a folder under your own profile**,
not inside the repository: SolidCraft's launch check refuses a folder that other accounts can write to, and a clone
under `C:\src`, `C:\dev` or a second drive usually inherits write access for Authenticated Users.

```
rem cmd
%T%\craft-host-sim package examples\hello-workspace --exe %T%\hello-workspace.exe --out %A%\hello
```
```
# PowerShell
& "$T\craft-host-sim" package examples\hello-workspace --exe "$T\hello-workspace.exe" --out "$A\hello"
```
```
# POSIX
"$T/craft-host-sim" package examples/hello-workspace --exe "$T/hello-workspace" --out "$A/hello"
```

Shipped: `addin.json` (with `files`), `README.md`, a `LICENSE` if present, the `icon` the manifest names, anything
you add with `--include <file>`, and your program at the path your `addin.json` gives for this OS and CPU
(`platforms`). Nothing else: SolidCraft refuses a folder that holds a file the list does not name, and an add-in
must never write into its own folder (use the folder named by the `CRAFT_DATA_DIR` environment variable). On Unix
`package` also clears group and other write on what it writes.
Zip the folder for others (PowerShell: `Compress-Archive $A\hello hello-0.1.0.zip`; POSIX: `(cd "$A" && zip -r hello-0.1.0.zip hello)`).

Folders that fail the launch check: anything under a folder other accounts can write (Linux `/tmp` itself; a
repository on a shared or second drive), a OneDrive folder, and folders reached through a link or junction. Your
own `%TEMP%` on Windows passes the check (only you can write there), but Windows may clean it: keep add-ins you want under your profile.

## 3. Run it in the mock host

```
rem cmd
%T%\craft-host-sim run %A%\hello --dev
```
```
# PowerShell
& "$T\craft-host-sim" run "$A\hello" --dev
```
```
# POSIX
"$T/craft-host-sim" run "$A/hello" --dev
```

`--dev` is the **Developer add-ins** preference: it lets an unsigned folder run and pins it on first use. Without it
the add-in is refused with `core.addin_untrusted`, exactly as SolidCraft does for an add-in it has not installed.

The REPL reads one command per line and prints everything as JSON lines on stdout:

```
call ui.modules
call addin-commands.list
call addin-commands.run {"name":"greet","params":{"name":"Ada"}}
send addin-commands.run {"name":"greet","params":{"name":"Ada"}}   # does not wait; the answer prints when it arrives
cancel 7                                     # core.cancel for the request id `send` printed (for a long-running command of your own)
notify design.selection {"faces":[]}
health
caps
restart
trust                                        # "Trust this build" after you rebuilt a developer add-in
quit
```

Each launch prints a `launched` line (transport, negotiated capabilities, whether it was pinned just now). Messages
that break the capability's schema carry a `schema_errors` field. It starts over `local-1` (a private pipe or
socket and a token handshake). **The simulator** (SolidCraft does not) falls back to `stdio-1` when the manifest lists both and
`local-1` fails to start, but loudly: a `WARNING` line on stderr and a `fallback` event with `"warning": true`. SolidCraft launches
the first transport your manifest lists and does not retry, so list `local-1` first and fix that path; `craft-conform` fails a
fallback. `--transport stdio-1` forces one. `--skip-trust` skips the trust checks for a folder with no `files` list yet (SolidCraft
never does).

**Scripted scenarios** (JSON, see the header of `craft-vendor/crates/craft-host-sim/src/script.rs`):

```
rem cmd
%T%\craft-host-sim script %A%\hello examples\hello-workspace\conform.json --dev
```
```
# PowerShell
& "$T\craft-host-sim" script "$A\hello" examples\hello-workspace\conform.json --dev
```
```
# POSIX
"$T/craft-host-sim" script "$A/hello" examples/hello-workspace/conform.json --dev
```

Each step is a request or notification with the shape the answer must have; it exits `1` if a step fails.

## 4. Check it with craft-conform

```
rem cmd
%T%\craft-conform %A%\hello --script examples\hello-workspace\conform.json
%T%\craft-conform %A%\hello --json > report.json
```
```
# PowerShell
& "$T\craft-conform" "$A\hello" --script examples\hello-workspace\conform.json
& "$T\craft-conform" "$A\hello" --json > report.json
```
```
# POSIX
"$T/craft-conform" "$A/hello" --script examples/hello-workspace/conform.json
"$T/craft-conform" "$A/hello" --json > report.json
```

It checks the manifest, the handshake over each declared transport, authentication (a host holding the wrong token
is refused; a bad bootstrap line makes the add-in exit), framing (an oversize header, an unknown frame kind, text on
the channel, a partial frame then the end of the stream), every negotiated capability's messages against the JSON
Schemas (for `values` and `overlay`, which the add-in sends, and for the answers it gives to `goals.plan` and `goals.evaluate`, only what it actually sends during the run or a `--script` is checked, and the report says `warn` when nothing arrived), error classes (`core.unknown_method`, a Refusal for an unknown command, hostile parameters survive), cancel
(a cancellable command ends `core.cancelled` within 2 s), the watchdog's pings (a ping a second, 3 missed, idle and, with `cancel_commands`, while a command runs), shutdown, a closed channel ending the
process, and a kill and restart. `craft-conform` always runs with Developer add-ins on and tests every declared transport (`--dev` and `--transport` are errors there). A check that cannot apply is `skip`, with the reason; the cancel check needs
`"cancel_commands": {"<command>": {<long-running params>}}` in a script when the command refuses empty params.

Exit codes: `0` pass, `1` a check failed, `2` bad command line, `3` the add-in could not be started. Use it in CI:
`craft-conform <folder> --json` (cmd: `%T%\craft-conform %A%\hello --json`).

## 5. Write your own

Start from `examples/hello-workspace` (copy the folder, rename the package, the id in `addin.json` and
the program path) or from this, the whole add-in of the crate docs:

```rust
use craft_addin::{App, Command, Failure, refuse};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)] struct Greet { name: String }
#[derive(Serialize)] struct Greeting { text: String }

fn main() -> std::io::Result<()> {
    App::new("hello", "Hello", "0.1.0", || 0u32)
        .command(Command::new("greet", "Greet", "Says hello."), |n: &mut u32, _cx, p: Greet| -> Result<Greeting, Failure> {
            if p.name.trim().is_empty() { return Err(refuse("hello.no_name", "Say who to greet.", "name")); }
            *n += 1;
            Ok(Greeting { text: format!("Hello, {}! ({n} so far)", p.name) })
        })
        .serve()
}
```

Rules (`craft-conform` checks the ones it can; it cannot see your threads): call `serve()` first thing in `main`, before any thread or slow start-up (`App::new` takes a closure that builds your state after the handshake, so load models and start thread pools there); write nothing
to stdout (the SDK turns stray prints into log lines); poll `Context::cancelled()` in long work and return
`craft_addin::stopped()`; return a Refusal (`refuse(...)`) for input the user can fix, never panic on bad input;
`requires` in `addin.json` must cover every capability the program asks for.

Capabilities in this draft: `ui` (panels), `addin-commands`, `workspace` (ribbon and docked panels), `design` (the
host's bodies and selection), `values` and `overlay` (results drawn on bodies), `goals`. `toolkit/PROTOCOL.md` lists
every message.

## 6. Install into the Craft SolidCraft build

You need the SolidCraft build with Craft add-ins (the private demo build; a normal SolidCraft has no add-in support).

1. **Developer add-ins on.** Preferences > Add-ins > "Developer add-ins". Unsigned folders only run with it on. The demo
   build ships with it on.
2. **Add-ins folder.** Each add-in is a subfolder of it holding `addin.json`. Preferences > Add-ins > "Show add-ins folder"
   opens it. A build started from the demo's `Start SolidCraft demo.cmd` reads the `addins` folder next to it (it
   sets `SOLIDCRAFT_ADDINS`); starting by hand, set `SOLIDCRAFT_ADDINS` to your folder first.
3. **Copy your folder in**, for example `...\addins\hello\addin.json` and `...\addins\hello\bin\hello-workspace.exe`. Keep it
   in a folder only you can write to (not OneDrive; a folder under your profile is best).
4. **Open the workspace menu.** Your add-in is listed there once it can run, and in Preferences > Add-ins with its status
   (Running / Not running / Not available here, and why). The first start pins it (Developer add-ins).
5. **After you rebuild** the program or change a file, the folder no longer matches its pin: the launch fails with "changed
   since you allowed it" and the remedy **Trust this build** on the add-in's card, which pins the folder as it is now.
   (Or "Forget pin".) Re-run `package` first so the `files` list matches.

To check what SolidCraft will do before you try: `craft-host-sim run <folder> --dev` runs the same launch checks.

## Troubleshooting

| you see | it means | do |
|---|---|---|
| `core.addin_untrusted` "does not match what was installed (it was not installed through the installer)" | no Developer add-ins switch (`--dev` in the sim) | turn it on |
| `core.addin_untrusted` "... changed since you allowed it" / "bin/x.exe changed" | you rebuilt or edited a file after it was pinned | re-run `package`, then "Trust this build" (`trust` in the REPL) |
| `core.addin_untrusted` "... is not in the manifest's files list" | the folder holds a file `files` lacks (a log, a cache, `__pycache__`) | re-run `package`; never write into the add-in folder, use `CRAFT_DATA_DIR` |
| `core.addin_untrusted` "S-1-5-11 may write here" (or "writable") | another account can write to the folder or a parent | move it under your profile; remove Everyone / Authenticated Users write; on Unix `chmod -R go-w` |
| `core.addin_untrusted` "... is a symbolic link or junction" | the folder or a parent is a symlink or junction | use a real folder |
| `core.addin_untrusted` "the program ... does not end in .exe" (Windows) | the `executable` has no `.exe` | name the Windows program `x.exe` |
| `core.platform_unsupported` "not available for ..." | `platforms` has no entry for this OS and CPU, or `transports` lists only names this host does not know | add the entry (`os`: `windows`, `linux`, `macos`; `arch`: `x86_64`, `aarch64`) |
| `core.missing_capability` | `requires` names a capability or version the host does not offer | `craft-host-sim caps` lists what the sim offers; use an older minor or make it `optional` |
| `core.protocol` "executable path leaves its folder" / `core.internal` "program is missing" | the `executable` path is absolute, climbs out (`..`) or the file is not there | a relative path inside the folder |
| `core.auth_failed` | something that is not the SDK connected, or the proof was wrong | call `craft_addin::serve`; do not connect to the pipe yourself |
| `core.addin_exited` at start, with a stderr tail | the program exited while starting | read the tail; run the program alone (it should wait for a host) |
| `core.timeout` at start | no handshake within 10 s | `serve()` must be the first call in `main`; antivirus can add a second or two on the first run of a new file |
| `the add-in's stdout is not channel frames` (stdio-1) | the program printed to stdout | use `local-1`, or print to stderr; the SDK redirects stray `println!` for you |
| a `schema_errors` field / a schema check fails | a message does not match `toolkit/schemas` | compare with `toolkit/PROTOCOL.md` for that method |
| "not responding" in SolidCraft, or the watchdog check fails | the program stopped reading its input (a solve on the thread that reads) | read on a separate thread (the SDK does); keep work off the read thread |

## Keeping the toolkit current

In the craft-platform repository, `cargo xtask toolkit` rewrites `toolkit/schemas/` and `toolkit/PROTOCOL.md` from `capabilities/`;
`cargo xtask toolkit --check` (part of `cargo xtask ci`) fails when they are stale. Copies of this toolkit are updated by re-vendoring.
