// SPDX-License-Identifier: GPL-3.0-or-later
//! Which mod put an icon on the map, and what the kinds of icons are called.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::Path;

/// The title's 32-bit hash of a name in small letters.
pub fn hash(name: &str) -> u32 {
    let mut h = 0u32;
    for c in name.bytes() {
        h = h.wrapping_add(u32::from(c));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// One kind of icon: the mod's folder and the sprite.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Kind {
    pub owner: String,
    pub sprite: u32,
}

impl Kind {
    /// What the setting is saved under.
    pub fn key(&self) -> String {
        format!("icon_{}_{:08x}", self.owner, self.sprite)
    }
}

/// The kinds seen so far with a text one of their icons had, kept from start to start.
pub fn parse(text: &str) -> BTreeMap<Kind, String> {
    let line = |line: &str| {
        let mut part = line.split('\t');
        let (owner, sprite) = (part.next()?, u32::from_str_radix(part.next()?, 16).ok()?);
        let good = !owner.is_empty() && owner.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
        good.then(|| (Kind { owner: owner.into(), sprite }, part.next().unwrap_or("").to_owned()))
    };
    text.lines().filter_map(line).collect()
}

pub fn write(kinds: &BTreeMap<Kind, String>) -> String {
    kinds.iter().map(|(k, text)| format!("{}\t{:08X}\t{text}\n", k.owner, k.sprite)).collect()
}

/// The text of an icon as the menu can show it: one line, not too long. Empty if it is none.
pub fn tidy(raw: &[u8]) -> String {
    let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
    let text = match std::str::from_utf8(&raw[..end]) {
        Ok(text) => text,
        // The read ended inside a letter.
        Err(why) if why.error_len().is_none() => std::str::from_utf8(&raw[..why.valid_up_to()]).unwrap_or(""),
        Err(_) => "",
    };
    // What the title formats with, such as ~s~, is not for the menu.
    let plain: String = text.split('~').step_by(2).collect();
    plain.chars().filter(|c| !c.is_control()).take(40).collect::<String>().trim().to_owned()
}

/// Names of sprites, and the mods whose scripts speak of them.
#[derive(Default)]
pub struct Names {
    sprites: BTreeMap<u32, String>,
    scripts: BTreeMap<u32, BTreeSet<String>>,
    mods: BTreeMap<String, String>,
}

const KNOWN: [&str; 24] = [
    "blip_door", "blip_car", "blip_boat", "blip_plane", "blip_van", "blip_taxi", "blip_garage", "blip_cash", "blip_cash_stash",
    "blip_clock", "blip_drugs_pack", "blip_location_drugs", "blip_lock", "blip_law", "blip_npc", "blip_npc_large", "blip_npc_target",
    "blip_objective", "blip_player_dead", "blip_store_gun", "blip_wanted_star", "blip_weapon_pistol", "blip_emoji_skull", "blip_pool",
];
/// Scripts larger than this are not looked through.
const LARGEST: u64 = 2 << 20;

impl Names {
    /// Looks through the folders of all mods: their names, and the sprites in their scripts.
    pub fn read(mods: &Path) -> Self {
        let mut all = Self::default();
        for name in KNOWN {
            all.sprites.insert(hash(name), name.to_owned());
        }
        let switches = std::fs::read_to_string(mods.join(".pengvin/state.toml")).ok();
        for dir in std::fs::read_dir(mods).into_iter().flatten().flatten().map(|e| e.path()) {
            let Some(id) = dir.file_name().and_then(|n| n.to_str()).filter(|n| !n.starts_with('.')) else { continue };
            let Ok(about) = std::fs::read_to_string(dir.join("mod.toml")) else { continue };
            let name = about.lines().find_map(|l| l.strip_prefix("name")?.trim_start().strip_prefix('=')?.trim().strip_prefix('"')?.split('"').next());
            all.mods.insert(id.to_owned(), name.unwrap_or(id).to_owned());
            if switches.as_ref().is_none_or(|s| is_on(s, id)) {
                all.scripts_in(&dir.join("scripts"), id, 0);
            }
        }
        all
    }

    fn scripts_in(&mut self, dir: &Path, id: &str, depth: u8) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let (path, Ok(kind)) = (entry.path(), entry.file_type()) else { continue };
            if kind.is_dir() && depth < 4 {
                self.scripts_in(&path, id, depth + 1);
            } else if path.extension().is_some_and(|e| e == "luau" || e == "lua")
                && entry.metadata().is_ok_and(|m| m.len() <= LARGEST)
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                self.script(&text, id);
            }
        }
    }

    fn script(&mut self, text: &str, id: &str) {
        for word in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
            let sprite = if word.len() > 5 && word.starts_with("blip_") {
                let word = word.to_ascii_lowercase();
                let h = hash(&word);
                self.sprites.insert(h, word);
                h
            } else if let Some(h) = word.strip_prefix("0x").filter(|h| h.len() == 8).and_then(|h| u32::from_str_radix(h, 16).ok()) {
                h
            } else {
                continue;
            };
            self.scripts.entry(sprite).or_default().insert(id.to_owned());
        }
    }

    pub fn has(&self, id: &str) -> bool {
        self.mods.contains_key(id)
    }

    fn name<'a>(&'a self, id: &'a str) -> &'a str {
        self.mods.get(id).map_or(id, String::as_str)
    }

    /// What the menu calls a kind: the mod, or for VISE those of its scripts that speak of the sprite, and the icon.
    pub fn label(&self, kind: &Kind, text: &str) -> String {
        let scripts = self.scripts.get(&kind.sprite).filter(|_| kind.owner == "vise");
        let owner = match scripts {
            Some(ids) if ids.len() <= 3 => ids.iter().map(|id| self.name(id)).collect::<Vec<_>>().join(" / "),
            _ => self.name(&kind.owner).to_owned(),
        };
        let icon = match self.sprites.get(&kind.sprite) {
            Some(name) => name.trim_start_matches("blip_").replace('_', " "),
            None => format!("icon {:08X}", kind.sprite),
        };
        let mut label = if text.is_empty() { format!("{owner}: {icon}") } else { format!("{owner}: {text} ({icon})") };
        while label.len() > 200 {
            label.pop();
        }
        label
    }
}

