# Lecteur PDF

Un lecteur de PDF pour Windows, macOS et Linux, écrit entièrement en Rust : interface [egui](https://github.com/emilk/egui), moteur PDF [hayro](https://github.com/LaurenzV/hayro). Un seul fichier exécutable, sans installateur.

## Installer

Il n'y a pas de version toute faite à télécharger : on compile le programme soi-même, une fois.

Prérequis : [Rust](https://rustup.rs) 1.88 ou plus récent.

```sh
git clone https://github.com/daoudfares/pdfreader.git
cd pdfreader
cargo build --release
```

### Windows

1. Le programme est `target\release\pdfreader.exe`. Copiez-le dans un dossier où il restera, par exemple `Documents\Lecteur PDF`.
2. Double-cliquez dessus pour le lancer.
3. Pour ouvrir vos PDF d'un double-clic : dans le lecteur, **Options → Associer les fichiers PDF à ce lecteur**, puis choisissez « Lecteur PDF » pour `.pdf` dans la fenêtre de Windows qui s'ouvre.

Si vous déplacez le fichier ensuite, refaites l'étape 3.

### macOS

Il faut aussi les outils de développement d'Apple : `xcode-select --install`.

Le programme est `target/release/pdfreader`. Lancez-le depuis le Terminal, en lui donnant un PDF si vous voulez :

```sh
./target/release/pdfreader document.pdf
```

Sur macOS, le code compile mais le programme n'a pas encore été essayé sur un Mac. Il n'y a ni impression, ni association des fichiers PDF : un PDF ne s'ouvre pas dans le lecteur depuis le Finder.

### Linux

Il faut aussi un compilateur C pour l'édition de liens : paquet `build-essential` sur Debian et Ubuntu, ou son équivalent.

Le programme est `target/release/pdfreader`, à lancer comme sur macOS :

```sh
./target/release/pdfreader document.pdf
```

Sur Linux aussi, le code compile mais le programme n'a pas encore été essayé. Il n'y a ni impression, ni association des fichiers PDF. Le bouton **Ouvrir** passe par `xdg-desktop-portal`, présent sur GNOME et KDE ; sans lui, glissez le PDF dans la fenêtre ou donnez-le en argument.

## Utiliser

Ouvrez un PDF avec le bouton **Ouvrir**, ou en le glissant dans la fenêtre.

| Pour | Faites |
| --- | --- |
| Changer de page | flèches gauche et droite, `Page préc.` et `Page suiv.`, `Début`, `Fin`, ou le numéro de page dans la barre |
| Zoomer | `Ctrl` + molette, `Ctrl` `+`, `Ctrl` `-` ; `Ctrl` `0` revient au zoom automatique |
| Chercher un mot | `Ctrl` `F`, puis `Entrée` et `Maj` `Entrée` pour passer d'un résultat à l'autre |
| Copier du texte | sélectionnez-le à la souris, puis `Ctrl` `C` |
| Suivre un lien | cliquez dessus ; l'adresse s'affiche au survol |
| Voir les pages en petit | bouton **Miniatures** |
| Voir la table des matières | bouton **Sommaire** |
| Tourner les pages | bouton **Pivoter** |
| Lire dans le noir | **Options → Mode nuit** |
| Imprimer (Windows) | bouton **Imprimer** ou `Ctrl` `P` |

Sur macOS, utilisez `Cmd` à la place de `Ctrl`.

La recherche ignore les majuscules et les accents. Un PDF protégé demande son mot de passe à l'ouverture.

## Limites

- Certains PDF complexes peuvent mal s'afficher : le moteur est plus jeune que ceux des lecteurs habituels.
- L'impression envoie les pages sous forme d'images.
- Pas d'annotations ni de formulaires à remplir.

## Développer

```sh
cargo run --release   # lancer
cargo test            # tests
```

Le dossier `tauri-version/` contient une ancienne version, qui n'est plus utilisée.
