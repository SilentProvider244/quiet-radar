// SPDX-License-Identifier: GPL-3.0-or-later
//! Puts the title's own short range rule on radar icons that otherwise stick to the radar's edge.
mod found;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use pengvin_mod::config::ConfigId;
use pengvin_mod::detours::{DetourDesc, HOOK_OK};
use pengvin_mod::{Host, LogLevel, NativeMod, declare_mod};

use found::{Kind, Names, Pages};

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
    ("jobs", "Side jobs only when close / Nebenjobs nur im Umkreis", "The green icons with a $. / Die Symbole mit dem $.", true, &JOBS),
    ("banks", "Banks only when close / Banken nur im Umkreis", "The turquoise bank icon. / Das Banksymbol.", true, &BANKS),
    (
        "missions",
        "Missions only when close / Missionen nur im Umkreis",
        "Mission icons too. Off keeps them on the edge of the radar. / Auch die Missionen. Aus: Sie bleiben am Rand der kleinen Karte.",
        false,
        &MISSIONS,
    ),
    (
        "list",
        "Write the icon list to the log / Symbolliste ins Log schreiben",
        "Once per switch-on. Only needed to find out about another icon. / Einmal je Einschalten, nur zur Fehlersuche.",
        false,
        &LIST,
    ),
];

unsafe extern "C" fn on_switch(user: usize, _id: ConfigId, value: bool) {
    if let Some(s) = SWITCHES.get(user) {
        s.4.store(value, Ordering::Relaxed);
    }
}

/// The title's commands that put an icon on the map, with the bytes they start with.
/// `_BLIP_SET_TEXT` is not among them: it is given an object of the title, not a text that could be read here.
const ADDS: [(usize, [u8; 6]); 3] = [
    (0x44B_BFE0, [0x56, 0x57, 0x48, 0x83, 0xEC, 0x38]), // BLIP_ADD_FOR_COORDS
    (0x44B_C040, [0x56, 0x57, 0x48, 0x83, 0xEC, 0x58]), // BLIP_ADD_FOR_ENTITY
    (0x44B_C230, [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28]), // _BLIP_ADD_FOR_STYLE
];
/// How much of the stack is looked through for the mod that calls, and in what steps.
const STACK: usize = 24 << 10;
const STEP: usize = 512;
/// Kinds of icons the menu has room for.
const MOST: usize = 80;

/// PengVIn draws these itself, with letters that have neither ä, ö, ü nor ß.
const CHOICES: [&str; 4] = [
    "As the mod has it / Wie von der Mod",
    "Only when close / Nur im Umkreis",
    "Only on the big map / Nur in der Pausenkarte",
    "Hidden / Ausgeblendet",
];
const AS_ALL: &str = "As set for all / Wie oben eingestellt";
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

/// An icon a mod made since the last look.
struct Made {
    handle: u32,
    owner: String,
}
static NEWS: Mutex<Vec<Made>> = Mutex::new(Vec::new());
static ORIGINALS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static WATCHER: OnceLock<Watcher> = OnceLock::new();

struct Watcher {
    host: Host,
    /// The folder all mods are in, and this one's name in it.
    mods: String,
    me: String,
    pages: Mutex<Pages>,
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
            stack.extend(step.as_chunks().0.iter().map(|c| u64::from_le_bytes(*c)));
        }
        let mut pages = self.pages.lock().ok()?;
        found::owner(&stack, |at| pages.of(at, || found::library(at, &self.mods).filter(|id| *id != self.me)))
    }
}

