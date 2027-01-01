// SPDX-License-Identifier: GPL-3.0-or-later
//! Puts the title's own short range rule on radar icons that otherwise stick to the radar's edge.
mod found;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use pengvin_mod::config::ConfigId;
use pengvin_mod::detours::{DetourDesc, HOOK_OK};
use pengvin_mod::{Host, LogLevel, NativeMod, declare_mod};

use found::{Kind, Names};

/// Title build 1.0.2.1: the only one the offsets below are for.
const BUILD_1021: u32 = 1_794_606_036;
/// Pointer to the icon pool: +0 entries, +8 stride, +0xc capacity, +0x28 slot flags, +0x30 mask.
const POOL_RVA: usize = 0x7BC_6828;
const STRIDE: usize = 0x150;
const ADD_MODIFIER: u64 = 0x40E9_21D0_99D2_C9B5;
const REMOVE_MODIFIER: u64 = 0xC287_3E90_4FA6_2842;
const SHORT_RANGE: u32 = 0x5252_1B55; // blip_modifier_short_range
const PAUSE_MAP_ONLY: u32 = 0xB170_E8AF; // blip_modifier_pause_map_only
const HIDDEN: u32 = 0xB946_AEF0; // blip_modifier_hidden
const JOB: u32 = 0x567F_3AC3; // green, with a $
const BANK: u32 = 0xEB34_0AEA;
const MISSION: u32 = 0x3010_C163;
const TRIES: u8 = 5;

static JOBS: AtomicBool = AtomicBool::new(true);
static BANKS: AtomicBool = AtomicBool::new(true);
static MISSIONS: AtomicBool = AtomicBool::new(false);
static LIST: AtomicBool = AtomicBool::new(false);
const SWITCHES: [(&str, &str, &str, bool, &AtomicBool); 4] = [
    ("jobs", "Side jobs only when close", "The green icons with a $.", true, &JOBS),
    ("banks", "Banks only when close", "The turquoise bank icon.", true, &BANKS),
    ("missions", "Missions only when close", "Mission icons too. Off keeps them on the edge of the radar.", false, &MISSIONS),
    ("list", "Write the icon list to the log", "Once per switch-on. Only needed to find out about another icon.", false, &LIST),
];

unsafe extern "C" fn on_switch(user: usize, _id: ConfigId, value: bool) {
    if let Some(s) = SWITCHES.get(user) {
        s.4.store(value, Ordering::Relaxed);
    }
}

/// The title's commands that put an icon on the map, with the bytes they start with, and the one that gives an icon its text.
const ADDS: [(usize, [u8; 6]); 3] = [
    (0x44B_BFE0, [0x56, 0x57, 0x48, 0x83, 0xEC, 0x38]), // BLIP_ADD_FOR_COORDS
    (0x44B_C040, [0x56, 0x57, 0x48, 0x83, 0xEC, 0x58]), // BLIP_ADD_FOR_ENTITY
    (0x44B_C230, [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28]), // _BLIP_ADD_FOR_STYLE
];
const TEXT: (usize, [u8; 5]) = (0x44B_C6E0, [0x56, 0x48, 0x83, 0xEC, 0x30]); // _BLIP_SET_TEXT
/// How much of the stack is looked through for the mod that calls, and in what steps.
const STACK: usize = 24 << 10;
const STEP: usize = 512;
/// Kinds of icons the menu has room for.
const MOST: usize = 80;

const CHOICES: [&str; 4] = [
    "As the mod has it / Wie von der Mod",
    "Only when close / Nur in der Nähe",
    "Only on the big map / Nur auf der großen Karte",
    "Hidden / Ausgeblendet",
];
const AS_ALL: &str = "As set for all / Wie für alle eingestellt";
/// What all mods' icons are to do, as in [`CHOICES`].
static ALL: AtomicU32 = AtomicU32::new(0);

/// The rule for a choice; none leaves the icon to its mod.
fn rule_of(choice: u32) -> Option<u32> {
    match choice {
        1 => Some(SHORT_RANGE),
        2 => Some(PAUSE_MAP_ONLY),
        3 => Some(HIDDEN),
        _ => None,
    }
}

/// A call of one of the title's commands.
#[repr(C)]
struct Context {
    args: *mut u64,
    ret: *mut u64,
    argc: i32,
    retc: u32,
}
type Command = unsafe extern "win64" fn(*mut Context);