/// Whether a mod is switched on in the launcher's list.
fn is_on(switches: &str, id: &str) -> bool {
    switches.lines().filter_map(|l| l.split_once('=')).any(|(key, on)| key.trim().trim_matches('"') == id && on.trim() == "true")
}

#[repr(C)]
struct DlInfo {
    file: *const c_char,
    base: *mut c_void,
    name: *const c_char,
    at: *mut c_void,
}
unsafe extern "C" {
    fn dladdr(at: *const c_void, info: *mut DlInfo) -> c_int;
}

/// The mod whose library holds the code at `at`.
pub fn library(at: u64, mods: &str) -> Option<String> {
    let mut info = DlInfo { file: std::ptr::null(), base: std::ptr::null_mut(), name: std::ptr::null(), at: std::ptr::null_mut() };
    // SAFETY: looks an address up, whatever it is, and fills `info`.
    if unsafe { dladdr(at as *const c_void, &raw mut info) } == 0 || info.file.is_null() {
        return None;
    }
    // SAFETY: the loader's own string, which lives as long as the library does; mods are not unloaded while one of them runs.
    let file = unsafe { CStr::from_ptr(info.file) }.to_str().ok()?;
    folder(file, mods)
}

/// The mod's folder in the path of its library.
fn folder(file: &str, mods: &str) -> Option<String> {
    let (id, _) = file.strip_prefix(mods.trim_end_matches('/'))?.strip_prefix('/')?.split_once('/')?;
    (!id.is_empty()).then(|| id.to_owned())
}

