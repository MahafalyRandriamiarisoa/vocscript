# Guide détaillé de vocscript

Installation en une commande et présentation : voir le [README](../README.md).

Dictée vocale et transcription **100 % locales** pour macOS (Apple Silicon), en Rust.
Un seul binaire regroupe ce que les comparatifs MacWhisper / Willow Voice répartissent entre
plusieurs applications : la dictée au curseur (Willow, Handy, VoiceInk, Superwhisper), la
transcription de fichiers et de réunions (MacWhisper, Vibe, Buzz, noScribe, Talat), et
l'automatisation (CLI, dossiers surveillés, API HTTP, MCP, webhooks).

- Reconnaissance : whisper.cpp (Metal) via `whisper-rs`, VAD Silero.
- Aucun compte, aucune télémétrie. Le **mode local strict** (activé par défaut) refuse toute
  connexion vers un hôte non local (LLM, webhooks, URL).
- Seules sorties réseau possibles : le téléchargement des modèles (Hugging Face, empreinte
  SHA-256 vérifiée), la transcription d'URL via `yt-dlp` (uniquement avec `--allow-network`),
  toutes deux à votre demande, et la recherche des mises à jour (releases GitHub) : bouton
  « Rechercher les mises à jour », et **une requête par jour** à l'API GitHub, qui ne reçoit que
  la version de vocscript (aucun identifiant). Une nouvelle version est annoncée une fois par une
  notification ; rien n'est installé sans clic. Cette recherche ne dépend pas du mode local
  strict : elle se coupe dans Réglages > Confidentialité, ou avec `check_updates = false` dans
  `[general]`.

## Installation

Prérequis : macOS 13 ou plus récent sur Apple Silicon, [Rust](https://rustup.rs), les outils de
ligne de commande Xcode (`xcode-select --install`) et CMake (`brew install cmake`). La première
compilation construit whisper.cpp, télécharge les bibliothèques précompilées de sherpa-onnx
(diarisation) depuis GitHub, et prend plusieurs minutes.

```sh
git clone https://github.com/MahafalyRandriamiarisoa/vocscript && cd vocscript
cargo build --release
cp target/release/vocscript ~/.local/bin/        # ou n'importe quel dossier du PATH

vocscript models download large-v3-turbo-q5_0    # 574 Mo, recommandé (précis et rapide)
vocscript models download silero-v6.2.0          # VAD (1 Mo)
vocscript config init                            # config commentée (facultatif)
vocscript doctor                                 # vérifie modèle, micro, permissions, ffmpeg, LLM
vocscript install-app                            # crée ~/Applications/vocscript.app (icône, signature)
open ~/Applications/vocscript.app                # lance la dictée ; autorisez le micro et l'Accessibilité
```

`install-app` construit l'application à partir du binaire : l'icône y est embarquée. Après une
mise à jour (`git pull && cargo build --release`), relancez `vocscript install-app` puis
l'application.

Formats lus nativement : WAV, AIFF, CAF, MP3, FLAC, OGG/Vorbis, M4A/MP4/MOV (AAC, ALAC), MKV.
Opus, WebM, AMR, WMA… passent par `ffmpeg` s'il est installé.

## Dictée au curseur

```sh
vocscript dictate                     # démon : icône micro dans la barre des menus
vocscript install-app --login         # ou : vocscript.app lancé à la connexion, relancé s'il plante
```

`--login` installe le LaunchAgent `dev.vocscript.dictation` : la dictée démarre à la connexion
et redémarre d'elle-même après un plantage. « Quitter vocscript » l'arrête jusqu'à la prochaine
connexion (désinstaller : `launchctl bootout gui/$UID/dev.vocscript.dictation` puis supprimer
`~/Library/LaunchAgents/dev.vocscript.dictation.plist`). Une seule instance tourne à la fois :
rouvrir l'app alors qu'elle tourne déjà ne lance pas de second démon.

**Garder les autorisations après une mise à jour.** Signée ad hoc, l'app change d'identité à
chaque compilation : macOS oublie l'Accessibilité et le micro. Avec un certificat local nommé
`vocscript local` dans le trousseau, `install-app` signe avec lui et les autorisations tiennent
(à accorder une dernière fois après le passage au certificat) :

```sh
printf '[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=vocscript local\n[ext]\nbasicConstraints=critical,CA:false\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=critical,codeSigning\n' > /tmp/vs.cnf
openssl req -x509 -newkey rsa:2048 -nodes -keyout /tmp/vs.key -out /tmp/vs.pem -days 3650 -config /tmp/vs.cnf
openssl pkcs12 -export -out /tmp/vs.p12 -inkey /tmp/vs.key -in /tmp/vs.pem -name "vocscript local" \
  -passout pass:x -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1
security import /tmp/vs.p12 -k ~/Library/Keychains/login.keychain-db -f pkcs12 -P x -T /usr/bin/codesign
rm /tmp/vs.key /tmp/vs.p12 /tmp/vs.cnf /tmp/vs.pem
```

`VOCSCRIPT_SIGN_IDENTITY` choisit une autre identité (ex. un certificat Apple Development).

Au démarrage, la bulle d'état affiche « vocscript prêt » quelques secondes. Sur un MacBook à
encoche, l'icône de la barre des menus peut être masquée s'il y a trop d'icônes : faites-la
glisser avec ⌘ vers l'horloge, macOS retient sa position.

Le mécanisme reprend celui de Willow Voice, sur la touche **Fn** (touche Globe) :

- **Maintenir Fn** : push-to-talk, le texte est inséré au relâchement.
- **Double appui sur Fn** : mains libres, sans rester appuyé. Un nouvel appui sur Fn termine
  et insère. **Échap** annule.
- Une bulle en bas de l'écran indique l'état (vu-mètre, « Mains libres · Fn pour terminer »,
  « Transcription… »). Elle ne prend jamais le focus et laisse passer les clics.
- Une combinaison (Fn+flèche, Fn+Suppr…) ne déclenche rien. Un appui isolé sur Fn ne dicte
  rien non plus, mais affiche un bref rappel (« Un seul appui sur Fn… ») : on voit que la
  touche a été reçue (`tap_hint = false` le retire).
- Les appuis sont lus à l'heure où la touche a bougé, pas à l'heure où vocscript les traite :
  un Mac ralenti (mémoire pleine, swap) ne transforme plus un double appui en appui isolé.
- **Rien ne se perd en silence.** Micro impossible à ouvrir, micro coupé (muet) ou qui
  n'envoie que des zéros, prise sans voix, modèle indisponible : la bulle le dit en orange,
  pendant la prise quand c'est possible. Une prise faite pendant le chargement du modèle
  (juste après le lancement) attend son tour au lieu d'être refusée.
- **Durée maximale d'une dictée** : 10 min par défaut (`[dictation] max_duration_s`, en
  secondes). Elle s'annonce : 2 min avant, la bulle prend un liseré et une jauge orange qui se
  vide, avec le temps restant (un son discret) ; dans les 30 dernières secondes, tout passe au
  rouge et la bulle compte les secondes (un second son). À la limite, la prise s'arrête, une
  notification le dit et le texte dicté jusque-là arrive. Pour une limite courte, l'alerte
  commence au dernier quart (au moins 30 s) ; sous une minute, pas d'alerte.
