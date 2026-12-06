#!/bin/bash
# Télécharge l'archive précompilée de sherpa-onnx (diarisation) et vérifie son empreinte SHA-256
# avant la compilation : sans cela, le script de build de sherpa-onnx-sys la télécharge lui-même,
# sans aucune vérification. Usage : scripts/sherpa-archive.sh <dossier> ; puis
# SHERPA_ONNX_ARCHIVE_DIR=<dossier> cargo build …
set -euo pipefail
dir="${1:?dossier attendu}"
name="sherpa-onnx-v2.0.1-osx-arm64-static-lib.tar.bz2"
sha="d7a9b14f337958e7373c8c650f046df33d210bbaff2f33cb8322dda663ee5e1c"
mkdir -p "$dir"
if [ ! -f "$dir/$name" ]; then
  curl -fsSL --proto '=https' -o "$dir/$name.part" "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.1/$name"
  mv "$dir/$name.part" "$dir/$name"
fi
got="$(shasum -a 256 "$dir/$name" | awk '{print $1}')"
if [ "$got" != "$sha" ]; then
  rm -f "$dir/$name"
  echo "empreinte invalide pour $name : $got" >&2
  exit 1
fi
echo "archive sherpa-onnx vérifiée : $dir/$name"
