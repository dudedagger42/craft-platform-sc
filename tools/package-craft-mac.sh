#!/usr/bin/env bash
# Package the macOS (Apple silicon) Craft demo: SolidCraft.app, the FieldCraft add-in folder and
# the README, as craft-platform-demo-5-macos-arm64.zip. Run on a Mac after
#   cargo build --release --locked -p solidcraft -p solidcraft-cli -p solidcraft-quicklook --features solidcraft/addins --target aarch64-apple-darwin
#   (cd addins/fieldcraft && cargo build --release -p fieldcraft-addin)
# Usage: tools/package-craft-mac.sh [out-dir]   (default: dist/craft-mac)
# The app is assembled by packaging/macos/package.sh --skip-build (ad-hoc signed, as every
# unsigned build); the DMG it also writes is left out of the zip.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${1:-$ROOT/dist/craft-mac}"; OUT="$(mkdir -p "$OUT" && cd "$OUT" && pwd)"
TARGET=aarch64-apple-darwin
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
NAME=craft-platform-demo-5-macos-arm64
STAGE="$OUT/$NAME"; rm -rf "$STAGE" "$OUT/$NAME.zip"; mkdir -p "$STAGE/addins/fieldcraft/bin" "$STAGE/designs"

# 1. SolidCraft.app: the repository's own packaging, from the binaries built above.
(cd "$ROOT" && cargo xtask symbols "$CARGO_TARGET_DIR/$TARGET/release/solidcraft" --out "$CARGO_TARGET_DIR/$TARGET/release/solidcraft.sym.gz")
DIST="$OUT/dist" "$ROOT/packaging/macos/package.sh" --arch aarch64 --skip-build
ditto "$CARGO_TARGET_DIR/macos-package/SolidCraft.app" "$STAGE/SolidCraft.app"

# 2. The FieldCraft add-in folder: the manifest for macOS, the icon, the binary, the files list.
FC="$ROOT/addins/fieldcraft"
python3 - "$FC/apps/fieldcraft-addin/addin.json" "$STAGE/addins/fieldcraft/addin.json" <<'PY'
import json, sys
m = json.load(open(sys.argv[1]))
m["platforms"] = [{"os": "macos", "arch": "aarch64", "executable": "bin/fieldcraft-addin"}]
blocks = [b for b in m.get("blocks", []) if not (b["os"] == "macos" and b["arch"] == "aarch64")]
blocks = [b for b in blocks if not (b["os"] == "windows" and b["arch"] == "x86_64")]
blocks.append({"os": "windows", "arch": "x86_64", "reason": "this package carries the macOS add-in only; the Windows demo carries the Windows one."})
m["blocks"] = blocks
json.dump(m, open(sys.argv[2], "w"), indent=2)
PY
cp "$FC/assets/app-icon/icon.png" "$STAGE/addins/fieldcraft/icon.png"
cp "$FC/target/release/fieldcraft-addin" "$STAGE/addins/fieldcraft/bin/fieldcraft-addin"
codesign --force --sign - --timestamp=none "$STAGE/addins/fieldcraft/bin/fieldcraft-addin"
chmod +x "$STAGE/addins/fieldcraft/bin/fieldcraft-addin"
(cd "$ROOT/craft-vendor" && cargo xtask add-files "$STAGE/addins/fieldcraft")

# 3. Designs, launcher, README.
cp "$ROOT"/addins/demo/designs/*.solidcraft "$STAGE/designs/"
cp "$ROOT/addins/demo/mac/Start SolidCraft demo.command" "$STAGE/"; chmod +x "$STAGE/Start SolidCraft demo.command"
cp "$ROOT/addins/demo/mac/README-mac.txt" "$STAGE/"
cp "$ROOT/LICENSE-APACHE" "$ROOT/LICENSE-MIT" "$ROOT/LICENSE-BRAND" "$ROOT/NOTICE" "$STAGE/" 2>/dev/null || true
# FieldCraft's own licence files and the licences of the crates its add-in is built from. (SolidCraft.app carries its
# own list: Contents/Resources/Licenses.)
cp "$FC/LICENSE-APACHE" "$STAGE/FieldCraft-LICENSE-APACHE"; cp "$FC/LICENSE-MIT" "$STAGE/FieldCraft-LICENSE-MIT"; cp "$FC/NOTICE" "$STAGE/FieldCraft-NOTICE"
{
  echo "Third-party crates the FieldCraft add-in (addins/fieldcraft/bin/fieldcraft-addin) is built from, with the licence"
  echo "each declares (cargo tree, normal and build dependencies, $TARGET). The licence texts are in each crate's source."
  echo
  (cd "$FC" && cargo tree --locked -p fieldcraft-addin --target "$TARGET" -e normal,build --prefix none --format '{p}|{l}' 2>/dev/null) \
    | sed -E 's/ \(\*\)$//; s/ \([^)]*\)\|/|/; s/^([^ ]+) v([^|]*)\|(.*)$/\1 \2  (\3)/' | sort -u
} > "$STAGE/THIRD-PARTY-LICENSES-FieldCraft.txt"

# 4. Zip (ditto keeps the executable bits and the app bundle's links).
(cd "$OUT" && ditto -c -k --keepParent "$NAME" "$NAME.zip")
shasum -a 256 "$OUT/$NAME.zip"
