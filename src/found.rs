// SPDX-License-Identifier: GPL-3.0-or-later
//! Which mod put an icon on the map, and what the kinds of icons are called.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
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

/// The kinds seen so far, kept from start to start. Up to 0.4.1 a third column held what was taken for an icon's text; it is not read.
pub fn parse(text: &str) -> BTreeSet<Kind> {
    let line = |line: &str| {
        let mut part = line.split('\t');
        let (owner, sprite) = (part.next()?, u32::from_str_radix(part.next()?, 16).ok()?);
        let good = !owner.is_empty() && owner.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
        good.then(|| Kind { owner: owner.into(), sprite })
    };
    text.lines().filter_map(line).collect()
}

pub fn write(kinds: &BTreeSet<Kind>) -> String {
    kinds.iter().map(|k| format!("{}\t{:08X}\n", k.owner, k.sprite)).collect()
}

/// Puts `text` in the file's place in one go: whatever goes wrong, the old file stays whole.
pub fn replace(file: &Path, text: &str) -> io::Result<()> {
    let new = file.with_extension("new");
    fs::write(&new, text).and_then(|()| fs::rename(&new, file)).inspect_err(|_| {
        let _ = fs::remove_file(&new);
    })
}

/// Linux on x86-64, the only system mods run on.
const O_NONBLOCK: i32 = 0o4000;
const O_NOFOLLOW: i32 = 0o40_0000;

/// The text of a regular file of at most `most` bytes. Links, pipes and devices are not read, and opening one never waits.
pub fn regular(path: &Path, most: u64) -> Option<String> {
    let file = OpenOptions::new().read(true).custom_flags(O_NOFOLLOW | O_NONBLOCK).open(path).ok()?;
    // Asked of the open file, not of its name, which may stand for another one by now.
    if !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= most) {
        return None;
    }
    let mut raw = Vec::new();
    file.take(most + 1).read_to_end(&mut raw).ok()?;
    (raw.len() as u64 <= most).then(|| String::from_utf8(raw).ok()).flatten()
}

/// Names of sprites, and the mods whose scripts use them.
#[derive(Default)]
pub struct Names {
    sprites: BTreeMap<u32, String>,
    scripts: BTreeMap<u32, BTreeSet<String>>,
    mods: BTreeMap<String, String>,
    /// Bytes of scripts looked through so far.
    looked: u64,
}

const KNOWN: [&str; 24] = [
    "blip_door", "blip_car", "blip_boat", "blip_plane", "blip_van", "blip_taxi", "blip_garage", "blip_cash", "blip_cash_stash",
    "blip_clock", "blip_drugs_pack", "blip_location_drugs", "blip_lock", "blip_law", "blip_npc", "blip_npc_large", "blip_npc_target",
    "blip_objective", "blip_player_dead", "blip_store_gun", "blip_wanted_star", "blip_weapon_pistol", "blip_emoji_skull", "blip_pool",
];
/// Files larger than these are not looked through, and no more than this of all scripts together.
const LARGEST_SCRIPT: u64 = 2 << 20;
const LARGEST_LIST: u64 = 256 << 10;
const ALL_SCRIPTS: u64 = 128 << 20;
/// The mod that runs all scripts. Its own ones hold lists of sprites for the others, which say nothing about whose an icon is.
const VISE: &str = "vise";

