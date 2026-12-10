#!/usr/bin/env bash
# Re-vendor the FieldCraft add-in's source into addins/fieldcraft/ from a craft-platform-fc clone.
#   tools/revendor-fieldcraft.sh <path-to-fc-clone> <rev>
# Copies the add-in and the FieldCraft crates it links (the closure below), the tests/ they read,
# the workspace files, and trims the workspace members to that set. Then points craft-addin at
# ../../craft-vendor. Run it in Git Bash on Windows, or any POSIX shell.
set -euo pipefail
src="${1:?path to a craft-platform-fc clone}"; rev="${2:?rev (commit)}"
here="$(cd "$(dirname "$0")/.." && pwd)"; dest="$here/addins/fieldcraft"
full="$(git -C "$src" rev-parse "$rev^{commit}")"
crates="explicit fcm fcm-step fem fv geometry gpu io lbm lbm-gpu mesh model parallel render solver"
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
[ -f "$dest/VENDORED.md" ] && cp "$dest/VENDORED.md" "$tmp/" || true
rm -rf "$dest"; mkdir -p "$dest"
paths=(apps/fieldcraft-addin tests assets/app-icon/icon.png assets/app-icon/icon-windows.png Cargo.toml Cargo.lock \
  rust-toolchain.toml rustfmt.toml clippy.toml deny.toml LICENSE-APACHE LICENSE-MIT NOTICE)
for c in $crates; do paths+=("crates/$c"); done
git -C "$src" archive "$full" -- "${paths[@]}" | tar -x -C "$dest"
py=python3; command -v python3 >/dev/null || py=python
"$py" - "$dest" "$crates" <<'PY'
import sys,re
d,crates=sys.argv[1],sys.argv[2].split()
p=d+"/Cargo.toml"; s=open(p,newline="").read()
members=", ".join('"crates/%s"'%c for c in crates)+', "apps/fieldcraft-addin"'
s=s.replace('members = ["crates/*", "apps/*", "xtask"]','members = [%s]'%members)
open(p,"w",newline="").write(s)
p=d+"/apps/fieldcraft-addin/Cargo.toml"; s=open(p,newline="").read()
s=re.sub(r'craft-addin = \{ git = "[^"]*", rev = "[^"]*" \}','craft-addin = { path = "../../../../craft-vendor/crates/craft-addin" }',s)
s=s.replace("(private trial repo, pinned)","(vendored in the repository root: craft-vendor/)")
open(p,"w",newline="").write(s)
PY
[ -f "$tmp/VENDORED.md" ] && cp "$tmp/VENDORED.md" "$dest/" || true
echo "vendored craft-platform-fc $full into addins/fieldcraft/"
