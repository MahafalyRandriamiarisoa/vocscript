#!/bin/bash
# Installe (ou met à jour) vocscript sur un Mac Apple Silicon, sans compiler et sans droits
# administrateur :
#
#   curl -fsSL https://raw.githubusercontent.com/MahafalyRandriamiarisoa/vocscript/main/install.sh | bash
#
# Désinstaller :            curl -fsSL …/install.sh | bash -s -- --uninstall
# Désinstaller + données :  curl -fsSL …/install.sh | bash -s -- --uninstall --purge
#
# Variables : VOCSCRIPT_VERSION (ex. v0.2.0, défaut : dernière version), VOCSCRIPT_DEST (dossier
# d'installation, défaut : ~/Applications), VOCSCRIPT_ARCHIVE (archive locale, pour les tests).
set -euo pipefail

REPO="${VOCSCRIPT_REPO:-MahafalyRandriamiarisoa/vocscript}"
DEST="${VOCSCRIPT_DEST:-$HOME/Applications}"
APP="$DEST/vocscript.app"
ASSET="vocscript-macos-arm64.zip"
BUNDLE_ID="dev.vocscript.app"
AGENT="$HOME/Library/LaunchAgents/$BUNDLE_ID.plist"

say() { printf '\033[1m%s\033[0m\n' "$*"; }
fail() { printf '\033[31mErreur : %s\033[0m\n' "$*" >&2; exit 1; }

stop_running() {
  # demande à l'app de quitter proprement (elle dépose l'écoute en cours), puis attend
  local bin="$APP/Contents/MacOS/vocscript"
  if pgrep -f "$bin" >/dev/null 2>&1; then
    say "Arrêt de vocscript en cours d'exécution…"
    pkill -TERM -f "$bin" || true
    for _ in $(seq 1 100); do pgrep -f "$bin" >/dev/null 2>&1 || return 0; sleep 0.2; done
    fail "vocscript ne s'arrête pas : quittez-le depuis la barre des menus, puis relancez l'installation"
  fi
}

# Une autre app « vocscript » (compilée depuis les sources, autre identifiant) occupe déjà la place :
# on ne l'écrase pas et on ne la supprime pas sans --force.
guard_foreign() {
  [ -d "$APP" ] || return 0
  local id
  id="$(/usr/bin/defaults read "$APP/Contents/Info" CFBundleIdentifier 2>/dev/null || echo '')"
  if [ "$id" != "$BUNDLE_ID" ] && [ "${VOCSCRIPT_FORCE:-}" != "1" ]; then
    fail "$APP est une autre version de vocscript ($id). Choisissez un autre dossier (VOCSCRIPT_DEST=…) ou relancez avec VOCSCRIPT_FORCE=1 pour la remplacer."
  fi
}

uninstall() {
  guard_foreign
  stop_running
  if [ -f "$AGENT" ]; then
    launchctl bootout "gui/$(id -u)/$BUNDLE_ID" 2>/dev/null || true
    rm -f "$AGENT"
  fi
  rm -rf "$APP"
  # skill pour les agents IA, seulement s'il a été installé par vocscript
  for d in "$HOME/.claude/skills/vocscript-depot" "$HOME/.codex/skills/vocscript-depot" "$HOME/.agents/skills/vocscript-depot"; do
    if grep -qs "Installé par vocscript" "$d/SKILL.md"; then rm -f "$d/SKILL.md"; rmdir "$d" 2>/dev/null || true; fi
  done
  say "vocscript est désinstallé."
  if [ "${1:-}" = "--purge" ]; then
    rm -rf "$HOME/Library/Application Support/vocscript" "$HOME/Library/Logs/vocscript.log"
    say "Réglages, historique et modèles supprimés."
    echo "Vos enregistrements et transcriptions (~/Documents/vocscript) sont conservés : supprimez-les vous-même si besoin."
  else
    echo "Réglages, historique et modèles conservés dans ~/Library/Application Support/vocscript (--purge pour les supprimer)."
  fi
  echo "Pensez à retirer vocscript de Réglages Système > Confidentialité et sécurité > Accessibilité."
}

if [ "${1:-}" = "--uninstall" ]; then
  uninstall "${2:-}"
  exit 0
fi

# --- vérifications -------------------------------------------------------------------
[ "$(uname -s)" = "Darwin" ] || fail "vocscript fonctionne sur macOS uniquement"
[ "$(uname -m)" = "arm64" ] || fail "vocscript demande un Mac à puce Apple (M1 ou plus récent)"
major="$(sw_vers -productVersion | cut -d. -f1)"
[ "$major" -ge 14 ] || fail "macOS 14 (Sonoma) ou plus récent requis (vous avez $(sw_vers -productVersion))"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# --- téléchargement ------------------------------------------------------------------
if [ -n "${VOCSCRIPT_ARCHIVE:-}" ]; then
  cp "$VOCSCRIPT_ARCHIVE" "$tmp/$ASSET"
  cp "$VOCSCRIPT_ARCHIVE.sha256" "$tmp/$ASSET.sha256"
else
  if [ -n "${VOCSCRIPT_VERSION:-}" ]; then
    base="https://github.com/$REPO/releases/download/$VOCSCRIPT_VERSION"
  else
    base="https://github.com/$REPO/releases/latest/download"
  fi
  say "Téléchargement de vocscript…"
  curl -fL --proto '=https' --tlsv1.2 --progress-bar -o "$tmp/$ASSET" "$base/$ASSET" \
    || fail "téléchargement impossible ($base/$ASSET)"
  curl -fsSL --proto '=https' --tlsv1.2 -o "$tmp/$ASSET.sha256" "$base/$ASSET.sha256" \
    || fail "empreinte SHA-256 introuvable"
fi

expected="$(awk '{print $1}' "$tmp/$ASSET.sha256")"
actual="$(shasum -a 256 "$tmp/$ASSET" | awk '{print $1}')"
[ -n "$expected" ] && [ "$expected" = "$actual" ] || fail "empreinte SHA-256 invalide : archive refusée"

/usr/bin/ditto -x -k "$tmp/$ASSET" "$tmp/out"
[ -d "$tmp/out/vocscript.app" ] || fail "archive inattendue"
/usr/bin/codesign --verify --deep --strict "$tmp/out/vocscript.app" || fail "signature de l'app invalide"

# --- installation ----------------------------------------------------------------------
guard_foreign
stop_running
mkdir -p "$DEST"
if [ -d "$APP" ]; then
  rm -rf "$APP.ancienne"
  mv "$APP" "$APP.ancienne"
fi
mv "$tmp/out/vocscript.app" "$APP"
rm -rf "$APP.ancienne"
# téléchargé par curl, l'archive n'a pas d'attribut de quarantaine ; on s'en assure quand même
/usr/bin/xattr -dr com.apple.quarantine "$APP" 2>/dev/null || true

version="$(/usr/bin/defaults read "$APP/Contents/Info" CFBundleShortVersionString 2>/dev/null || echo '?')"
say "vocscript $version installé dans $APP"
if [ -z "${VOCSCRIPT_NO_OPEN:-}" ]; then
  open "$APP"
  echo "La fenêtre de bienvenue vous guide : modèle de reconnaissance, micro, accès au clavier."
fi