/// What a script says outright: a text in quotes, or a number.
#[derive(PartialEq, Eq, Debug)]
enum Word<'a> {
    Text(&'a str),
    Number(&'a str),
}

/// The texts and numbers in a Lua script. Comments, names of variables and fields, and the keys of tables are none.
fn words(script: &str) -> Vec<Word<'_>> {
    let (b, mut out, mut i) = (script.as_bytes(), Vec::new(), 0);
    // Where a long bracket such as [[ or [==[ begins: its inside, and its end.
    let long = |at: usize| {
        let equals = b.get(at + 1..)?.iter().take_while(|c| **c == b'=').count();
        let from = at + equals + 2;
        (b[at] == b'[' && b.get(from - 1) == Some(&b'[')).then(|| {
            let close = format!("]{}]", "=".repeat(equals));
            script[from..].find(&close).map_or((from, b.len(), b.len()), |n| (from, from + n, from + n + close.len()))
        })
    };
    while i < b.len() {
        match b[i] {
            b'-' if b.get(i + 1) == Some(&b'-') => {
                i = match b.get(i + 2).and_then(|_| long(i + 2)) {
                    Some((_, _, end)) => end,
                    None => script[i..].find('\n').map_or(b.len(), |n| i + n),
                };
            }
            b'[' if long(i).is_some() => {
                let (from, to, end) = long(i).unwrap_or_default();
                out.push(Word::Text(&script[from..to]));
                i = end;
            }
            quote @ (b'"' | b'\'' | b'`') => {
                let (from, mut to) = (i + 1, i + 1);
                while to < b.len() && b[to] != quote && b[to] != b'\n' {
                    to += if b[to] == b'\\' { 2 } else { 1 };
                }
                let to = to.min(b.len());
                i = (to + 1).min(b.len());
                let key = script.get(i..).and_then(|rest| rest.trim_start().strip_prefix(']')?.trim_start().strip_prefix('='));
                let is_key = key.is_some_and(|rest| !rest.starts_with('=')) && script[..from - 1].trim_end().ends_with('[');
                if let Some(text) = script.get(from..to).filter(|_| !is_key) {
                    out.push(Word::Text(text));
                }
            }
            c if c.is_ascii_alphanumeric() || c == b'_' => {
                let n = b[i..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'_').count();
                if c.is_ascii_digit() {
                    out.push(Word::Number(&script[i..i + n]));
                }
                i += n;
            }
            _ => i += 1,
        }
    }
    out
}

impl Names {
    /// Looks through the folders of all mods: their names, and the sprites in their scripts.
    pub fn read(mods: &Path) -> Self {
        let mut all = Self::default();
        for name in KNOWN {
            all.sprites.insert(hash(name), name.to_owned());
        }
        let switches = regular(&mods.join(".pengvin/state.toml"), LARGEST_LIST);
        for dir in fs::read_dir(mods).into_iter().flatten().flatten().map(|e| e.path()) {
            let Some(id) = dir.file_name().and_then(|n| n.to_str()).filter(|n| !n.starts_with('.')) else { continue };
            let Some(about) = regular(&dir.join("mod.toml"), LARGEST_LIST) else { continue };
            let name = about.lines().find_map(|l| l.strip_prefix("name")?.trim_start().strip_prefix('=')?.trim().strip_prefix('"')?.split('"').next());
            all.mods.insert(id.to_owned(), name.unwrap_or(id).to_owned());
            let scripts = dir.join("scripts");
            if switches.as_ref().is_none_or(|s| is_on(s, id)) && fs::symlink_metadata(&scripts).is_ok_and(|m| m.is_dir()) {
                all.scripts_in(&scripts, id, 0);
            }
        }
        all
    }