/// Runs a command, and for a mod's call what comes after it. The title's own scripts call outside of the mods' turn.
///
/// # Safety
/// `ctx` is the title's, and `original` the command that was called with it.
unsafe fn watched(ctx: *mut Context, original: &AtomicUsize, after: impl FnOnce(&Watcher, &Context) -> Option<Made>) {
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
            Some(Made { handle, owner: watcher.caller()? })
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
        rules: raw.as_chunks().0.iter().map(|c| u32::from_le_bytes(*c)).collect(),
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

/// The title's rule an icon is to get, if any. choice: the one for the mod's icon it is, if it is one. That alone counts then, also when it
/// is to leave the icon as the mod made it: the switches for jobs, banks and missions are for the title's own icons.
fn wanted(icon: &Icon, choice: Option<u32>) -> Option<u32> {
    if let Some(choice) = choice {
        return rule_of(choice);
    }
    let near = icon.rules.iter().any(|r| match *r {
        JOB => JOBS.load(Ordering::Relaxed),
        BANK => BANKS.load(Ordering::Relaxed),
        MISSION => MISSIONS.load(Ordering::Relaxed),
        _ => false,
    });
    near.then_some(SHORT_RANGE)
}

/// A rule this mod put on an icon.
struct Ours {
    rule: u32,
    /// It is to stay; otherwise it is to go and still there.
    stays: bool,
    /// Calls made for that without it being so at the next look.
    tries: u8,
}

/// Brings the rules an icon has to the one that is wanted. Whether a call did its work shows at the next look, and if not it is made again.
/// A rule the icon had without this mod is not taken away. Gives how many were put on and taken off.
fn settle(ours: &mut Vec<Ours>, has: &[u32], want: Option<u32>, mut call: impl FnMut(u64, u32) -> bool) -> (u32, u32) {
    for o in ours.iter_mut().filter(|o| o.stays != (want == Some(o.rule))) {
        (o.stays, o.tries) = (!o.stays, 0);
    }
    ours.retain(|o| o.stays || has.contains(&o.rule));
    let (mut on, mut off) = (0, 0);
    for o in ours.iter_mut().filter(|o| !o.stays && o.tries < TRIES) {
        o.tries += 1;
        call(REMOVE_MODIFIER, o.rule);
        off += 1;
    }
    if let Some(rule) = want {
        let known = ours.iter_mut().find(|o| o.rule == rule);
        if has.contains(&rule) {
            // The rule is there: a later loss gets the full number of attempts again.
            if let Some(o) = known {
                o.tries = 0;
            }
        } else if known.as_ref().is_none_or(|o| o.tries < TRIES) && call(ADD_MODIFIER, rule) {
            on += 1;
            match known {
                Some(o) => o.tries += 1,
                None => ours.push(Ours { rule, stays: true, tries: 1 }),
            }
        }
    }
    (on, off)
}

#[derive(Default)]
struct State {
    wait: f64,
    /// What was put on which icon.
    done: HashMap<u32, Vec<Ours>>,
    listed: bool,
    said: bool,
    /// The mods' icons: whose.
    owners: HashMap<u32, String>,
    /// The kinds of icons ever seen, and the settings of those that were known at the start.
    kinds: BTreeSet<Kind>,
    settings: HashMap<Kind, ConfigId>,
    /// The kinds have to be written; that they could not be was said.
    dirty: bool,
    unwritten: bool,
}

impl State {
    fn hear(&mut self, news: Vec<Made>) {
        for Made { handle, owner } in news {
            // The number may have been another icon's.
            self.done.remove(&handle);
            self.owners.insert(handle, owner);
        }
    }

    /// Lets go of the icons that are gone.
    fn forget(&mut self, live: &HashSet<u32>) {
        self.done.retain(|h, _| live.contains(h));
        self.owners.retain(|h, _| live.contains(h));
    }

    fn kind(&self, icon: &Icon) -> Option<Kind> {
        let owner = self.owners.get(&icon.handle).filter(|_| icon.sprite != 0)?;
        Some(Kind { owner: owner.clone(), sprite: icon.sprite })
    }

    /// The choice for a mod's icon: its kind's own setting, whose first choice is that for all. None for the title's icons.
    fn choice(&self, icon: &Icon, all: u32, setting: impl Fn(ConfigId) -> u32) -> Option<u32> {
        self.owners.get(&icon.handle)?;
        Some(match self.kind(icon).and_then(|kind| self.settings.get(&kind)).map_or(0, |id| setting(*id)) {
            0 => all,
            own => own - 1,
        })
    }

    /// Takes in the kinds not seen before.
    fn learn(&mut self, all: &[Icon]) -> Vec<Kind> {
        let mut new = Vec::new();
        for kind in all.iter().filter_map(|icon| self.kind(icon)).collect::<Vec<_>>() {
            if self.kinds.len() < MOST && self.kinds.insert(kind.clone()) {
                new.push(kind);
            }
        }
        self.dirty |= !new.is_empty();
        new
    }

    /// Writes the kinds if they have to be; what could not be written is tried again at the next look. Gives the first reason.
    fn keep(&mut self, file: &Path) -> Option<std::io::Error> {
        if !self.dirty {
            return None;
        }
        let why = found::replace(file, &found::write(&self.kinds)).err();
        self.dirty = why.is_some();
        why.filter(|_| !std::mem::replace(&mut self.unwritten, true))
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
        let about = "Where the icons other mods put on the map are shown. Each kind has its own setting below; a new one is there from the next start. / Wo Symbole anderer Mods erscheinen. Jede Art hat unten eine eigene Einstellung, neue nach dem Neustart.";
        if let Some(id) = cfg.register_choice("mods", "Icons of other mods / Symbole anderer Mods", about, &CHOICES, 0, Some(on_all), 0) {
            ALL.store(cfg.get_choice(id), Ordering::Relaxed);
        }
        let Some(mods) = Path::new(host.mod_dir()).parent() else { return Ok(()) };
        let names = Names::read(mods);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.kinds = found::parse(&found::regular(&self.file(), 1 << 20).unwrap_or_default());
        // A mod that is gone takes its settings along.
        s.kinds.retain(|kind| names.has(&kind.owner));
        let mut rows: Vec<_> = s.kinds.iter().map(|kind| (names.label(kind), kind.clone())).collect();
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
        if let Some(why) = s.keep(&self.file()) {
            self.host.log(LogLevel::Warn, &format!("the icons cannot be kept: {why}"));
        }
        let config = self.host.config();
        let (mut on, mut off) = (0, 0);
        for i in &all {
            let want = wanted(i, s.choice(i, ALL.load(Ordering::Relaxed), |id| config.get_choice(id)));
            let mut ours = s.done.remove(&i.handle).unwrap_or_default();
            let (more, less) = settle(&mut ours, &i.rules, want, |native, rule| self.rule(native, i.handle, rule));
            (on, off) = (on + more, off + less);
            if !ours.is_empty() {
                s.done.insert(i.handle, ours);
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
        let rules: [&[u32]; 5] = [&[JOB, 1], &[MISSION, 2], &[BANK], &[7], &[JOB]];
        let lists: Vec<Vec<u8>> = rules.iter().map(|r| r.iter().flat_map(|v| v.to_le_bytes()).collect()).collect();
        let door = [0u32, 0, 9];
        let mut entries = vec![0u8; STRIDE * 6];
        let mut flags = [0u8; 24];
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
        let mut head = [0u8; 0x38];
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
        s.hear(vec![made(1, "a"), made(0x900, "a")]);
        s.forget(&live);
        assert_eq!(s.owners.keys().collect::<Vec<_>>(), [&1]);
        std::hint::black_box(&mut head)[8] = 0;
        assert!(icons(pool.as_ptr() as usize, &read).is_none());
    }

    fn made(handle: u32, owner: &str) -> Made {
        Made { handle, owner: owner.into() }
    }

    fn icon_of(handle: u32, sprite: u32, rules: &[u32]) -> Icon {
        Icon { handle, sprite, range2: 0.0, flags: 0x83, rules: rules.to_vec() }
    }

    #[test]
    fn a_mods_icon_gets_the_rule_chosen_for_it_and_no_other() {
        assert_eq!(wanted(&icon_of(1, 9, &[7]), None), None, "the title's");
        assert_eq!([0, 1, 2, 3, 4].map(|c| wanted(&icon_of(1, 9, &[7]), Some(c))), [None, Some(SHORT_RANGE), Some(PAUSE_MAP_ONLY), Some(HIDDEN), None]);
        for style in [JOB, BANK, MISSION] {
            assert_eq!(wanted(&icon_of(1, 9, &[style]), Some(0)), None, "left to the mod, whatever its style");
            assert_eq!(wanted(&icon_of(1, 9, &[style]), Some(2)), Some(PAUSE_MAP_ONLY));
        }
        assert_eq!(wanted(&icon_of(1, 9, &[JOB]), None), Some(SHORT_RANGE), "the title's own job");
    }

    #[test]
    fn an_icon_a_mod_made_is_never_treated_as_the_titles() {
        let mut s = State::default();
        s.hear(vec![made(1, "a"), made(2, "a"), made(4, "b")]);
        s.settings.insert(Kind { owner: "a".into(), sprite: 9 }, 5);
        let choice = |icon: Icon, all, own| s.choice(&icon, all, |id| if id == 5 { own } else { 9 });
        assert_eq!([0, 1, 2, 4].map(|own| choice(icon_of(1, 9, &[JOB]), 2, own)), [Some(2), Some(0), Some(1), Some(3)]);
        assert_eq!(choice(icon_of(2, 0, &[JOB]), 0, 1), Some(0), "one whose sprite is not known yet");
        assert_eq!(choice(icon_of(4, 9, &[JOB]), 0, 1), Some(0), "a kind without a setting");
        assert_eq!(choice(icon_of(3, 9, &[JOB]), 3, 1), None, "the title's own");
    }

    #[test]
    fn icons_are_learnt_once() {
        let mut s = State::default();
        s.hear(vec![made(1, "a"), made(2, "a"), made(4, "a")]);
        let all = [icon_of(1, 9, &[7]), icon_of(2, 9, &[7]), icon_of(3, 9, &[7]), icon_of(4, 0, &[7])];
        assert_eq!(s.learn(&all), [Kind { owner: "a".into(), sprite: 9 }], "neither the title's own nor one without a sprite");
        assert!(std::mem::take(&mut s.dirty));
        assert!(s.learn(&all).is_empty() && !s.dirty);
        // The number is another icon's now.
        s.hear(vec![made(2, "b")]);
        assert_eq!(s.learn(&all), [Kind { owner: "b".into(), sprite: 9 }]);
        let many: Vec<_> = (1..200).map(|n| icon_of(1, n, &[7])).collect();
        s.learn(&many);
        assert_eq!(s.kinds.len(), MOST);
    }

    #[test]
    fn kinds_that_could_not_be_written_are_written_later() {
        let dir = std::env::temp_dir().join(format!("quiet-radar-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = State { dirty: true, kinds: BTreeSet::from([Kind { owner: "a".into(), sprite: 9 }]), ..State::default() };
        assert!(s.keep(&dir.join("icons.txt")).is_some() && s.dirty);
        assert!(s.keep(&dir.join("icons.txt")).is_none() && s.dirty, "said once, tried again");
        std::fs::create_dir(&dir).unwrap();
        assert!(s.keep(&dir.join("icons.txt")).is_none() && !s.dirty);
        assert_eq!(std::fs::read_to_string(dir.join("icons.txt")).unwrap(), "a\t00000009\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_rule_is_taken_off_until_it_is_gone() {
        let (mut ours, mut calls) = (Vec::new(), Vec::new());
        let mut look = |has: &[u32], want, works| {
            calls.clear();
            let n = settle(&mut ours, has, want, |native, rule| {
                calls.push((native == ADD_MODIFIER, rule));
                works
            });
            (n, calls.clone(), ours.len())
        };
        assert_eq!(look(&[7], Some(HIDDEN), false), ((0, 0), vec![(true, HIDDEN)], 0));
        assert_eq!(look(&[7], Some(HIDDEN), true), ((1, 0), vec![(true, HIDDEN)], 1));
        assert_eq!(look(&[7, HIDDEN], Some(HIDDEN), true), ((0, 0), vec![], 1));
        // The first call to take it off does nothing: it is made again, and the new rule is put on meanwhile.
        assert_eq!(look(&[7, HIDDEN], Some(SHORT_RANGE), true), ((1, 1), vec![(false, HIDDEN), (true, SHORT_RANGE)], 2));
        assert_eq!(look(&[7, HIDDEN, SHORT_RANGE], Some(SHORT_RANGE), true), ((0, 1), vec![(false, HIDDEN)], 2));
        assert_eq!(look(&[7, SHORT_RANGE], Some(SHORT_RANGE), true), ((0, 0), vec![], 1));
        assert_eq!(look(&[7, SHORT_RANGE], None, true), ((0, 1), vec![(false, SHORT_RANGE)], 1));
        assert_eq!(look(&[7], None, true), ((0, 0), vec![], 0));
        // One the mod itself gave is left alone.
        assert_eq!(look(&[7, HIDDEN], Some(HIDDEN), true), ((0, 0), vec![], 0));
        assert_eq!(look(&[7, HIDDEN], None, true), ((0, 0), vec![], 0));
        // Not without end.
        look(&[7], Some(HIDDEN), true);
        assert_eq!((0..9).map(|_| look(&[7, HIDDEN], None, true).0.1).sum::<u32>(), u32::from(TRIES));
    }
}