- **Fn+Espace** : **mode Enregistrement** (voir plus bas), l'équivalent du bouton
  d'enregistrement de ChatGPT.
- Raccourci classique optionnel (`hotkey`, aucun par défaut ; ex. `"alt+space"`) : maintenir = push-to-talk, appui bref = mains libres.
- `⌥ ⇧ Espace` : **mode commande**. Sélectionnez un texte, dictez une instruction
  (« traduis en anglais », « rends plus formel »), le résultat remplace la sélection. Sans
  sélection, le texte demandé est rédigé. Nécessite un LLM local.
- Insertion par presse-papiers + ⌘V (presse-papiers restauré), frappe simulée ou copie seule.
- Espace automatique entre deux dictées consécutives dans la même application.
- `vocscript dictate --once` : une dictée dans le terminal (Entrée pour finir), texte sur la
  sortie standard (`vocscript dictate --once | pbcopy`). `--from-file` remplace le micro.

Réglages macOS :

- **Micro** et **Accessibilité** pour le terminal qui lance vocscript, ou pour `vocscript.app`.
  L'Accessibilité sert au collage (⌘V) et à l'écoute de la touche Fn.
- Réglages Système > Clavier > « Appuyer sur la touche Globe pour » : **Ne rien faire**. Sinon un
  appui sur Fn ouvre aussi le sélecteur d'emojis ou change la source de saisie.
- Quittez Willow Voice (ou tout autre outil sur Fn) pour éviter une double dictée.
- Clavier externe sans Fn : `trigger_key = "right_option"` (ou `right_command`,
  `right_control`, `right_shift`) dans `[dictation]`.

`vocscript doctor` vérifie ces points.

#### Quand la dictée ne répond pas : le journal

`~/Library/Logs/vocscript.log` (lisible par vous seul) garde une ligne datée par événement, sans
jamais le texte dicté : version et date du binaire au lancement, chaque décision sur la touche
avec ses durées, chaque prise ignorée avec son motif et ses mesures.

```
2026-11-25 21:24:51.637 Fn : double appui → mains libres (1er appui 118 ms, intervalle 147 ms)
2026-11-25 21:24:52.906 micro : « Casque » n'envoie que du silence — micro coupé ?
2026-11-25 21:24:57.853 Fn : appui isolé de 124 ms, sans second appui sous 350 ms : rien n'est dicté
2026-11-25 21:24:58.081 Fn : nouvel appui 581 ms après un appui isolé (délai de double appui : 350 ms) — double appui trop lent ?
```