/// What a mod did since the last look.
enum News {
    Made { handle: u32, owner: String },
    Text { handle: u32, text: String },
}
static NEWS: Mutex<Vec<News>> = Mutex::new(Vec::new());
static ORIGINALS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static TEXT_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static WATCHER: OnceLock<Watcher> = OnceLock::new();

struct Watcher {
    host: Host,
    /// The folder all mods are in, and this one's name in it.
    mods: String,
    me: String,
    /// Whose code a page is, as far as it was asked.
    pages: Mutex<HashMap<u64, Option<String>>>,
}

impl Watcher {
    /// The mod that is calling right now.
    fn caller(&self) -> Option<String> {
        let here = 0u64;
        let (from, memory) = ((&raw const here) as usize & !7, self.host.memory());
        let mut stack = Vec::with_capacity(STACK / 8);
        let mut step = [0; STEP];
        for at in (from..from + STACK).step_by(STEP) {
            if !memory.read(at, &mut step) {
                break;
            }
            stack.extend(step.chunks_exact(8).map(|c| u64_at(c, 0)));
        }
        let mut pages = self.pages.lock().ok()?;
        found::owner(&stack, |at| {
            let page = pages.entry(at >> 12).or_insert_with(|| found::library(at, &self.mods).filter(|id| *id != self.me));
            page.clone()
        })
    }
}

/// Runs a command, and for a mod's call what comes after it. The title's own scripts call outside of the mods' turn.
///
/// # Safety
/// `ctx` is the title's, and `original` the command that was called with it.
unsafe fn watched(ctx: *mut Context, original: &AtomicUsize, after: impl FnOnce(&Watcher, &Context) -> Option<News>) {
    let original = original.load(Ordering::Acquire);
    if original == 0 {
        return;
    }
    // SAFETY: the trampoline the host gave for this command.
    unsafe { std::mem::transmute::<usize, Command>(original)(ctx) };
    let Some(watcher) = WATCHER.get().filter(|w| w.host.natives().on_script_thread()) else { return };
    // SAFETY: the caller's.
    let news = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| after(watcher, unsafe { &*ctx }))).ok().flatten();
    if let (Some(news), Ok(mut all)) = (news, NEWS.lock())
        && all.len() < 20_000
    {
        all.push(news);
    }
}

unsafe extern "win64" fn made<const N: usize>(ctx: *mut Context) {
    // SAFETY: called in the command's place.
    unsafe {
        watched(ctx, &ORIGINALS[N], |watcher, ctx| {
            let handle = (!ctx.ret.is_null()).then(|| *ctx.ret as u32).filter(|h| *h != 0)?;
            Some(News::Made { handle, owner: watcher.caller()? })
        });
    }
}

unsafe extern "win64" fn named(ctx: *mut Context) {
    // SAFETY: called in the command's place; it has two arguments, the icon and its text.
    unsafe {
        watched(ctx, &TEXT_ORIGINAL, |watcher, ctx| {
            if ctx.args.is_null() {
                return None;
            }
            let (handle, at) = (*ctx.args as u32, *ctx.args.add(1) as usize);
            let mut raw = [0; 128];
            let memory = watcher.host.memory();
            // A text at the end of readable memory is read a little at a time.
            let n = raw.chunks_mut(16).enumerate().map_while(|(i, part)| memory.read(at.checked_add(i * 16)?, part).then_some(())).count();
            let text = found::tidy(&raw[..n * 16]);
            (!text.is_empty()).then_some(News::Text { handle, text })
        });
    }
}

unsafe extern "C" fn on_all(_user: usize, _id: ConfigId, value: u32) {
    ALL.store(value, Ordering::Relaxed);
}

