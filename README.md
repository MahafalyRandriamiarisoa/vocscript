<p align="center"><img src="assets/icon/vocscript.svg" width="128" alt="Icône de vocscript"></p>

<h1 align="center">vocscript</h1>

<p align="center"><b>Dictée vocale et transcription 100 % locales pour macOS.</b><br>
Dictez dans toutes vos apps, enregistrez vos réunions, gardez tout sur votre Mac.</p>

<p align="center">
  <img alt="macOS 14+" src="https://img.shields.io/badge/macOS-14%2B-black">
  <img alt="Apple Silicon" src="https://img.shields.io/badge/Apple%20Silicon-M1%20et%20suivants-black">
  <img alt="Licence MIT" src="https://img.shields.io/badge/licence-MIT-blue">
</p>

## Installation

Ouvrez le **Terminal** et collez :

```sh
curl -fsSL https://raw.githubusercontent.com/MahafalyRandriamiarisoa/vocscript/main/install.sh | bash
```

C'est tout. Aucun compte, aucun outil à installer, pas de mot de passe administrateur.
vocscript s'installe dans `~/Applications` et ouvre un **assistant** qui guide les trois étapes
restantes :

1. **Modèle de reconnaissance** : choisi selon votre Mac, téléchargé une fois (574 Mo), puis tout
   fonctionne hors ligne.
2. **Autorisations** : micro, puis Accessibilité (pour la touche de dictée et l'insertion du
   texte). vocscript se relance tout seul une fois l'autorisation donnée.
3. **Essai** : maintenez **Fn** et parlez.

Configuration requise : Mac à puce Apple (M1 ou plus récent), macOS 14 Sonoma ou plus récent.
8 Go de mémoire suffisent (un modèle plus léger est alors proposé).

## Utilisation

| Geste | Effet |
| --- | --- |
| **Fn** maintenue | Dicter : le texte est inséré au curseur, dans n'importe quelle app |
| **Fn** deux fois | Mains libres ; **Fn** pour finir, **Échap** pour annuler |
| **Fn + Espace** | Enregistrer une réunion ou une note vocale : transcription en direct, puis complète |
| **⌥ ⇧ Espace** | Mode commande sur le texte sélectionné (« traduis en anglais »), avec un LLM local |

Une bulle discrète en bas de l'écran montre l'état (niveau du micro, transcription). Elle reste
visible au-dessus des apps en plein écran et ne prend jamais le focus.

La **fenêtre vocscript** (barre des menus > Ouvrir vocscript, ou ⌘, pour les réglages) réunit :

- **Vue d'ensemble** : mots dictés, temps gagné, latence, heures et apps où vous dictez.
- **Transcriptions** de réunions et de fichiers, recherche plein texte, lecture synchronisée et
  correction des voix.
- **Dictées** récentes et **Dictionnaire** : un mot mal reconnu se corrige une fois pour toutes ;
  vocscript apprend aussi des corrections faites juste après une dictée.
- **Agents IA** : chaque enregistrement est déposé en texte dans `~/Documents/vocscript/Depot`.
  Un clic (Réglages > Enregistrement > Skill pour vos agents IA) apprend à Claude Code, Codex et
  aux autres agents où le trouver : « fais le compte rendu de la réunion de ce matin ».
- **Réglages** : touche et raccourcis, insertion, micro, enregistrement, formats d'export,
  modèles, autorisations, confidentialité, LLM local.

Transcription de fichiers (WAV, MP3, M4A, MP4, MOV, FLAC, OGG…) en ligne de commande :
`~/Applications/vocscript.app/Contents/MacOS/vocscript transcribe reunion.m4a`.

## Confidentialité

- La reconnaissance (whisper.cpp, accéléré par Metal) tourne **sur votre Mac**.
- **Aucun compte, aucune télémétrie, aucun envoi.** Le mode local strict, activé par défaut,
  refuse toute connexion vers un hôte non local (LLM, webhooks, URL).
- Seules sorties réseau : le téléchargement des modèles (à votre demande, empreinte SHA-256
  vérifiée) et la recherche des mises à jour : **une requête par jour** à l'API GitHub, qui ne
  reçoit que la version de vocscript (aucun identifiant). Désactivable dans Réglages >
  Confidentialité > Rechercher les mises à jour ; le bouton d'À propos reste disponible.
- Le journal (`~/Library/Logs/vocscript.log`) ne contient jamais le texte dicté.

## Mise à jour et désinstallation

- **Mettre à jour** : une notification annonce chaque nouvelle version, une seule fois ;
  l'icône de la barre des menus propose alors « Installer la version … ». Sinon : À propos >
  Rechercher les mises à jour, ou relancer la commande d'installation. Rien n'est installé sans
  votre clic, les autorisations sont conservées, et vocscript se relance seulement au repos :
  ni dictée en cours, ni conversation écoutée pas encore déposée.
- **Désinstaller** :

  ```sh
  curl -fsSL https://raw.githubusercontent.com/MahafalyRandriamiarisoa/vocscript/main/install.sh | bash -s -- --uninstall
  ```

  Ajoutez `--purge` pour supprimer aussi réglages, historique et modèles. Vos enregistrements dans
  `~/Documents/vocscript` ne sont jamais supprimés.

## Pourquoi une commande plutôt qu'un fichier .dmg ?

vocscript n'est pas signé par un compte développeur Apple payant. Une app téléchargée depuis un
navigateur serait bloquée par macOS (« impossible de vérifier le développeur »). La commande
d'installation télécharge la version publiée, vérifie son empreinte SHA-256 et sa signature, puis
l'installe : macOS ne la bloque pas. Le script est court et lisible : [install.sh](install.sh).

Chaque version est compilée et testée par GitHub Actions sur un Mac vierge (installation,
signature, transcription réelle) avant publication.

## Compiler depuis les sources

Prérequis : [Rust](https://rustup.rs), les outils de ligne de commande Xcode
(`xcode-select --install`) et CMake (`brew install cmake`).

```sh
git clone https://github.com/MahafalyRandriamiarisoa/vocscript && cd vocscript
cargo build --release
target/release/vocscript install-app      # crée ~/Applications/vocscript.app
open ~/Applications/vocscript.app
```

La première compilation construit whisper.cpp et prend quelques minutes. Le binaire produit est
portable (tout Mac Apple Silicon sous macOS 14+) : `.cargo/config.toml` désactive l'optimisation
pour la seule machine qui compile.

## Documentation

- [Guide détaillé](docs/guide.md) : mode Enregistrement, dépôt des transcriptions (et son skill) pour vos
  agents IA, diarisation, écoute continue, dictionnaire, LLM local, ligne de commande, API HTTP,
  serveur MCP, dossiers surveillés, banc d'essai WER/CER.
- [Recette sur un Mac vierge](docs/test-mac-vierge.md).

## Licence

MIT, voir [LICENSE](LICENSE). Reconnaissance vocale : [whisper.cpp](https://github.com/ggerganov/whisper.cpp)
(MIT) ; diarisation : [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) (Apache 2.0).
