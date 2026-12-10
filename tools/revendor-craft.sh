#!/usr/bin/env bash
# Re-vendor the Craft platform crates into craft-vendor/ from a craft-platform clone.
#   tools/revendor-craft.sh <path-to-craft-platform-clone> <rev>
# Needs git and a POSIX shell (Git Bash on Windows). Afterwards: run
#   cargo update -p craft-addin-host -p craft-addin -p craft-channel -p craft-transport -p craft-verify -p craft-stdout
# if the crates' dependencies changed, build, run the tests (craft-vendor/VENDORED.md), and update the rev there.
set -euo pipefail
src="${1:?path to a craft-platform clone}"; rev="${2:?rev (commit)}"
here="$(cd "$(dirname "$0")/.." && pwd)"; dest="$here/craft-vendor"
full="$(git -C "$src" rev-parse "$rev^{commit}")"
keep_docs="VENDORED.md"
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
cp "$dest/$keep_docs" "$tmp/" 2>/dev/null || true
rm -rf "$dest"; mkdir -p "$dest"
git -C "$src" archive "$full" -- crates xtask capabilities blocks profiles README.md Cargo.toml Cargo.lock clippy.toml deny.toml rustfmt.toml .gitattributes .cargo | tar -x -C "$dest"
[ -f "$tmp/$keep_docs" ] && cp "$tmp/$keep_docs" "$dest/"
echo "vendored craft-platform $full into craft-vendor/"