struct Icon {
    handle: u32,
    sprite: u32,
    range2: f32,
    flags: u32,
    rules: Vec<u32>,
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// The icon in one pool entry, if the entry is live and holds `handle`.
fn icon(entry: &[u8], handle: u32, read: &impl Fn(usize, &mut [u8]) -> bool) -> Option<Icon> {
    if u32_at(entry, 0x140) != handle || entry[0x14A] != 0 || entry[0x114] & 1 == 0 {
        return None;
    }
    let count = u32_at(entry, 0x44) as usize;
    if count == 0 || count > 16 {
        return None;
    }
    let mut raw = vec![0; count * 4];
    if !read(u64_at(entry, 0x48) as usize, &mut raw) {
        return None;
    }
    let mut sprite = [0; 4];
    let sprite_at = u64_at(entry, 0x128) as usize;
    if sprite_at == 0 || !read(sprite_at.wrapping_add(8), &mut sprite) {
        sprite = [0; 4];
    }
    Some(Icon {
        handle,
        sprite: u32_at(&sprite, 0),
        range2: f32::from_bits(u32_at(entry, 0x10C)),
        flags: u32_at(entry, 0x114),
        rules: raw.chunks_exact(4).map(|c| u32_at(c, 0)).collect(),
    })
}

/// Every icon, and the numbers of all there are: one that was made just now has neither rules nor a sprite before the title has looked
/// after it, and is not among the icons yet. Nothing if the pool does not look as expected.
fn icons(pool_at: usize, read: &impl Fn(usize, &mut [u8]) -> bool) -> Option<(Vec<Icon>, HashSet<u32>)> {
    let mut p = [0; 8];
    let mut head = [0; 0x38];
    if !read(pool_at, &mut p) || !read(u64_at(&p, 0) as usize, &mut head) {
        return None;
    }
    let (base, cap, mask) = (u64_at(&head, 0) as usize, u32_at(&head, 0xC) as usize, u32_at(&head, 0x30));
    if u32_at(&head, 8) as usize != STRIDE || cap == 0 || cap > 20_000 || mask == 0 {
        return None;
    }
    let mut flags = vec![0; cap * 4];
    if !read(u64_at(&head, 0x28) as usize, &mut flags) {
        return None;
    }
    let (mut out, mut live) = (Vec::new(), HashSet::new());
    let mut entry = [0; STRIDE];
    for i in 0..cap {
        let f = u32_at(&flags, i * 4);
        if mask & !f != 0 || f >> 31 != 0 || !read(base + i * STRIDE, &mut entry) {
            continue;
        }
        let handle = (i as u32) << 8 | f >> 24;
        if u32_at(&entry, 0x140) == handle {
            live.insert(handle);
        }
        out.extend(icon(&entry, handle, read));
    }
    Some((out, live))
}

/// The title's rule an icon is to get, if any. choice: the one for the mod's icon it is, if it is one.
fn wanted(icon: &Icon, choice: Option<u32>) -> Option<u32> {
    if let Some(rule) = choice.and_then(rule_of) {
        return Some(rule);
    }
    let near = icon.rules.iter().any(|r| match *r {
        JOB => JOBS.load(Ordering::Relaxed),
        BANK => BANKS.load(Ordering::Relaxed),
        MISSION => MISSIONS.load(Ordering::Relaxed),
        _ => false,
    });
    near.then_some(SHORT_RANGE)
}

#[derive(Default)]
struct State {
    wait: f64,
    /// Icons a rule was put on: which one, and the number of attempts.
    done: HashMap<u32, (u32, u8)>,
    listed: bool,
    said: bool,
    /// The mods' icons: whose, and the text they were given.
    owners: HashMap<u32, String>,
    texts: HashMap<u32, String>,
    /// The kinds of icons ever seen, and the settings of those that were known at the start.
    kinds: BTreeMap<Kind, String>,
    settings: HashMap<Kind, ConfigId>,
    /// The kinds have to be written.
    dirty: bool,
}

impl State {
    fn hear(&mut self, news: Vec<News>) {
        for news in news {
            match news {
                News::Made { handle, owner } => {
                    self.texts.remove(&handle);
                    self.owners.insert(handle, owner);
                }
                News::Text { handle, text } => {
                    self.texts.insert(handle, text);
                }
            }
        }
    }

    /// Lets go of the icons that are gone.
    fn forget(&mut self, live: &HashSet<u32>) {
        self.done.retain(|h, _| live.contains(h));
        self.owners.retain(|h, _| live.contains(h));
        self.texts.retain(|h, _| live.contains(h));
    }

    fn kind(&self, icon: &Icon) -> Option<Kind> {
        let owner = self.owners.get(&icon.handle).filter(|_| icon.sprite != 0)?;
        Some(Kind { owner: owner.clone(), sprite: icon.sprite })
    }