/// Whose call this is: the mod that most of the return addresses on the stack belong to, and of two the nearer.
pub fn owner(stack: &[u64], mut of: impl FnMut(u64) -> Option<String>) -> Option<String> {
    let mut seen: Vec<(String, u32)> = Vec::new();
    // User code lies below 2^47; small numbers are none.
    for at in stack.iter().filter(|at| (0x1_0000_0000..0x8000_0000_0000).contains(*at)) {
        let Some(id) = of(*at) else { continue };
        match seen.iter_mut().find(|(known, _)| *known == id) {
            Some((_, n)) => *n += 1,
            None => seen.push((id, 1)),
        }
    }
    let most = seen.iter().map(|(_, n)| *n).max()?;
    seen.into_iter().find(|(_, n)| *n == most).map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_hashed_as_the_title_does() {
        assert_eq!(hash("blip_door"), 0xC9BC_B24A);
        assert_eq!(hash("blip_style_safehouse"), 0xFA79_D23F);
        assert_eq!(hash("blip_modifier_short_range"), 0x5252_1B55);
        assert_eq!(hash("blip_modifier_pause_map_only"), 0xB170_E8AF);
        assert_eq!(hash("blip_modifier_hidden"), 0xB946_AEF0);
    }

    #[test]
    fn kinds_survive_the_file_and_rubbish_does_not() {
        let kinds = parse("vi-interiors\tC9BCB24A\tEnterable Home\nvise\t12\n\nbad owner\t1\tx\nvise\tzz\n../x\t1\n");
        assert_eq!(kinds.len(), 2);
        assert_eq!(parse(&write(&kinds)), kinds);
        assert_eq!(kinds.keys().next().unwrap().key(), "icon_vi-interiors_c9bcb24a");
    }

    #[test]
    fn a_text_is_one_short_line() {
        assert_eq!(tidy(b"~g~Gun ~s~shop\0rest"), "Gun shop");
        assert_eq!(tidy("Häuser\0".as_bytes()), "Häuser");
        assert_eq!(tidy(&"ä".as_bytes()[..1]), "");
        assert_eq!(tidy(&[0xFF, 1, 2]), "");
        assert_eq!(tidy(&[b'a'; 90]).len(), 40);
    }

    #[test]
    fn the_mod_with_most_of_the_stack_is_the_owner() {
        let of = |at: u64| match at >> 32 {
            1 => Some("old".to_owned()),
            2 => Some("doors".to_owned()),
            _ => None,
        };
        assert_eq!(owner(&[5, 1 << 32, 2 << 32, 3 << 32, (2 << 32) + 9], of), Some("doors".into()));
        assert_eq!(owner(&[2 << 32, 1 << 32], of), Some("doors".into()), "the nearer of two");
        assert_eq!(owner(&[7, u64::MAX, 0], of), None);
    }

    #[test]
    fn a_library_tells_its_folder() {
        assert_eq!(folder("/x/mods/vi-interiors/libvi.so", "/x/mods"), Some("vi-interiors".into()));
        assert_eq!(folder("/x/mods/vise/a/b.so", "/x/mods/"), Some("vise".into()));
        assert_eq!(folder("/usr/lib/libc.so.6", "/x/mods"), None);
        assert_eq!(folder("/x/mods2/a/b.so", "/x/mods"), None);
    }

    #[test]
    fn only_a_mod_that_is_on_counts() {
        let list = "[mods]\nvise = true\n\"a.b\" = true\ngang = false\n";
        assert_eq!(["vise", "a.b", "gang", "gone"].map(|id| is_on(list, id)), [true, true, false, false]);
    }

    #[test]
    fn scripts_name_their_sprites_and_themselves() {
        let mut names = Names::default();
        names.mods.insert("vise".into(), "VISE".into());
        names.mods.insert("gang".into(), "Gang War".into());
        names.script("local a = \"blip_store_gun\" local b = 0x12345678", "gang");
        let kind = |owner: &str, sprite| Kind { owner: owner.into(), sprite };
        assert_eq!(names.label(&kind("vise", hash("blip_store_gun")), ""), "Gang War: store gun");
        assert_eq!(names.label(&kind("vise", 0x1234_5678), "Base"), "Gang War: Base (icon 12345678)");
        assert_eq!(names.label(&kind("vise", 7), ""), "VISE: icon 00000007");
        assert_eq!(names.label(&kind("gone", 7), ""), "gone: icon 00000007");
    }
}
