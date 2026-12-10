#!/bin/bash
# Runs the Craft add-ins demo build of SolidCraft with its own settings, recovery and local data,
# all inside this folder, so an installed SolidCraft is never touched.
HERE="$(cd "$(dirname "$0")" && pwd)"
DATA="$HERE/data"
mkdir -p "$DATA/settings" "$DATA/recovery"
# Unsigned add-ins start only with Preferences > Add-ins > "Developer add-ins" on; this turns it on
# for the demo's own settings folder the first time.
[ -f "$DATA/settings/addins.json" ] || echo '{"developer_addins": true}' > "$DATA/settings/addins.json"
export SOLIDCRAFT_SETTINGS_DIR="$DATA/settings"
export SOLIDCRAFT_RECOVERY_DIR="$DATA/recovery"
export SOLIDCRAFT_ADDINS="$HERE/addins"
export SOLIDCRAFT_NO_TELEMETRY=1
export SOLIDCRAFT_UPDATE_CHECK=0
exec "$HERE/SolidCraft.app/Contents/MacOS/SolidCraft" "$HERE/designs/bracket.solidcraft"