    /// Takes in the kinds not seen before, and the first text of each.
    fn learn(&mut self, all: &[Icon]) -> Vec<Kind> {
        let (mut new, mut changed, mut room) = (Vec::new(), false, MOST.saturating_sub(self.kinds.len()));
        for icon in all {
            let Some(kind) = self.kind(icon) else { continue };
            let text = self.texts.get(&icon.handle).map_or("", String::as_str);
            match self.kinds.get_mut(&kind) {
                Some(known) if known.is_empty() && !text.is_empty() => {
                    text.clone_into(known);
                    changed = true;
                }
                Some(_) => {}
                None if room > 0 => {
                    room -= 1;
                    self.kinds.insert(kind.clone(), text.to_owned());
                    new.push(kind);
                }
                None => {}
            }
        }
        self.dirty |= changed || !new.is_empty();
        new
    }
}

struct QuietRadar {
    host: Host,
    right_build: bool,
    state: Mutex<State>,
}

impl QuietRadar {
    fn file(&self) -> PathBuf {
        PathBuf::from(self.host.data_dir()).join("icons.txt")
    }

    /// Sees from now on which mod makes which icon.
    fn watch(&self, mods: &str) {
        let me = self.host.mod_id().to_owned();
        if WATCHER.set(Watcher { host: self.host, mods: mods.to_owned(), me, pages: Mutex::default() }).is_err() {
            return;
        }
        let detours = &self.host.raw().detours;
        let hook = |rva: usize, bytes: &[u8], detour: usize, original: &AtomicUsize| {
            let desc = DetourDesc {
                size: size_of::<DetourDesc>() as u32,
                flags: 0,
                target: self.host.title_base() + rva,
                expected: bytes.as_ptr(),
                expected_len: bytes.len(),
                detour,
                out_original: original.as_ptr(),
            };
            let mut handle = 0;
            // SAFETY: a command of the title 1.0.2.1, checked by its bytes, and a function called as it is.
            let code = unsafe { (detours.install)(detours.ctx, &raw const desc, &raw mut handle) };
            if code != HOOK_OK {
                self.host.log(LogLevel::Warn, &format!("command {rva:X} cannot be watched ({code}): some mods' icons stay unknown"));
            }
        };
        let made: [Command; 3] = [made::<0>, made::<1>, made::<2>];
        for (i, (rva, bytes)) in ADDS.iter().enumerate() {
            hook(*rva, bytes, made[i] as usize, &ORIGINALS[i]);
        }
        hook(TEXT.0, &TEXT.1, named as Command as usize, &TEXT_ORIGINAL);
    }

    fn rule(&self, native: u64, handle: u32, rule: u32) -> bool {
        // SAFETY: called from `tick`, on the script thread, with the native's own two arguments.
        unsafe { self.host.natives().call::<1>(native, &[u64::from(handle), u64::from(rule)]) }
            .is_some_and(|r| r[0] & 0xFF != 0)
    }
}

impl NativeMod for QuietRadar {
    fn init(host: Host) -> Result<Self, String> {
        let right_build = host.title_timestamp() == BUILD_1021;
        if !right_build {
            host.log(LogLevel::Warn, "not game build 1.0.2.1: the radar stays as it is");
        }
        Ok(Self { host, right_build, state: Mutex::default() })
    }

    fn register(&self, host: Host) -> Result<(), String> {
        let cfg = host.config();
        for (i, (key, label, text, default, value)) in SWITCHES.iter().enumerate() {
            if let Some(id) = cfg.register_bool(key, label, text, *default, Some(on_switch), i) {
                value.store(cfg.get_bool(id), Ordering::Relaxed);
            }
        }
        if !self.right_build {
            return Ok(());
        }
        let about = "Where the icons other mods put on the map are shown. Each kind has its own setting below; a new one is there from the next start. / Wo Symbole anderer Mods erscheinen. Jede Art hat unten eine eigene Einstellung, neue ab dem nächsten Start.";
        if let Some(id) = cfg.register_choice("mods", "Icons of other mods / Symbole anderer Mods", about, &CHOICES, 0, Some(on_all), 0) {
            ALL.store(cfg.get_choice(id), Ordering::Relaxed);
        }
        let Some(mods) = Path::new(host.mod_dir()).parent() else { return Ok(()) };
        let names = Names::read(mods);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.kinds = found::parse(&std::fs::read_to_string(self.file()).unwrap_or_default());
        // A mod that is gone takes its settings along.
        s.kinds.retain(|kind, _| names.has(&kind.owner));
        let mut rows: Vec<_> = s.kinds.iter().map(|(kind, text)| (names.label(kind, text), kind.clone())).collect();
        rows.sort();
        let choices = [AS_ALL, CHOICES[0], CHOICES[1], CHOICES[2], CHOICES[3]];
        for (label, kind) in rows {
            if let Some(id) = cfg.register_choice(&kind.key(), &label, "", &choices, 0, None, 0) {
                s.settings.insert(kind, id);
            }
        }
        drop(s);
        self.watch(&mods.to_string_lossy());
        Ok(())
    }

