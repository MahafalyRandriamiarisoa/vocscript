#!/bin/bash
# Vérifie qu'un binaire vocscript est distribuable : arm64, macOS 14 minimum, whisper.cpp compilé
# sans -mcpu=native (sinon il peut planter sur un M1), aucun chemin de la machine qui compile.
set -euo pipefail
bin="${1:?binaire attendu}"
ok=1
arch="$(lipo -archs "$bin")"
[ "$arch" = "arm64" ] || { echo "architecture inattendue : $arch"; ok=0; }
minos="$(otool -l "$bin" | awk '/LC_BUILD_VERSION/{f=1} f&&/minos/{print $2; exit}')"
[ "$minos" = "14.0" ] || { echo "macOS minimum inattendu : $minos (14.0 attendu)"; ok=0; }
# compilation de whisper.cpp la plus récente du profil de ce binaire (target/release/… ou target/debug/…)
prof="$(dirname "$bin")"
flags="$(ls -dt "$prof"/build/whisper-rs-sys-*/out/build/ggml/src/CMakeFiles/ggml-cpu.dir/flags.make 2>/dev/null | head -1 || true)"
if [ -n "$flags" ]; then
  if grep -qE 'mcpu=native|i8mm' "$flags"; then echo "ggml compilé pour la machine hôte ($flags)"; ok=0; fi
fi
home="$(basename "$HOME")"
# (compte complet : « grep -q » couperait le tube et pipefail ferait passer le test)
leaks="$(strings "$bin" | grep -c "/Users/$home/" || true)"
if [ "$home" != "runner" ] && [ "${leaks:-0}" -gt 0 ]; then
  echo "le binaire contient $leaks chemin(s) /Users/$home/ (compilez en CI)"
  ok=0
fi
[ "$ok" = 1 ] && echo "binaire distribuable : $bin (arm64, macOS $minos)" || exit 1