- « double appui trop lent ? » revient souvent : augmentez `double_tap_ms` dans `[dictation]`.
- « boucle principale en retard » ou « appui traité avec N ms de retard » : le Mac est saturé
  (mémoire, swap).
- « saisie sécurisée de macOS activée par … » : un champ de mot de passe ou l'option « Secure
  Keyboard Entry » d'un terminal retient les touches ; Fn peut rester sans effet tant qu'elle dure.
- Aucune ligne récente : le démon ne tourne pas (il ne se lance à la connexion qu'avec
  `install-app --login`).

`VOCSCRIPT_LOG` change le fichier ; `VOCSCRIPT_LOG_TEXT=1` y remet le texte des dictées, pour un
diagnostic ponctuel.

### Mode Enregistrement (Fn+Espace)

Pour une réunion, un appel ou une note vocale, sans quitter l'application en cours :

1. **Fn+Espace** lance l'enregistrement et affiche, en haut à droite, une **pastille discrète** :
   point rouge, chrono, vu-mètre et quatre boutons (pause, terminer, masquer, agrandir).
   Agrandir ouvre le panneau complet (transcription en direct par blocs d'environ 8 s) ; le
   tiret le réduit de nouveau en pastille. **Masquer (œil barré)** cache la pastille ou le
   panneau : l'enregistrement continue et **Fn+Espace la réaffiche** (sans rien arrêter) ; un
   second Fn+Espace, pastille visible, termine.
2. **Pause / Reprendre**, puis **Terminer** (bouton carré ou Fn+Espace à nouveau). Dans le
   panneau, la croix propose de supprimer.
3. Transcription complète du fichier (VAD, recherche en faisceau), puis **compte rendu** par le
   LLM local s'il est activé (`[recorder] summary = "resume"` : résumé, points clés, décisions,
   actions, questions ouvertes). Une dictée faite pendant cette transcription passe à la fin de
   la fenêtre de 30 s en cours au lieu d'attendre la fin du fichier, puis la transcription
   reprend là où elle s'était arrêtée (une seule source ; pas encore pour micro + audio système).
4. Fin de transcription : un son, une notification « ajouté au dépôt » (sujet, durée,
   nom du fichier ; elle reste dans le Centre de notifications) et la pastille verte avec le
   sujet pendant 30 s. Un clic sur la pastille ouvre le
   panneau : compte rendu, transcription, **Copier**, **Ouvrir** (éditeur HTML avec lecture
   synchronisée), **Dossier** (le .txt du dépôt dans le Finder) et **Nouveau**.
5. La transcription complète est déposée dans le **dépôt** (voir plus bas).
6. **Un essai à jeter ?** La corbeille dans la pastille (deux appuis au même endroit) ou dans le panneau
   supprime l'enregistrement : le .txt du dépôt, le dossier (audio, exports) et l'entrée
   d'historique. Pendant la transcription, la pastille affiche « Supprimé » puis se ferme, et
   le traitement s'arrête à la fin de l'étape en cours : pas de compte rendu LLM si la
   suppression arrive avant son envoi, et jamais d'historique, d'exports, de dépôt ni de
   webhook ; l'audio est effacé à ce moment-là. Un appel LLM déjà parti va à son terme : il ne
   peut pas être rappelé, sa réponse est jetée.

