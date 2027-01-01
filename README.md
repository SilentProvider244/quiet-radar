# Quiet Radar

Decide where map icons show up. Side job icons (green, with a $) and banks no longer stick to the edge of the radar: they show up only when you are close (about 150 m) and stay on the big map. Icons that **other mods** put on the map are found by themselves, and you choose for each kind where it is shown. Story missions and your waypoint are left alone.

> **This mod is designed to work on a NON-OFFICIAL port of GTA VI on PC.**
> It may be unstable or not work properly.
>
> This mod contains:
>
> - No files belonging to Rockstar Games
> - No port or files required for a port
> - No bypassing of anti-piracy protections

## Settings

Under **Mods > Quiet Radar**:

- **Side jobs only when close** (on)
- **Banks only when close** (on)
- **Missions only when close** (off): mission icons too, main missions included
- **Icons of other mods**: one setting for all of them, which starts as *As the mod has it*
- One setting for **each kind of icon** a mod uses, named after the mod and the icon, for example "VI Interiors: door". A kind is added the first time it is seen and is in the menu from the next start
- **Write the icon list to the log** (off): only needed to find out about another icon

The choices for mods' icons are:

| Choice | Radar | Big map |
|---|---|---|
| As the mod has it | as the mod made it | as the mod made it |
| Only when close | near | yes |
| Only on the big map | no | yes |
| Hidden | no | no |

Mods that are written as VISE scripts all run inside VISE. Their icons are named after the mod whose scripts use them, or "VISE" when that is not clear.

## How it works

Once a second the mod looks through the list of map icons and puts one of the game's own rules on those you chose: "short range", "pause map only" or "hidden". Going back to *As the mod has it* takes the rule away again. Nothing is written to your save.

To know which mod an icon belongs to, it listens to the game's three commands that make an icon. The kinds seen are kept in `icons.txt` in the mod's data folder. It only runs on game version 1.0.2.1.

The game's own icons are picked by their style. The switches for jobs, banks and missions are only for those: an icon a mod made follows its own setting, and *As the mod has it* leaves it alone.

## Build

    cargo build --release --locked

You need Rust. Copy `mod.toml` and `target/release/libquiet_radar.so` into a folder `quiet-radar` in PengVIn's `mods` folder, then switch the mod on in the launcher.

## Licence

GPL-3.0-or-later, see [LICENSE](LICENSE). `crates/pengvin-mod` is PengVIn's mod SDK, GPL-3.0-or-later. Not affiliated with or endorsed by Rockstar Games or Take-Two Interactive.
