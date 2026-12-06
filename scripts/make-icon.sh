#!/usr/bin/env bash
# Régénère assets/icon/vocscript.icns à partir de assets/icon/vocscript.svg.
# Outils : rsvg-convert (librsvg : `brew install librsvg`) et iconutil (fourni avec macOS).
set -euo pipefail
cd "$(dirname "$0")/../assets/icon"
SET="$(mktemp -d)/vocscript.iconset"
mkdir -p "$SET"
for size in 16 32 128 256 512; do
  rsvg-convert -w "$size" -h "$size" vocscript.svg -o "$SET/icon_${size}x${size}.png"
  rsvg-convert -w "$((size * 2))" -h "$((size * 2))" vocscript.svg -o "$SET/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$SET" -o vocscript.icns
rm -rf "$(dirname "$SET")"
ls -la vocscript.icns
