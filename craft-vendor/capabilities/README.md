# Capabilities

A capability is a small versioned interface, `name@major.minor`. Each major is one file,
`<name>/<major>.json`, with fixtures in `<name>/<major>/valid/` and `<name>/<major>/invalid/`.
A subdirectory `valid/<Def>/` holds instances of one definition (a method's result, say).
`cargo xtask check-schemas` checks all of it.

## Format

JSON Schema 2020-12, restricted to: `type`, `properties`, `required`, `items`, `enum`, `const`,
`oneOf` (of `$ref`s only), `$ref` (to `#/$defs/*`, alone), `minimum`, `maximum`, `minLength`,
`maxLength`, `minItems`, `maxItems`, `format` (`craft-id`: `namespace.name`; `craft-name`:
lowercase with hyphens), and the annotations `title`, `description`, `$comment`. The root also
has `$defs` and `"x-craft": {"capability", "major", "minor"}`. Anything else is an error, so every
schema can be diffed mechanically and implemented in any language from the file alone.

Receivers ignore fields they do not know; there is no `additionalProperties`.

## Messages

Every message is one JSON object, `kind` = `request` (`id`, `method`, `params`), `response` (`id`,
exactly one of `result` and `error`) or `notify` (`method`, `params`). Methods are named
`<capability>.<name>`. `core@1` (`core/1.json`) defines hello, ready, ping, shutdown, cancel,
progress, log and the failure model.

## Failures

A failure has a class, a stable `code` (`core.cancelled`, `fieldcraft.stress.no_support`), and a
`message` the user reads:

| class | meaning | carries |
|---|---|---|
| `block` | known before anything runs (platform, capability, version) | optional `remedy` |
| `refusal` | cannot be done as asked | `remedy` (required), optional `detail` |
| `stopped` | cancelled; nothing kept | - |
| `defect` | a bug; the only class shown as an error | optional `detail` |

A code's class never changes within a major. Remedies are a closed list that grows by variants
(`change_input`, `resize`, `retry`, `restart_addin`, `update_addin`, `update_host`,
`open_standalone`). This follows RFC 0024's kind/response/remedy split; `stopped` is its
`Response::Stopped`.

## Additive rules (`cargo xtask diff-schema`)

Inside a major a capability only grows: new properties, enum values, `oneOf` variants and
definitions. Everything else is frozen in both directions: a removed field, a changed type
(including adding `null`), a new required field, a field no longer required, a removed enum value
or variant, or any changed bound, `const` or `format` fails. Growth must raise `x-craft.minor`;
rewording annotations needs no bump. A breaking change is a new major file served beside the old
one.

Major 0 is a draft (`ui@0`, `addin-commands@0`, `design@0`, `values@0`, `workspace@0`, `overlay@0` today): it is not frozen and may change in any
way until it becomes major 1. A draft that only grows is better: `diff-schema --strict` applies the additive rules to drafts too, and `cargo xtask ci` runs it, so a breaking draft change is a deliberate act (waive it in the commit that makes it, not by default).

`cargo xtask diff-schema [--strict] --base <rev>` checks every capability file against a git revision;
`cargo xtask diff-schema <old.json> <new.json>` checks two files.