**Deux réunions à la suite.** Pendant la transcription d'un enregistrement, Fn+Espace (ou le
bouton « Nouvel enregistrement ») en démarre un autre tout de suite (un second Fn+Espace dans
la seconde qui suit l'arrêt est pris pour un double appui et ne lance rien). Le précédent se termine en
arrière-plan : notification et ajout au dépôt comme d'habitude, sans carillon tant que
le nouvel enregistrement tourne. Le texte en direct du nouveau continue de s'afficher.

**Micro muet.** Si le micro est coupé à l'ouverture, ou n'envoie plus rien pendant 3 s, la
pastille passe à l'orange (« muet ») et le panneau dit pourquoi ; si rien n'a encore été capté,
une notification et un son préviennent, pour ne pas enregistrer une réunion entière de silence.
vocscript ne réactive jamais un micro à votre place.

La pastille et le panneau sont « non activants », comme Spotlight : cliquer sur leurs boutons
ne retire pas le focus à votre application. Ils sont aussi **absents des partages d'écran et
des captures** (`hide_from_capture`, vérifié avec `screencapture` sur macOS 14). Un script peut
démarrer ou terminer un enregistrement : `pkill -USR1 -f "vocscript dictate"`. Chaque enregistrement crée un dossier
`~/Documents/vocscript/AAAA-MM-JJ_HHhMMSS/` (audio WAV écrit au fil de l'eau, TXT, SRT, JSON,
HTML) et entre dans l'historique. On peut dicter avec Fn pendant un enregistrement : les
dictées passent en priorité devant la transcription en direct.

```toml
[recorder]
dir = ""                 # vide = ~/Documents/vocscript
system_audio = ""        # "BlackHole" : enregistre aussi le son de la visio (stéréo micro/système)
summary = "resume"       # "actions", "chapitres", "" = pas de compte rendu
live = true
max_minutes = 240
discreet = true          # pastille ; false = panneau complet dès le départ
hide_from_capture = true # invisible dans Zoom, Meet, Teams… et les captures d'écran
depot = "~/Documents/vocscript/Depot"   # "" = pas de dépôt
```

### Dépôt des transcripts (pour vos agents IA)

Chaque enregistrement dépose sa transcription complète dans un dossier commun, en texte brut,
nommé d'après la date, l'heure et le sujet principal :

```
~/Documents/vocscript/Depot/
├── LISEZMOI.md                                              format décrit pour les agents
├── 2026-11-08_09h05_point-hebdo-planning-recette.txt
└── 2026-11-08_14h32_active-directory-bloodhound-kerberoasting.txt
```

```
Sujet      : Active Directory, BloodHound, Kerberoasting
Date       : 2026-11-08 14:32
Durée      : 47 min 12 s
Voix       : Moi, Interlocuteur
Langue     : fr
Mots-clés  : Active Directory, BloodHound, Kerberoasting, service, compte
Modèle     : large-v3-turbo-q5_0
Audio      : /Users/…/Documents/vocscript/2026-11-08_14h3205/enregistrement.wav
Exports    : /Users/…/Documents/vocscript/2026-11-08_14h3205
Historique : vocscript history show 42

=== Transcription ===

[00:00] Moi : Bon, on fait le point sur l'audit Active Directory du client.
[00:03] Interlocuteur : Hier soir on a lancé BloodHound sur le domaine…
```

- **Sujet** : rédigé par le LLM s'il est activé ; sinon tiré du texte (termes du
  dictionnaire, noms propres répétés, ce qui est annoncé en début de réunion, mots fréquents
  hors mots vides). Il sert aussi de titre dans l'historique.
- Tri alphabétique = tri chronologique ; un `=== Compte rendu ===` précède la transcription
  quand un LLM l'a rédigé.
- Un .txt visible est toujours complet : il est écrit sous un nom caché puis renommé d'un coup.
- `vocscript record -t` dépose aussi ; `vocscript transcribe fichier.m4a --depot` y ajoute un
  enregistrement fait ailleurs (téléphone, dictaphone).

**Skill pour vos agents IA.** Réglages > Enregistrement > *Skill pour vos agents IA* >
**Installer** (ou `vocscript skill install`) écrit le skill `vocscript-depot` dans le dossier de
skills de chaque agent présent (`~/.claude/skills`, `~/.codex/skills`, `~/.agents/skills`). Il
indique le chemin réel du dépôt, le format des fichiers, comment chercher, et deux règles :
lecture seule, et rien n'est envoyé hors du Mac sans votre accord. Rien n'est installé sans ce
clic ; `vocscript skill status` montre où il est, `vocscript skill uninstall` (ou la
désinstallation de vocscript) le retire. Un skill du même nom que vous auriez écrit vous-même
n'est jamais touché. Après un changement de dossier du dépôt, le bouton propose de le mettre à
jour.

### Qui parle ? (diarisation, un seul micro)

Avec micro + audio système (visio), les voix viennent des canaux : `Moi` et `Interlocuteur`.
Avec un seul micro (réunion en salle, téléphone), la **diarisation** les sépare d'après le
timbre : `Voix 1`, `Voix 2`… et `Moi` une fois ta voix apprise.

```sh
vocscript models download diarisation    # une fois : ≈ 113 Mo (pyannote 3.0, TitaNet-small, ERes2NetV2)
vocscript diarize t13 -n 2               # étiquette une transcription de l'historique (audio gardé)
vocscript diarize t13 --dry-run          # aperçu sans rien modifier
vocscript voix moi t13 "Voix 2"          # « Voix 2, c'est moi » : elle s'appellera Moi ensuite
vocscript transcribe reunion.m4a --voix 3
```