    fn tick(&self, _frame: u32, dt: f64, player_ready: bool) {
        let Ok(mut s) = self.state.lock() else { return };
        s.wait -= dt;
        if !self.right_build || !player_ready || s.wait > 0.0 {
            return;
        }
        s.wait = 1.0;
        let memory = self.host.memory();
        let read = |at: usize, out: &mut [u8]| memory.read(at, out);
        let Some((all, live)) = icons(self.host.title_base() + POOL_RVA, &read) else {
            if !s.said {
                s.said = true;
                self.host.log(LogLevel::Warn, "the icon list cannot be read");
            }
            return;
        };
        if LIST.load(Ordering::Relaxed) != s.listed {
            s.listed = !s.listed;
            for i in all.iter().filter(|i| s.listed && i.flags & 0x80 != 0 && !(0.0..1e6).contains(&i.range2)) {
                self.host.log(LogLevel::Info, &format!("icon {:06X} sprite {:08X} flags {:08X} rules {:08X?}", i.handle, i.sprite, i.flags, i.rules));
            }
        }
        s.hear(NEWS.lock().map(|mut n| std::mem::take(&mut *n)).unwrap_or_default());
        s.forget(&live);
        for kind in s.learn(&all) {
            self.host.log(LogLevel::Info, &format!("new icon {:08X} of {}: in the menu from the next start", kind.sprite, kind.owner));
        }
        if std::mem::take(&mut s.dirty)
            && let Err(why) = std::fs::write(self.file(), found::write(&s.kinds))
        {
            self.host.log(LogLevel::Warn, &format!("the icons cannot be kept: {why}"));
        }
        let config = self.host.config();
        let (mut on, mut off) = (0, 0);
        for i in &all {
            let before = s.done.get(&i.handle).copied();
            // A kind's own setting, whose first choice is that for all.
            let choice = s.kind(i).map(|kind| match s.settings.get(&kind).map_or(0, |id| config.get_choice(*id)) {
                0 => ALL.load(Ordering::Relaxed),
                own => own - 1,
            });
            let want = wanted(i, choice);
            if let Some((old, _)) = before.filter(|(old, _)| want != Some(*old)) {
                if i.rules.contains(&old) {
                    self.rule(REMOVE_MODIFIER, i.handle, old);
                    off += 1;
                }
                s.done.remove(&i.handle);
            }
            let Some(rule) = want else { continue };
            let tries = before.filter(|(old, _)| *old == rule).map_or(0, |(_, n)| n);
            if i.rules.contains(&rule) {
                // The rule is there: a later loss gets the full number of attempts again.
                if let Some((_, n)) = s.done.get_mut(&i.handle) {
                    *n = 0;
                }
            } else if tries < TRIES && self.rule(ADD_MODIFIER, i.handle, rule) {
                s.done.insert(i.handle, (rule, tries + 1));
                on += 1;
            }
        }
        if on + off > 0 {
            self.host.log(LogLevel::Info, &format!("rules: {on} icons on, {off} off"));
        }
    }
}

declare_mod!(QuietRadar);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_is_read_and_only_jobs_and_banks_are_picked() {
        let rules: Vec<Vec<u32>> = vec![vec![JOB, 1], vec![MISSION, 2], vec![BANK], vec![7], vec![JOB]];
        let lists: Vec<Vec<u8>> = rules.iter().map(|r| r.iter().flat_map(|v| v.to_le_bytes()).collect()).collect();
        let door = [0u32, 0, 9];
        let mut entries = vec![0u8; STRIDE * 6];
        let mut flags = vec![0u8; 24];
        for (i, l) in lists.iter().enumerate() {
            let e = &mut entries[i * STRIDE..][..STRIDE];
            e[0x44..0x48].copy_from_slice(&(rules[i].len() as u32).to_le_bytes());
            e[0x48..0x50].copy_from_slice(&(l.as_ptr() as u64).to_le_bytes());
            e[0x114] = 0x83;
            e[0x140..0x144].copy_from_slice(&((i as u32) << 8 | 1).to_le_bytes());
            flags[i * 4..][..4].copy_from_slice(&0x01FF_FFFFu32.to_le_bytes());
        }
        entries[3 * STRIDE + 0x128..][..8].copy_from_slice(&(door.as_ptr() as u64).to_le_bytes());
        entries[4 * STRIDE + 0x14A] = 1; // removed
        let mut head = vec![0u8; 0x38];
        head[0..8].copy_from_slice(&(entries.as_ptr() as u64).to_le_bytes());
        head[8..12].copy_from_slice(&(STRIDE as u32).to_le_bytes());
        head[12..16].copy_from_slice(&6u32.to_le_bytes());
        head[0x28..0x30].copy_from_slice(&(flags.as_ptr() as u64).to_le_bytes());
        head[0x30..0x34].copy_from_slice(&0x00FF_FFFFu32.to_le_bytes());
        let pool = (head.as_ptr() as u64).to_le_bytes();
        // SAFETY: every address handed out above belongs to a live buffer of the size read.
        let read = |at: usize, out: &mut [u8]| unsafe {
            std::ptr::copy_nonoverlapping(at as *const u8, out.as_mut_ptr(), out.len());
            true
        };
        let (all, live) = icons(pool.as_ptr() as usize, &read).unwrap();
        assert!(live.contains(&0x101) && !live.contains(&0x501));
        assert_eq!(all.iter().map(|i| i.handle).collect::<Vec<_>>(), [1, 0x101, 0x201, 0x301]);
        assert_eq!(all.iter().map(|i| i.sprite).collect::<Vec<_>>(), [0, 0, 0, 9]);
        assert_eq!(all.iter().map(|i| wanted(i, None)).collect::<Vec<_>>(), [Some(SHORT_RANGE), None, Some(SHORT_RANGE), None]);
        // One made just now has no rules yet: it is none of the icons, but there, and its mod is not forgotten.
        entries[0x44..0x48].fill(0);
        let (all, live) = icons(pool.as_ptr() as usize, &read).unwrap();
        assert!(all.iter().all(|i| i.handle != 1) && live.contains(&1));
        let mut s = State::default();
        s.hear(vec![News::Made { handle: 1, owner: "a".into() }, News::Made { handle: 0x900, owner: "a".into() }]);
        s.forget(&live);
        assert_eq!(s.owners.keys().collect::<Vec<_>>(), [&1]);
        head[8] = 0;
        assert!(icons(pool.as_ptr() as usize, &read).is_none());
    }

