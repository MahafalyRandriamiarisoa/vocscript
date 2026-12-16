# Recette sur un Mac vierge

Ce qui ne peut pas être testé automatiquement (autorisations macOS, touche Fn, Gatekeeper).
À faire sur le Mac cible, ou sur une session macOS neuve (Réglages Système > Utilisateurs et groupes).
Compter 15 minutes. Cocher chaque ligne ; noter ce qui diffère.

## 1. Installation

- [ ] Terminal : `curl -fsSL https://raw.githubusercontent.com/MahafalyRandriamiarisoa/vocscript/main/install.sh | bash`
- [ ] Aucune alerte « impossible de vérifier le développeur ».
- [ ] La fenêtre **Bienvenue dans vocscript** s'ouvre seule ; icône vocscript dans le Dock.

## 2. Assistant

- [ ] **Modèle** : « Conseillé pour ce Mac » est présélectionné ; le téléchargement avance (barre) puis passe à l'étape suivante.
- [ ] **Micro** : « Autoriser » → la demande de macOS apparaît → « Autorisé » s'affiche.
- [ ] **Accessibilité** : « Autoriser » → Réglages Système s'ouvre sur Accessibilité → activer vocscript →
      vocscript se relance seul et revient sur l'assistant, ligne « Autorisé ».
- [ ] **Touche Globe** : si « À régler », « Ouvrir Clavier » → « Appuyer sur la touche Globe pour » : Ne rien faire → « Prête ».
- [ ] **Essai** : cliquer dans le champ, maintenir Fn, parler, relâcher → le texte apparaît dans le champ.
- [ ] **Terminer** → vue d'ensemble.

## 3. Fenêtre

- [ ] Taper du texte dans un champ (ex. Dictionnaire > recherche), ⌘A, ⌘C, ⌘V fonctionnent.
- [ ] ⌘, ouvre les Réglages ; ⌘W ferme la fenêtre ; l'icône du Dock disparaît.
- [ ] Barre des menus > vocscript > Ouvrir vocscript… rouvre la fenêtre.
- [ ] Réglages > Dictée : changer « Insérer le texte » → « Réglage enregistré ».
- [ ] Réglages > Dictée : changer la touche → bandeau « Relancer maintenant » → la relance fonctionne.

## 4. Dictée et enregistrement

- [ ] Dans Notes : Fn maintenue → texte inséré au curseur ; double Fn → mains libres ; Fn → fin.
- [ ] La bulle d'état est visible, y compris au-dessus d'une app en plein écran.
- [ ] Fn + Espace → pastille d'enregistrement ; parler 20 s ; arrêter → transcription dans Transcriptions.
- [ ] Fenêtre de vocscript ouverte : la dictée Fn dans une autre app marche toujours.

## 5. Mise à jour (après la publication d'une 2e version)

- [ ] Le lendemain de l'installation (première recherche automatique) : notification « vocscript — mise à jour disponible », une seule fois ; l'icône de la barre des menus propose « Installer la version … » et À propos montre « Installer » sans rien chercher.
- [ ] Réglages > Confidentialité > « Rechercher les mises à jour » coupé : plus aucune recherche automatique (journal : plus de ligne « mises à jour : »).
- [ ] À propos > Rechercher les mises à jour → « Installer » → vocscript se relance en nouvelle version.
- [ ] Écoute continue activée et conversation en cours : « Installer » → la relance attend le dépôt de la conversation (bannière dans À propos, journal « relance différée »), puis vocscript se relance.
- [ ] **Les autorisations micro et Accessibilité sont conservées** (pas de nouvelle demande).

## 6. Désinstallation

- [ ] `curl -fsSL …/install.sh | bash -s -- --uninstall` → app supprimée ; `--purge` supprime aussi réglages et modèles.