- Automatique pour Fn+Espace sans audio système, `vocscript record` et les enregistrements du
  téléphone dès que les modèles sont là (`[transcribe] diarize = true`). Avec `false`, un
  enregistrement est traité environ deux fois plus vite (ni diarisation ni second modèle chargé
  pour l'alignement des mots) ; `vocscript diarize t<ID>` étiquette alors les voix à la demande,
  mais ligne par ligne seulement (l'horodatage des mots n'est pas gardé) : pour couper au bon
  mot, retranscrire l'audio avec `--diarize`.
- Méthode : pyannote découpe les tours (première passe volontairement sur-découpée), puis chaque
  tour reçoit une empreinte ERes2NetV2 ; on retire l'empreinte moyenne de l'enregistrement (la
  part du micro et de la pièce, commune à toutes les voix), on regroupe (UPGMA), et les tours de
  plus de 3 s sont relus par fenêtres de 2 s pour y retrouver les répliques de l'autre voix.
  Les mots sont placés par alignement DTW de Whisper pour couper les lignes au bon mot.
- Mesuré sur 21 conversations françaises à deux voix (corpus Simsamu, licence MIT) : **3 % de
  mots attribués à la mauvaise voix** (16 % avec la première version, qui fusionnait parfois les
  deux voix). Nombre de voix estimé juste dans 28 cas sur 30 (1 à 4 voix).
- Coût : la transcription d'un enregistrement diarisé est ~40 % plus lente (DTW, sans flash
  attention ; la dictée n'est pas touchée), plus ≈ 5 min de diarisation pour 40 min d'audio (M3).
- Tout reste local (sherpa-onnx, ONNX sur le CPU). Seule ton empreinte est gardée
  (`voix/moi.json`, un vecteur de nombres, pas d'audio) ; celles des autres voix disparaissent
  après le calcul.
- Limites : une réplique d'un ou deux mots (« oui », « non ») peut rester collée à la voix
  voisine ; deux voix très proches au même micro se confondent davantage. Donner le nombre de
  voix (`-n`) aide. `vocscript diarize t<ID>` sur une transcription sans horodatage des mots
  (anciennes) étiquette ligne par ligne, sans couper les lignes.
- Pas encore pour l'écoute continue (elle ne garde pas l'audio).

**Corriger les voix.** Hub (menu « Ouvrir le hub ») › Transcripts › un enregistrement › **Écouter et
corriger les voix**, ou directement `vocscript hub --transcript t13`. Lecture synchronisée avec
l'audio ; un clic sur le nom d'une ligne passe à la voix suivante, Maj+clic donne la même voix
à toute une plage, les touches 1, 2… attribuent la voix de la ligne surlignée pendant l'écoute,
le crayon renomme une voix partout (« Voix 1 » → « Alice »). Chaque correction est enregistrée seule
dans l'historique, les exports du dossier de l'enregistrement et le .txt du dépôt. Une ligne
corrigée à la main (cochée) est gardée par `vocscript diarize`, et chaque groupe reprend le nom qu'il
recouvre : relancer la diarisation ne défait pas les corrections. Un prénom reste une étiquette
du transcript : aucune empreinte n'est gardée pour les autres voix.

### Écoute continue

Menu de la barre d'état › **Écoute continue** : le micro intégré reste ouvert. Chaque
conversation est transcrite au fil de l'eau, puis déposée dans le dépôt et l'historique
quand le silence revient (3 min par défaut). **L'audio n'est jamais écrit sur le disque** : il
vit en mémoire le temps d'être transcrit. Le choix du menu est gardé d'un lancement à l'autre.

- **Tri sur le Mac, presque gratuit** : seuil d'énergie adaptatif (le fond sonore est le minimum
  glissant sur 5 s : un ventilateur ou une clim ne déclenche rien), puis Silero VAD sur les seules
  prises candidates. La parole retenue est recollée en fenêtres de 28 s au plus : Whisper calcule
  toujours 30 s, une fenêtre pleine coûte autant qu'une courte.
- **Pas de doublon** : l'écoute s'interrompt pendant une dictée Fn et un enregistrement Fn+Espace.
- **Micro intégré par défaut** : ouvrir le micro d'AirPods les ferait passer en mode appel (son
  dégradé). `input_device` pour un autre micro.
- Une conversation de moins de `min_words` mots (télé de passage, bribes) n'est pas déposée ;
  au-delà de `max_minutes`, un nouveau fichier commence.
- Dans le dépôt : `Source : écoute continue · Microphone MacBook Pro`, sans lignes `Audio` ni
  `Exports`. Aucune notification : le journal garde une ligne par dépôt (sujet, durée, nombre
  de mots), jamais le texte.
- Quitter vocscript dépose d'abord la conversation en cours (45 s au plus).

```toml
[listen]
gap_minutes = 3.0
min_words = 8
summary = "resume"               # compte rendu par le LLM local, si activé
```

```sh
vocscript listen                         # au premier plan, texte affiché, Ctrl+C dépose
vocscript listen --file essai.wav        # même chaîne sur un fichier (sans micro ni haut-parleurs)
vocscript listen --dry-run               # sans rien écrire (ni dépôt ni historique)
```

Mesure (29 s de parole, turbo, faisceau 5) : 3,5 s sur un M3 (Metal), de quoi suivre une
conversation continue.

Limites : toute voix est transcrite (télé, radio, voisins de bureau) et les voix ne sont pas
séparées. Écouter des personnes à leur insu tombe sous l'article 226-1 du Code pénal, même sans
garder l'audio : coupez l'écoute chez un client ou en réunion confidentielle.