    fn scripts_in(&mut self, dir: &Path, id: &str, depth: u8) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            // What the entry itself is: a link is neither a folder nor a file.
            let (path, Ok(kind)) = (entry.path(), entry.file_type()) else { continue };
            if kind.is_dir() && depth < 4 {
                self.scripts_in(&path, id, depth + 1);
            } else if kind.is_file()
                && path.extension().is_some_and(|e| e == "luau" || e == "lua")
                && self.looked < ALL_SCRIPTS
                && let Some(text) = regular(&path, LARGEST_SCRIPT)
            {
                self.looked += text.len() as u64;
                self.script(&text, id);
            }
        }
    }

    fn script(&mut self, text: &str, id: &str) {
        for word in words(text) {
            let sprite = match word {
                Word::Text(text) => {
                    let name = text.to_ascii_lowercase();
                    let plain = name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
                    if !plain || name.strip_prefix("blip_").is_none_or(str::is_empty) {
                        continue;
                    }
                    let h = hash(&name);
                    self.sprites.insert(h, name);
                    h
                }
                Word::Number(number) => {
                    let digits = number.strip_prefix("0x").or_else(|| number.strip_prefix("0X")).map(|n| n.replace('_', ""));
                    let Some(h) = digits.filter(|n| n.len() == 8).and_then(|n| u32::from_str_radix(&n, 16).ok()) else { continue };
                    h
                }
            };
            if id != VISE {
                self.scripts.entry(sprite).or_default().insert(id.to_owned());
            }
        }
    }

    pub fn has(&self, id: &str) -> bool {
        self.mods.contains_key(id)
    }

    fn name<'a>(&'a self, id: &'a str) -> &'a str {
        self.mods.get(id).map_or(id, String::as_str)
    }

    /// What the menu calls a kind: the mod and the icon. For VISE it is the one mod whose scripts use the sprite; of several it stays VISE.
    pub fn label(&self, kind: &Kind) -> String {
        let scripts = self.scripts.get(&kind.sprite).filter(|ids| kind.owner == VISE && ids.len() == 1);
        let owner = self.name(scripts.and_then(BTreeSet::first).unwrap_or(&kind.owner));
        let mut label = match self.sprites.get(&kind.sprite) {
            Some(name) => format!("{owner}: {}", name.trim_start_matches("blip_").replace('_', " ")),
            None => format!("{owner}: icon {:08X}", kind.sprite),
        };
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

/// Whose code a page is, as far as it was asked. Most words on a stack are no code at all, so this is emptied when it is full.
#[derive(Default)]
pub struct Pages(HashMap<u64, Option<String>>);

impl Pages {
    const MOST: usize = 4096;

    pub fn of(&mut self, at: u64, look: impl FnOnce() -> Option<String>) -> Option<String> {
        if self.0.len() >= Self::MOST && !self.0.contains_key(&(at >> 12)) {
            self.0.clear();
        }
        self.0.entry(at >> 12).or_insert_with(look).clone()
    }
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
        let kinds = parse("vi-interiors\tC9BCB24A\nvise\t12\n\nbad owner\t1\nvise\tzz\n../x\t1\n");
        assert_eq!(kinds.len(), 2);
        assert_eq!(parse(&write(&kinds)), kinds);
        assert_eq!(kinds.first().unwrap().key(), "icon_vi-interiors_c9bcb24a");
    }

    /// `_BLIP_SET_TEXT` is given an object of the title, whose text is behind the pointer at +0x18. 0.4.1 read the object itself.
    #[test]
    fn what_was_read_of_a_text_object_is_not_shown() {
        #[repr(C)]
        struct Text {
            table: usize,
            other: [u64; 2],
            inner: *const u8,
        }
        let object = Text { table: 0x1_4142_4344, other: [0; 2], inner: c"Enterable Home".as_ptr().cast() };
        // SAFETY: the object's own first bytes.
        let first = unsafe { std::slice::from_raw_parts((&raw const object).cast::<u8>(), 4) };
        assert_eq!((first, object.table >> 32, object.other[0], object.inner.is_null()), (&b"DCBA"[..], 1, 0, false));
        let old = format!("vise\tC9BCB24A\t{}\n", String::from_utf8_lossy(first));
        let kinds = parse(&old);
        assert_eq!(Names { sprites: BTreeMap::from([(0xC9BC_B24A, "blip_door".into())]), ..Names::default() }.label(kinds.first().unwrap()), "vise: door");
        assert_eq!(write(&kinds), "vise\tC9BCB24A\n", "and is gone from the file");
    }

    #[test]
    fn the_file_is_replaced_whole_or_not_at_all() {
        let dir = folder_for("replace");
        let file = dir.join("icons.txt");
        replace(&file, "one").unwrap();
        replace(&file, "two").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "two");
        // A folder is where the new file would go: nothing can be written.
        fs::create_dir(dir.join("icons.new")).unwrap();
        assert!(replace(&file, "three").is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "two");
        fs::remove_dir_all(dir).unwrap();
    }

    fn folder_for(test: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("quiet-radar-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_regular_files_of_a_sane_size_are_read() {
        let mods = folder_for("files");
        let (good, bad) = (mods.join("good/scripts"), mods.join("bad"));
        fs::create_dir_all(&good).unwrap();
        fs::create_dir_all(&bad).unwrap();
        let pipe = |at: &Path| assert!(std::process::Command::new("mkfifo").arg(at).status().unwrap().success());
        fs::write(mods.join("good/mod.toml"), "name = \"Good\"\n").unwrap();
        fs::write(good.join("a.luau"), "icon('blip_store_gun')").unwrap();
        // None of these may be followed, waited for or read.
        fs::write(mods.join("outside.txt"), "icon('blip_outside')").unwrap();
        std::os::unix::fs::symlink(mods.join("outside.txt"), good.join("link.luau")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", good.join("endless.lua")).unwrap();
        pipe(&good.join("pipe.luau"));
        pipe(&bad.join("mod.toml"));
        let large = fs::File::create(good.join("large.luau")).unwrap();
        large.set_len(LARGEST_SCRIPT + 1).unwrap();
        fs::create_dir(mods.join("far")).unwrap();
        fs::write(mods.join("far/b.luau"), "icon('blip_far')").unwrap();
        std::os::unix::fs::symlink(mods.join("far"), good.join("more")).unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        let at = mods.clone();
        std::thread::spawn(move || tell.send(Names::read(&at)));
        let names = told.recv_timeout(std::time::Duration::from_secs(10)).expect("waits for a pipe");
        assert!(names.has("good") && !names.has("bad"));
        let used = |name: &str| names.scripts.contains_key(&hash(name));
        assert_eq!(["blip_store_gun", "blip_outside", "blip_far"].map(used), [true, false, false]);
        assert_eq!(["link.luau", "endless.lua", "pipe.luau", "a.luau"].map(|f| regular(&good.join(f), 99).is_some()), [false, false, false, true]);
        assert!(regular(Path::new("/proc/self/status"), 9).is_none(), "one that says it is empty and is not");
        assert!(regular(&good.join("large.luau"), LARGEST_SCRIPT).is_none() && regular(&good.join("large.luau"), LARGEST_SCRIPT + 1).is_some());
        fs::remove_dir_all(mods).unwrap();
    }

    #[test]
    fn pages_do_not_pile_up() {
        let mut pages = Pages::default();
        for at in 0..20_000u64 {
            assert_eq!(pages.of(at << 12, || Some(at.to_string())), Some(at.to_string()));
            assert!(pages.0.len() <= Pages::MOST);
        }
        assert_eq!(pages.of(19_999 << 12 | 5, || None), Some("19999".into()), "one page is asked once");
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
    fn only_what_a_script_says_outright_counts() {
        let script = r#"
            -- "blip_comment" 0x11111111
            --[[ 'blip_block' ]] --[==[ ]] "blip_block" ]==]
            job.blip_car = blip_boat(x0x22222222, 0x33333333)
            t = { ["blip_key"] = 1, blip_field = 'BLIP_CAR', ["a"] = t["blip_index"] }
            s = "it's \" blip_inside" .. [[blip_long]] .. `blip_tick`
            n = "\\" + 0Xab_cd_ef_01 -- ö "ü
            m = 'open
            last = "ä"#;
        let texts: Vec<_> = words(script).into_iter().filter_map(|w| if let Word::Text(t) = w { Some(t) } else { None }).collect();
        assert_eq!(texts, ["BLIP_CAR", "blip_index", "it's \\\" blip_inside", "blip_long", "blip_tick", "\\\\", "open", "ä"]);
        let numbers: Vec<_> = words(script).into_iter().filter_map(|w| if let Word::Number(n) = w { Some(n) } else { None }).collect();
        assert_eq!(numbers, ["0x33333333", "1", "0Xab_cd_ef_01"]);
        for odd in ["", "-", "--", "--[", "[", "[=", "[[", "\"", "\"\\", "[==[ä", "--[[ä", "'\\ä"] {
            words(odd);
        }
    }

    #[test]
    fn scripts_name_their_sprites_and_themselves() {
        let mut names = Names::default();
        for (id, name) in [("vise", "VISE"), ("gang", "Gang War"), ("trailer", "VISE Trailer"), ("contractor", "The Contractor")] {
            names.mods.insert(id.into(), name.into());
        }
        names.script("local a = \"blip_store_gun\" local b = 0x12345678", "gang");
        // As the two mods have it, and VISE's own lists for all of them.
        names.script("blip_sprite = \"BLIP_CAR\",", "trailer");
        names.script("job.blip_car = blip_on(h) -- a picture's name (as \"blip_store_gun\")", "contractor");
        names.script("return { \"blip_store_gun\", \"blip_car\", \"blip_lock\", 0x12345678, 0x0000BEEF }", "vise");
        let kind = |owner: &str, sprite| Kind { owner: owner.into(), sprite };
        assert_eq!(names.label(&kind("vise", hash("blip_store_gun"))), "Gang War: store gun");
        assert_eq!(names.label(&kind("vise", hash("blip_car"))), "VISE Trailer: car");
        assert_eq!(names.label(&kind("vise", 0x1234_5678)), "Gang War: icon 12345678");
        assert_eq!(names.label(&kind("vise", hash("blip_lock"))), "VISE: lock", "only in VISE's own list");
        assert_eq!(names.label(&kind("vise", 0xBEEF)), "VISE: icon 0000BEEF");
        assert_eq!(names.label(&kind("gone", 7)), "gone: icon 00000007");
        names.script("icon('blip_store_gun')", "contractor");
        assert_eq!(names.label(&kind("vise", hash("blip_store_gun"))), "VISE: store gun", "two use it");
        assert_eq!(names.label(&kind("gang", hash("blip_store_gun"))), "Gang War: store gun");
    }
}
