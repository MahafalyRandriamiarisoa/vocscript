---
name: vocscript-depot
description: Retrouver et lire les transcriptions de réunions, d'appels, de notes vocales et de conversations enregistrées par vocscript sur ce Mac. Elles sont rangées en .txt dans le dépôt de vocscript (__DEPOT__). Utilise ce skill dès que l'utilisateur parle d'une réunion, d'un appel, d'une note vocale ou d'un enregistrement : « la réunion de ce matin », « qu'est-ce qui s'est dit sur … », « retrouve l'échange où on parlait de … », « fais le compte rendu / la liste des actions de la dernière réunion », « cherche dans mes réunions », « qu'est-ce que j'ai dit tout à l'heure ? », ou mentionne vocscript ou son dépôt.
---

<!-- Installé par vocscript (Réglages > Enregistrement > Agents IA). Retirer : vocscript skill uninstall -->

# Dépôt des transcriptions vocscript

vocscript transcrit localement, sur ce Mac, les enregistrements de l'utilisateur (Fn+Espace,
`vocscript record --transcribe`, écoute continue, fichiers transcrits avec `--depot`). Chaque
enregistrement dépose sa transcription complète, en texte brut UTF-8, dans un seul dossier :

```
__DEPOT__
```

Le fichier `LISEZMOI.md` de ce dossier décrit le format ; il fait foi si ce skill diffère.

## Fichiers

- Nom : `AAAA-MM-JJ_HHhMM_sujet-principal.txt` (date et heure du début de l'enregistrement).
  L'ordre alphabétique est l'ordre chronologique : le plus récent est le dernier.
- Un .txt visible est toujours complet (écrit sous un nom caché, puis renommé). Un
  enregistrement en cours de transcription n'apparaît qu'à la fin.
- En-tête de lignes `Clé : valeur`, puis une ligne vide :

```
Sujet      : Point hebdo, planning de recette
Date       : 2026-11-08 09:05
Durée      : 32 min 10 s
Voix       : Voix 1, Voix 2
Langue     : fr
Mots-clés  : recette, planning, livraison
Modèle     : large-v3-turbo-q5_0
Audio      : /Users/…/Documents/vocscript/2026-11-08_09h0512/enregistrement.wav
Exports    : /Users/…/Documents/vocscript/2026-11-08_09h0512
Historique : vocscript history show 42

=== Compte rendu ===        ← seulement si un LLM l'a rédigé
…

=== Transcription ===

[00:00] Voix 1 : Bon, on fait le point sur la recette.
[00:04] Voix 2 : La livraison est prévue jeudi.
```

- `Source` n'apparaît que pour une conversation captée par l'écoute continue
  (`écoute continue · <micro>` : pas d'audio gardé, pas de voix).
- Voix : `Moi` / `Interlocuteur` (micro + audio système), sinon `Voix 1`, `Voix 2`… (diarisation,
  un seul micro). Un prénom a été donné ou corrigé par l'utilisateur lui-même : il est sûr. Les
  numéros ne désignent personne : ne devinez pas qui parle.
- La transcription automatique fait des erreurs (noms propres, termes techniques) : citez le
  texte tel quel et signalez un passage douteux plutôt que de le corriger en silence.

## Retrouver un enregistrement

```sh
D="__DEPOT__"
ls "$D" | tail -5                                   # les 5 plus récents
ls "$D" | grep 2026-11-08                           # une journée
grep -il "^Mots-clés.*recette" "$D"/*.txt           # par mot-clé de l'en-tête
grep -il "livraison" "$D"/*.txt                     # dans tout le texte
grep -l "^Source *: écoute continue" "$D"/*.txt     # conversations de l'écoute continue
```

Pour « la dernière réunion », prenez le dernier fichier par ordre alphabétique et vérifiez sa
date. Pour une période (« ce matin », « hier »), filtrez par le préfixe de date du nom.

## Règles

- **Lecture seule.** Ne modifiez, ne renommez et ne déplacez aucun fichier du dépôt. Pour
  corriger les voix ou supprimer un enregistrement, renvoyez l'utilisateur vers la fenêtre
  vocscript (Transcriptions), ou, s'il le demande explicitement :
  `vocscript history delete <id> --files` (l'id est sur la ligne `Historique`).
- **Confidentialité.** Ces transcriptions peuvent contenir des informations personnelles ou
  professionnelles sensibles. Elles ne quittent pas le Mac : ne les envoyez à aucun service
  externe (API, LLM en ligne, partage) sans l'accord explicite de l'utilisateur.
- Si le dossier est vide ou absent : aucun enregistrement n'a encore été transcrit, ou le dépôt
  est désactivé ou déplacé (Réglages > Enregistrement > Dépôt des transcriptions).