### Chaîne de post-traitement

`nettoyage déterministe → dictionnaire → [LLM du profil → dictionnaire] → snippets`

- Hésitations supprimées (« euh », « hum », « um »…).
- Commandes vocales : « nouvelle ligne », « à la ligne », « point à la ligne », « nouveau
  paragraphe », « puce », « efface ça » (supprime la phrase précédente). Elles ne sont
  reconnues qu'isolées par la ponctuation : « l'erreur est à la ligne 42 » reste intact.
  La ponctuation dictée (« virgule »…) est désactivable (`cleanup.spoken_punctuation`).
- Profils : `brut` (sans LLM), `propre`, `email`, `message`, `prompt` (pour agents de code),
  `notes`, `anglais` (traduction Whisper locale), plus vos profils personnalisés.
- Règles par application (`[[app_rules]]`, bundle id ou nom) : profil et mode d'insertion.
- Si le LLM échoue ou est refusé, le texte nettoyé est inséré quand même : aucune dictée perdue.

### Dictionnaire personnel

```sh
vocscript dict add Kerberoasting BloodHound "Entra ID" OSCP
vocscript dict replace "mimi katz" Mimikatz        # trouve aussi « MimiKatz », « mimi-katz »
vocscript dict snippet "ma signature" "Cordialement,\nPrénom Nom"
vocscript dict import termes.txt                   # un terme par ligne, ou « source => cible »
```

Les termes servent de prompt à Whisper et à une correction approximative prudente
(« blood hound » → « BloodHound », « kerberoastin » → « Kerberoasting »).

### Corrections apprises toutes seules

