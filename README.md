# Minecraft — Rust Edition (v1)

Réimplémentation complète de Minecraft en Rust, pensée pour corriger
les faiblesses de Java Edition : performance (moteur voxel en Rust,
meshing avec suppression de faces cachées, chunks compressés en RLE)
et multijoueur (serveur **autoritaire** à 20 TPS : le client envoie
des *intentions*, le serveur simule la physique, valide la portée,
les lignes de vue et le temps de minage — fly/speed/instabreak/
duplication d'items deviennent impossibles côté client).

**Éditions cibles : 1.8.9** (protocole 47, pack format 1) et
**26.4 « Deep Freeze »** (protocole 778, data version 5136,
pack format 104) — constantes et différences de gameplay (cooldown
d'attaque moderne, registres gatés par édition, layouts de packs
légacy/moderne) intégrées dès la v1 dans `common/src/version.rs`.
Le protocole réseau entre *notre* client et *notre* serveur est un
protocole binaire custom (`common/src/protocol.rs`) ; l'adaptateur
wire-protocol vanilla est prévu par-dessus ces constantes.

## Arborescence

```
common/   moteur partagé : versions, blocs, monde procédural déterministe,
          physique voxel, protocole, anti-triche, skins, atlas 32px,
          lecteur de resource-packs, persistance (diffs uniquement)
client/   client wgpu + egui : prédiction de mouvement, rendu de chunks,
          modèles de joueurs texturés par leurs skins, HUD/menus
server/   serveur dédié headless (et embarqué dans le client en solo) :
          tick 20 TPS, validation autoritaire, chat/commandes,
          inventaires autoritaires, sauvegarde, annonce LAN UDP
```

Le solo **est** un multijoueur local : le client lance le serveur
embarqué sur un port loopback et s'y connecte — un seul chemin de
code pour les deux modes.

## Lancer

```sh
# Solo (serveur embarqué)
cargo run -p minecraft-client -- --solo --mode creative --seed 42

# Ou via le menu : cargo run -p minecraft-client

# Serveur dédié
cargo run -p minecraft-server -- --port 25565 --seed 42 --mode survival
# puis dans un autre terminal :
cargo run -p minecraft-client -- --connect 127.0.0.1:25565 --username Andy

# Options client : --version 1.8.9|26.4  --hardcore  --skin peau.png
#                  --pack monpack.zip   --render-distance 6
# Options serveur : --hardcore --world ./world --view-distance 5
#                   --max-players 20 --motd "..." --no-lan
```

Contrôles : WASD + souris, espace sauter (double-espace = voler en
créatif), maj = sneak/descendre, Ctrl = sprint, molette + 1-9 =
hotbar, clic gauche = miner, clic droit = poser, **E** = inventaire
(palette créative), **T** = chat, **Échap** = menu/paramètres,
**F3** = debug. Commandes chat : `/spawn`, et pour les opérateurs
`/gamemode <mode>`, `/tp x y z`.

## Modes de jeu

Survie (santé, faim, dégâts de chute, minage temporisé), Créatif
(vol, blocs instantanés, inventaire infini), Aventure (pas de
cassage), Spectateur (vol sans collision, aucune interaction).
**Hardcore** n'est pas un mode mais un drapeau sur la survie :
mort définitive → spectateur permanent.

## Skins & resource-packs

* **Skins** : PNG 64×64 (moderne) ou 64×32 (classique) acceptés,
  y compris les skins HD redimensionnés. `--skin fichier.png` ou
  champ du menu ; le PNG est relayé par le serveur aux autres
  joueurs (cosmétique uniquement, jamais une preuve d'identité en
  mode offline).
* **Resource-packs** : `.zip` ou dossier avec `pack.mcmeta`, layouts
  1.8.9 (`textures/blocks/`) **et** moderne (`textures/block/`)
  reconnus. Déposez par exemple un pack **Faithful 32×** dans
  `./resourcepacks/` : il est détecté au démarrage et remplace
  l'atlas par défaut. **Par défaut, le pack embarqué est un
  sous-ensemble Faithful 32×** (textures officielles du pack
  Faithful-32x-Java, liste exacte dans `common/src/faithful.rs`) ;
  les tuiles absentes de ce pack retombent sur des textures
  générées en code.
  Packs de mods/modpacks : hors scope v1.

## Performance & anti-triche (v1)

* Physique partagée bit-à-bit client/serveur : prédiction locale,
  corrections serveur bornées (tolérance 2,5 blocs, kick après
  violations répétées).
* Minage validé (portée + ligne de vue + temps écoulé mesuré
  serveur), pose validée (support, portée, ligne de vue, item
  réellement détenu en survie), inventaires possédés par le serveur,
  rate-limits chat/actions, entrées analogiques clampées [-1, 1].
* Monde régénéré depuis la seed ; seules les modifications des
  joueurs sont persistées (`world.dat`) — quelques Ko là où Java
  écrit des centaines de Mo.

## État v1 et feuille de route

V1 jouable : terrain procédural (biomes tempéré/chaud/gelé + grottes,
arbres, minerais — dont les blocs Deep Freeze en édition 26.4),
cycles jour/nuit, natation, chute, vie/faim, multijoueur LAN/Internet
avec découverte UDP, skins et packs décrits ci-dessus.

Prévu ensuite : adaptateur protocole vanilla 1.8.9/26.4, créatures
et IA, craft/fournaise, redstone, entités/projectiles, modèles
non-cubiques complets (JSON de modèles des packs), sons, Nether/End,
authentification comptes Microsoft en mode online, meshing glouton.

## Tests

```sh
cargo test            # commun + handshake serveur réel (TCP loopback)
```

Textures par défaut : **Faithful 32×** par l'équipe Faithful Resource
Pack — https://faithfulpack.net (licence Faithful v4, copie dans
`resourcepacks/default-faithful32/LICENSE.txt`)

Note juridique : projet de réimplémentation indépendant, sans assets
Mojang. « Minecraft » est une marque de Mojang AB/Microsoft.