    #[test]
    fn a_mods_icon_gets_the_rule_chosen_for_it() {
        let icon = |handle, sprite, rules: &[u32]| Icon { handle, sprite, range2: 0.0, flags: 0x83, rules: rules.to_vec() };
        assert_eq!(wanted(&icon(1, 9, &[7]), None), None, "the title's");
        assert_eq!([0, 1, 2, 3, 4].map(|c| wanted(&icon(1, 9, &[7]), Some(c))), [None, Some(SHORT_RANGE), Some(PAUSE_MAP_ONLY), Some(HIDDEN), None]);
        assert_eq!(wanted(&icon(1, 9, &[JOB]), Some(0)), Some(SHORT_RANGE), "left to the mod, it is treated by its style as before");
        assert_eq!(wanted(&icon(1, 9, &[JOB]), Some(2)), Some(PAUSE_MAP_ONLY));
    }

    #[test]
    fn icons_are_learnt_once_with_their_first_text() {
        let icon = |handle, sprite| Icon { handle, sprite, range2: 0.0, flags: 0x83, rules: vec![7] };
        let mut s = State::default();
        s.hear(vec![News::Made { handle: 1, owner: "a".into() }, News::Made { handle: 2, owner: "a".into() }, News::Made { handle: 4, owner: "a".into() }]);
        s.hear(vec![News::Text { handle: 2, text: "Base".into() }]);
        let all = [icon(1, 9), icon(2, 9), icon(3, 9), icon(4, 0)];
        assert_eq!(s.learn(&all), [Kind { owner: "a".into(), sprite: 9 }], "neither the title's own nor one without a sprite");
        assert_eq!(s.kinds.values().collect::<Vec<_>>(), ["Base"]);
        assert!(std::mem::take(&mut s.dirty));
        assert!(s.learn(&all).is_empty() && !s.dirty);
        // The number is another icon's now.
        s.hear(vec![News::Made { handle: 2, owner: "b".into() }]);
        assert_eq!(s.learn(&all), [Kind { owner: "b".into(), sprite: 9 }]);
        assert_eq!(s.kinds.values().collect::<Vec<_>>(), ["Base", ""]);
    }
}