Après une dictée collée dans un champ, corrigez simplement le mot mal écrit (« kubernetis » →
« Kubernetes ») : vocscript relit le champ pendant `learn_seconds` (90 s) grâce à
l'autorisation Accessibilité, repère le mot remplacé et l'ajoute au dictionnaire (remplacement,
plus vocabulaire si c'est un nom propre). Une bulle « Appris : kubernetis → Kubernetes » le signale ;
l'entrée, marquée « appris le … », se retire dans le hub › Mots & corrections.

- Seul compte un passage d'un à trois mots remplacé par une **graphie voisine**, entouré de mots
  restés en place. Une phrase réécrite, un mot changé pour un autre, une majuscule ou une
  coupure de ligne de terminal ne déclenchent rien.
- Un **mot courant n'est jamais appris** (« manger » → « mangé ») : la forme fautive doit être
  rare dans l'historique.
- Le champ est lu en mémoire, jamais écrit ni journalisé. La surveillance s'arrête à la dictée
  suivante, quand le texte disparaît (message envoyé) ou au bout du délai.
- Lisible : champs natifs, navigateurs, iTerm2, applications Electron (Claude). Une
  application qui n'expose pas son texte est simplement ignorée.
- `[dictation] learn_corrections = false` le désactive. Diagnostic :
  `open -n -W --stdout /tmp/p.txt ~/Applications/vocscript.app --args ax-probe --pid <PID>`.

### LLM local (facultatif)

```toml
[llm]
enabled = true
base_url = "http://127.0.0.1:11434/v1"   # Ollama ; LM Studio : http://127.0.0.1:1234/v1
model = "qwen2.5:7b-instruct"
```

Toute API compatible OpenAI convient. Un fournisseur distant (BYOK, clé dans
`VOCSCRIPT_LLM_API_KEY`) n'est accepté que si `general.local_only = false`.

## Transcription de fichiers

```sh
vocscript transcribe reunion.m4a -f md,srt,html,docx
vocscript transcribe ~/Enregistrements/ -o ~/Transcriptions --skip-existing   # lot
vocscript transcribe appel.wav --channels "Moi,Client"   # stéréo : un intervenant par canal
vocscript transcribe cours.mp4 --from 10:00 --to 25:00 --pauses 2 --timestamps
vocscript transcribe https://youtu.be/… --allow-network
vocscript transcribe note.m4a --stdout txt | pbcopy
vocscript transcribe reunion.m4a --summary resume        # synthèse par LLM local
```

- Exports : TXT, SRT, VTT, JSON (horodatage au mot avec `--words`), Markdown, CSV, DOCX, et
  **HTML autonome** : texte éditable, horodatages cliquables, surlignage pendant la lecture,
  recherche, vitesse, téléchargement du texte corrigé (aucune ressource externe).
- Segments longs redécoupés en phrases (sous-titres lisibles, `--max-chars`).
- Hallucinations connues de Whisper sur le silence filtrées (« Sous-titres réalisés par la
  communauté d'Amara.org »…).
- Attribution par canal : sans casque, l'écho de l'interlocuteur capté par le micro est retiré.

## Réunions

```sh
vocscript record --live -t                      # micro, aperçu en direct, transcription finale
vocscript record --system --live -t --summary resume
```

`--system` capture l'audio de l'ordinateur via un périphérique de bouclage
([BlackHole](https://github.com/ExistentialAudio/BlackHole) + périphérique multi-sortie dans
Configuration audio et MIDI). Le WAV est stéréo (gauche : micro, droite : système) : la
transcription finale attribue « Moi » / « Interlocuteur » (`transcribe.channel_speakers`).
Le WAV est écrit au fil de l'eau : un arrêt brutal ne perd pas l'enregistrement.

## Automatisation

| Besoin | Commande |
| --- | --- |
| Dossier surveillé | `vocscript watch ~/a-transcrire -o ~/transcriptions -f md --after move --move-to ~/traites` (ou sections `[[watch]]`) |
| API HTTP | `vocscript serve` → `http://127.0.0.1:8177/docs`, spécification OpenAPI sur `/openapi.json` |
| Compatible OpenAI | `POST /v1/audio/transcriptions` : tout client OpenAI peut utiliser vocscript avec `base_url = http://127.0.0.1:8177/v1` |
| MCP | `claude mcp add vocscript -- $(which vocscript) mcp` (outils : transcribe_file, search_transcripts, get_transcript, search_dictations, clean_text, list_models) |
| Webhooks | `[[webhooks]]` : POST/PUT JSON ou Markdown après chaque transcription, en-tête d'authentification, nouvelles tentatives |
| Obsidian | `-f md -o ~/Vault/Réunions` ou `transcribe.output_dir` |

L'API refuse d'écouter hors de `127.0.0.1` sans jeton. `server.token` ouvre toute l'API.

## Historique

Tout est stocké dans `~/Library/Application Support/vocscript/history.sqlite` (recherche plein
texte, insensible aux accents) :

```sh
vocscript history dictations -q "rapport"
vocscript history transcripts -q kerberoasting
vocscript history show 12 -f srt
vocscript history redo 34 --profile email      # re-traite l'audio conservé d'une dictée
vocscript history stats                        # volume, latence p50/p95
vocscript history delete t12 --files           # + le .txt du dépôt et le dossier audio/exports
```

Conservation : `history.retention_days`, `history.audio_retention_days` (audio des dictées
conservé seulement si `dictation.keep_audio = true`).

## Hub (vue d'ensemble dans le navigateur)

```bash
vocscript hub            # http://127.0.0.1:8188 ; aussi : menu de la barre d'état › Ouvrir le hub
```

Une page locale pour tout consulter d'un coup :

- **Vue d'ensemble** : mots captés, dictées, temps gagné sur le clavier, minutes transcrites
  par jour et par source (écoute passive, réunions, téléphone, fichiers), heures où l'on parle,
  applications où l'on dicte, mots les plus fréquents. Période : 7, 30, 90 jours ou tout.
- **Écoute passive** : jour par jour, une frise des conversations captées, leurs mots-clés et
  un résumé de chacune. Sans LLM, le résumé est fait d'**extraits** (les phrases qui portent
  les sujets récurrents) ; avec `[llm]` activé, le compte rendu du LLM, que l'on peut aussi
  demander après coup depuis un transcript.
- **Transcripts** : liste, recherche plein texte, filtre par source, lecture horodatée.
- **Dictées** : les dernières dictées, le texte brut quand le post-traitement l'a modifié.
- **Mots & corrections** : taper un mot (« kubernetis ») montre où et comment il a été transcrit,
  les **graphies voisines** trouvées dans l'historique, et permet de le **corriger une fois
  pour toutes** (remplacement) ou de l'ajouter au vocabulaire. Le dictionnaire est relu à
  chaque dictée : la correction vaut dès la suivante. Un champ d'essai montre ce que le
  dictionnaire fait d'une phrase.

Rien ne sort de la machine : écoute sur 127.0.0.1 uniquement (toute autre adresse est
refusée), en-tête `Host` vérifié, écritures refusées depuis une autre origine, aucune
ressource externe. Le hub s'arrête seul après 30 min sans requête (`--keep` pour le garder).

Comptes rendus manquants : `vocscript hub --summarize-missing ecoute` (ou `tout`) les fait
rédiger par le LLM configuré.

## Banc d'essai (protocole de la section 07 du comparatif Willow)

```
corpus/
  termes.txt                 # termes critiques, un par ligne
  technique/t01.m4a  t01.txt # audio + transcription de référence
  redaction/r01.wav  r01.txt
willow/technique/t01.txt     # sorties d'une autre app pour les mêmes extraits
```

```sh
vocscript bench corpus --models large-v3-turbo-q5_0,small-q5_1 --runs 3 --dict \
    --external Willow=willow --external Handy=handy -o resultats.csv
vocscript wer reference.txt hypothese.txt --terms termes.txt --diff
```

Le CSV de synthèse suit le format du protocole
(`app;version;mode;langue;corpus;WER_pct;CER_pct;latence_p50_ms;latence_p95_ms;erreurs_critiques;insertion_ok_pct;notes`),
avec un CSV détaillé par extrait et par passage (ordre mélangé, graine fixe). WER et CER sont
calculés sur texte normalisé (casse, ponctuation, apostrophes), en micro-moyenne par corpus.

### Mesures indicatives (MacBook Pro M3, 16 Go, turbo q5_0)

Corpus synthétique de 3 extraits (voix `say`) : ordres de grandeur seulement, à refaire avec
votre voix et votre jargon.

| Réglage (mode dictée) | WER « technique » | WER « rédaction » | Latence (prise de 4 à 10 s) |
| --- | --- | --- | --- |
| Sans dictionnaire | 32,6 % | 0 % | ~1,8 s |
| Avec dictionnaire | 10,9 % | 0 % | ~1,8 s |
| Avec dictionnaire + `fast_encoder` | 8,7 % | 33 % (« vendredi » mal reconnu) | ~0,5 à 0,9 s |

`dictation.fast_encoder` (activé par défaut, dictée uniquement, jamais pour les fichiers)
limite l'encodeur de Whisper à la durée de la prise. Il divise la latence par 2 à 3, avec un
effet sur la précision qui varie selon l'extrait. Comparez sur votre voix avec `bench` et
`bench --full-encoder`, puis choisissez.

## Ce qui n'est pas (encore) fait

- Notifications : elles passent par `osascript` et portent donc l'icône de l'Éditeur de script,
  pas celle de vocscript.
- Micro débranché en cours d'enregistrement : l'alerte s'affiche, mais vocscript ne bascule pas
  seul sur un autre micro.
- Quitter pendant la transcription d'un enregistrement l'interrompt : l'audio reste dans son
  dossier, à reprendre avec `vocscript transcribe <fichier> --depot`.
- Distribution : application compilée et publiée par GitHub Actions, installée par `install.sh`,
  mais ni signée par un compte développeur Apple ni notarisée (d'où l'installation par commande).
- Diarisation acoustique (séparer plusieurs voix sur un même canal) et empreintes vocales
  entre réunions. Seule l'attribution par canal est disponible.
- Capture de l'audio système sans périphérique de bouclage (ScreenCaptureKit / Core Audio taps).
- Détection automatique des appels Zoom/Teams/Meet, intégration calendrier, captures d'écran
  avec OCR, application iOS (Safari coupe le micro écran verrouillé).
- Moteurs autres que Whisper (Parakeet, Qwen3-ASR…).
- Contexte d'écran (lecture du texte autour du curseur) pour la dictée.
- Écoute continue : pause automatique quand le Mac joue du son sur ses haut-parleurs,
  plages horaires, coupure sur un réseau donné (chez un client).

## Architecture

| Module | Rôle |
| --- | --- |
| `audio/` | décodage (symphonia, repli ffmpeg), rééchantillonneur polyphase en flux, capture cpal, WAV |
| `asr/` | moteur whisper.cpp, VAD Silero avec remise à l'échelle des horodatages, catalogue de modèles |
| `text/` | nettoyage, dictionnaire, client LLM, sujet principal (`topic.rs`), WER/CER |
| `depot.rs` | dépôt : nom `AAAA-MM-JJ_HHhMM_sujet.txt`, en-tête, écriture atomique |
| `listen.rs` | écoute continue : tri de la parole, fenêtres, conversations |
| `dictate/` | démon : touche Fn (CGEventTap), raccourcis, bulle d'état, panneau d'enregistrement (NSPanel + WebView), barre des menus, insertion |
| `pipeline.rs` | chaîne fichier : découpe, canaux, segments, webhooks, URL |
| `export.rs` | TXT, SRT, VTT, JSON, MD, HTML, CSV, DOCX |
| `store.rs` | historique SQLite + FTS5 |
| `record.rs`, `watch.rs`, `server.rs`, `mcp.rs`, `bench.rs` | commandes correspondantes |

Note technique : whisper.cpp n'applique son VAD intégré que dans `whisper_full()`, pas dans
`whisper_full_with_state()` qu'utilise whisper-rs. vocscript exécute donc lui-même le VAD,
transcrit les seules zones de parole et remet les horodatages à l'échelle du fichier d'origine.

Tests : `cargo test` (automate de la touche Fn, file de reconnaissance, mesures du micro,
nettoyage, dictionnaire, WER, exports, rééchantillonnage, garde réseau, sujet principal, dépôt).
Licence : MIT (voir [LICENSE](../LICENSE)).
`VOCSCRIPT_HOME` isole configuration, modèles et historique (tests, profils multiples).
`VOCSCRIPT_DEBUG=1` affiche les journaux de whisper.cpp.
