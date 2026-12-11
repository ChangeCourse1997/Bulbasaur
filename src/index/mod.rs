//! Compact in-memory file index.
//!
//! Every file/folder is one 16-byte `Entry`; all names live in one UTF-8 buffer.
//! Full paths are rebuilt on demand by walking parent links.

pub mod mft;
pub mod walk;

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::rank;
use crate::state::shared;
use crate::util::fmt_num;

pub const NONE: u32 = u32::MAX;

pub const F_DIR: u8 = 1;
pub const F_HIDDEN: u8 = 2;
pub const F_SYSTEM: u8 = 4;
pub const F_DEL: u8 = 8;
pub const F_ROOT: u8 = 16;
/// `stamp` holds minutes since the Unix epoch (walked roots). Otherwise it is USN-derived.
pub const F_TIME: u8 = 32;

#[derive(Clone, Copy, Default)]
pub struct Entry {
    pub name_off: u32,
    pub name_len: u16,
    pub class: u8,
    pub flags: u8,
    pub parent: u32,
    pub stamp: u32,
}

#[derive(Clone, Copy)]
pub struct Special {
    pub user: u32,
    pub appdata: u32,
    pub windows: u32,
    pub progfiles: u32,
    pub progfiles86: u32,
    pub programdata: u32,
}

impl Default for Special {
    fn default() -> Self {
        Special {
            user: NONE,
            appdata: NONE,
            windows: NONE,
            progfiles: NONE,
            progfiles86: NONE,
            programdata: NONE,
        }
    }
}

pub struct Index {
    pub entries: Vec<Entry>,
    pub names: Vec<u8>,
    /// MFT record number -> entry index (NTFS mode only).
    pub map: Vec<u32>,
    pub usn_lo: u32,
    pub usn_hi: u32,
    pub deleted: usize,
    pub special: Special,
    pub gen: u64,
}

fn grow<T>(v: &mut Vec<T>, extra: usize) {
    if v.len() + extra > v.capacity() {
        v.reserve_exact((v.len() / 8).max(4096).max(extra));
    }
}

pub fn eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || (!a.is_ascii() && a.to_lowercase() == b.to_lowercase())
}

impl Index {
    pub fn new() -> Self {
        Index {
            entries: Vec::new(),
            names: Vec::new(),
            map: Vec::new(),
            usn_lo: 0,
            usn_hi: 0,
            deleted: 0,
            special: Special::default(),
            gen: 0,
        }
    }

    pub fn live_count(&self) -> usize {
        self.entries.len() - self.deleted
    }

    #[inline]
    pub fn name_bytes(&self, i: u32) -> &[u8] {
        let e = &self.entries[i as usize];
        &self.names[e.name_off as usize..e.name_off as usize + e.name_len as usize]
    }

    #[inline]
    pub fn name(&self, i: u32) -> &str {
        // Names are only ever appended from &str, so they are valid UTF-8.
        unsafe { std::str::from_utf8_unchecked(self.name_bytes(i)) }
    }

    fn add_name(&mut self, name: &str) -> (u32, u16) {
        // Truncate at a char boundary if a name is somehow absurdly long.
        let mut n = name;
        if n.len() > u16::MAX as usize {
            let mut cut = u16::MAX as usize;
            while !n.is_char_boundary(cut) {
                cut -= 1;
            }
            n = &n[..cut];
        }
        grow(&mut self.names, n.len());
        let off = self.names.len() as u32;
        self.names.extend_from_slice(n.as_bytes());
        (off, n.len() as u16)
    }

    pub fn push(&mut self, name: &str, parent: u32, flags: u8, stamp: u32) -> u32 {
        let (off, len) = self.add_name(name);
        grow(&mut self.entries, 1);
        self.entries.push(Entry {
            name_off: off,
            name_len: len,
            class: rank::classify(name, flags & F_DIR != 0),
            flags,
            parent,
            stamp,
        });
        (self.entries.len() - 1) as u32
    }

    pub fn rename(&mut self, i: u32, name: &str) {
        if self.name(i) == name {
            return;
        }
        let (off, len) = self.add_name(name);
        let is_dir = self.entries[i as usize].flags & F_DIR != 0;
        let e = &mut self.entries[i as usize];
        e.name_off = off;
        e.name_len = len;
        e.class = rank::classify(name, is_dir);
    }

    #[inline]
    pub fn map_get(&self, rec: u32) -> u32 {
        self.map.get(rec as usize).copied().unwrap_or(NONE)
    }

    pub fn map_set(&mut self, rec: u32, v: u32) {
        let r = rec as usize;
        if r >= self.map.len() {
            if v == NONE {
                return;
            }
            self.map.resize(r + 1 + (r / 32), NONE);
        }
        self.map[r] = v;
    }

    pub fn delete(&mut self, i: u32) {
        let e = &mut self.entries[i as usize];
        if e.flags & F_DEL == 0 {
            e.flags |= F_DEL;
            self.deleted += 1;
        }
    }

    pub fn path(&self, i: u32) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(16);
        let mut cur = i;
        let mut guard = 0;
        while cur != NONE && guard < 256 {
            parts.push(self.name(cur));
            let e = &self.entries[cur as usize];
            if e.flags & F_ROOT != 0 {
                break;
            }
            cur = e.parent;
            guard += 1;
        }
        parts.reverse();
        let mut s = parts.join("\\");
        if parts.len() == 1 {
            s.push('\\');
        }
        s
    }

    pub fn parent_path(&self, i: u32) -> String {
        let e = &self.entries[i as usize];
        if e.flags & F_ROOT != 0 || e.parent == NONE {
            String::new()
        } else {
            self.path(e.parent)
        }
    }

    fn find_child(&self, parent: u32, name: &str) -> Option<u32> {
        self.entries
            .iter()
            .enumerate()
            .find(|(i, e)| {
                e.parent == parent && e.flags & F_DEL == 0 && eq_ci(self.name(*i as u32), name)
            })
            .map(|(i, _)| i as u32)
    }

    /// Resolve an absolute path ("C:\\Users\\me") to an entry. Linear per component.
    /// Append every entry of `other` (even deleted ones, so parent links stay valid), with its
    /// parent links shifted to the new positions.
    pub fn append(&mut self, other: &Index) {
        let base = self.entries.len() as u32;
        for (i, e) in other.entries.iter().enumerate() {
            if e.flags & F_DEL != 0 {
                self.deleted += 1;
            }
            let parent = if e.parent == NONE { NONE } else { e.parent + base };
            self.push(other.name(i as u32), parent, e.flags, e.stamp);
        }
        self.gen += 1;
    }

    pub fn find_path(&self, path: &str) -> Option<u32> {
        let p = path.trim().trim_end_matches('\\');
        // Roots are stored under their whole name: "C:" or a share like "\\server\share".
        let (mut cur, rest) = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.flags & F_ROOT != 0 && e.flags & F_DEL == 0)
            .find_map(|(i, _)| {
                let r = self.name(i as u32);
                let rest = p.get(r.len()..)?;
                (eq_ci(&p[..r.len()], r) && (rest.is_empty() || rest.starts_with('\\')))
                    .then_some((i as u32, rest))
            })?;
        for c in rest.split('\\') {
            if c.is_empty() {
                continue;
            }
            cur = self.find_child(cur, c)?;
        }
        Some(cur)
    }

    pub fn compute_special(&mut self) {
        let user = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\Users".into());
        let win = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        self.special = Special {
            user: self.find_path(&user).unwrap_or(NONE),
            appdata: self.find_path(&format!("{user}\\AppData")).unwrap_or(NONE),
            windows: self.find_path(&win).unwrap_or(NONE),
            progfiles: self.find_path("C:\\Program Files").unwrap_or(NONE),
            progfiles86: self.find_path("C:\\Program Files (x86)").unwrap_or(NONE),
            programdata: self.find_path("C:\\ProgramData").unwrap_or(NONE),
        };
    }

    /// Location score bonus and whether `i` lies below `scope` (NONE = no scope).
    #[inline]
    pub fn locate(&self, i: u32, scope: u32) -> (i32, bool) {
        let sp = &self.special;
        let mut loc: Option<i32> = None;
        let mut in_scope = scope == NONE;
        let mut dot_dir = false;
        let mut cur = self.entries[i as usize].parent;
        let mut guard = 0;
        while cur != NONE && guard < 128 {
            // Inside a dot-folder (.cargo, .vscode...) or site-packages: tool data, rarely opened by hand.
            if !dot_dir {
                let n = self.name_bytes(cur);
                if n.first() == Some(&b'.') || n.eq_ignore_ascii_case(b"site-packages") {
                    dot_dir = true;
                }
            }
            if cur == scope {
                in_scope = true;
            }
            if loc.is_none() {
                loc = if cur == sp.appdata {
                    Some(-25)
                } else if cur == sp.user {
                    Some(15)
                } else if cur == sp.windows {
                    Some(-30)
                } else if cur == sp.programdata {
                    Some(-15)
                } else if cur == sp.progfiles || cur == sp.progfiles86 {
                    Some(-25)
                } else {
                    None
                };

            }
            cur = self.entries[cur as usize].parent;
            guard += 1;
        }
        (loc.unwrap_or(0) - if dot_dir { 50 } else { 0 }, in_scope)
    }

    #[inline]
    pub fn recency(&self, e: &Entry, now_min: u32) -> i32 {
        if e.flags & F_TIME != 0 {
            match now_min.saturating_sub(e.stamp) / 1440 {
                0 => 12,
                1..=6 => 9,
                7..=29 => 6,
                30..=119 => 3,
                _ => 0,
            }
        } else if e.stamp > self.usn_lo && self.usn_hi > self.usn_lo {
            ((e.stamp - self.usn_lo) as u64 * 10 / (self.usn_hi - self.usn_lo) as u64) as i32
        } else {
            0
        }
    }

    /// Mark everything whose ancestor chain is broken or deleted as deleted.
    /// Returns how many entries were newly deleted.
    pub fn purge_orphans(&mut self) -> usize {
        let n = self.entries.len();
        let mut state = vec![0u8; n]; // 0 unknown, 1 alive, 2 dead
        let mut stack: Vec<u32> = Vec::new();
        for i in 0..n {
            if state[i] != 0 {
                continue;
            }
            let mut cur = i as u32;
            let st;
            loop {
                let c = cur as usize;
                if state[c] != 0 {
                    st = state[c];
                    break;
                }
                let e = self.entries[c];
                if e.flags & F_DEL != 0 {
                    state[c] = 2;
                    st = 2;
                    break;
                }
                if e.flags & F_ROOT != 0 {
                    state[c] = 1;
                    st = 1;
                    break;
                }
                if e.parent == NONE || e.parent as usize >= n || stack.len() > 512 {
                    state[c] = 2;
                    st = 2;
                    break;
                }
                stack.push(cur);
                cur = e.parent;
            }
            for s in stack.drain(..) {
                state[s as usize] = st;
            }
        }
        let mut killed = 0;
        for i in 0..n {
            if state[i] == 2 && self.entries[i].flags & F_DEL == 0 {
                self.entries[i].flags |= F_DEL;
                self.deleted += 1;
                killed += 1;
            }
        }
        for m in self.map.iter_mut() {
            if *m != NONE && (*m as usize >= n || state[*m as usize] == 2) {
                *m = NONE;
            }
        }
        killed
    }

    /// Physically drop deleted entries and re-pack the name buffer.
    pub fn compact(&mut self) {
        let n = self.entries.len();
        let live = n - self.deleted;
        let mut remap = vec![NONE; n];
        let mut entries = Vec::with_capacity(live + live / 16 + 64);
        let mut names_len = 0usize;
        for e in &self.entries {
            if e.flags & F_DEL == 0 {
                names_len += e.name_len as usize;
            }
        }
        let mut names = Vec::with_capacity(names_len + names_len / 16 + 1024);
        for (i, e) in self.entries.iter().enumerate() {
            if e.flags & F_DEL != 0 {
                continue;
            }
            remap[i] = entries.len() as u32;
            let off = names.len() as u32;
            names.extend_from_slice(
                &self.names[e.name_off as usize..e.name_off as usize + e.name_len as usize],
            );
            let mut ne = *e;
            ne.name_off = off;
            entries.push(ne);
        }
        let rm = |v: u32| if v == NONE || v as usize >= n { NONE } else { remap[v as usize] };
        for e in entries.iter_mut() {
            e.parent = rm(e.parent);
        }
        for m in self.map.iter_mut() {
            *m = rm(*m);
        }
        // trim trailing NONEs of the map
        while self.map.last() == Some(&NONE) {
            self.map.pop();
        }
        self.map.shrink_to_fit();
        let sp = self.special;
        self.special = Special {
            user: rm(sp.user),
            appdata: rm(sp.appdata),
            windows: rm(sp.windows),
            progfiles: rm(sp.progfiles),
            progfiles86: rm(sp.progfiles86),
            programdata: rm(sp.programdata),
        };
        self.entries = entries;
        self.names = names;
        self.deleted = 0;
        self.gen += 1;
    }

    /// Initial exclusion pass: drop excluded folders (and their contents).
    pub fn apply_exclusions(&mut self, ex: &Excluder) {
        let mut kill = Vec::new();
        for i in 0..self.entries.len() {
            let e = self.entries[i];
            if e.flags & (F_DEL | F_ROOT) != 0 {
                continue;
            }
            let name = self.name(i as u32);
            if e.flags & F_DIR != 0 && ex.name_excluded(name) {
                kill.push(i as u32);
                continue;
            }
            if e.parent != NONE
                && (e.parent as usize) < self.entries.len()
                && self.entries[e.parent as usize].flags & F_ROOT != 0
                && name.starts_with('$')
            {
                kill.push(i as u32);
            }
        }
        for p in &ex.paths {
            if let Some(i) = self.find_path(p) {
                kill.push(i);
            }
        }
        for i in kill {
            self.delete(i);
        }
        self.purge_orphans();
    }
}

pub struct Excluder {
    names: HashSet<String>,
    pub paths: Vec<String>,
    paths_lower: Vec<String>,
}

impl Excluder {
    pub fn new(cfg: &Config) -> Self {
        let paths: Vec<String> = cfg
            .exclude_paths
            .iter()
            .map(|p| p.trim().trim_end_matches('\\').to_string())
            .filter(|p| !p.is_empty())
            .collect();
        Excluder {
            names: cfg.exclude_dir_names.iter().map(|s| s.to_lowercase()).collect(),
            paths_lower: paths.iter().map(|p| p.to_lowercase()).collect(),
            paths,
        }
    }

    pub fn name_excluded(&self, name: &str) -> bool {
        if name.len() > 40 {
            return false;
        }
        self.names.contains(&name.to_lowercase())
    }

    pub fn path_excluded(&self, path: &str) -> bool {
        let p = path.to_lowercase();
        self.paths_lower.iter().any(|x| *x == p)
    }
}

/// Indexer thread: NTFS MFT + USN journal when elevated, folder walk otherwise.
pub fn run_indexer(elevated: bool) {
    let sh = shared();
    let ex = Excluder::new(&sh.config);
    let extra: Vec<String> = sh.config.extra_roots.clone();

    if elevated {
        loop {
            sh.indexing.store(true, std::sync::atomic::Ordering::Relaxed);
            sh.set_status("Indexing C:\\ …".into());
            let t = Instant::now();
            let mut vol = match mft::Volume::open('C') {
                Ok(v) => v,
                Err(e) => {
                    crate::util::log(&format!("MFT open failed: {e}; falling back to folder walk"));
                    break;
                }
            };
            let idx = match mft::build(&mut vol, &ex) {
                Ok(i) => i,
                Err(e) => {
                    crate::util::log(&format!("MFT read failed: {e}; falling back to folder walk"));
                    break;
                }
            };
            let mft_secs = t.elapsed().as_secs_f32();
            let n = idx.live_count();
            let build = BUILD.fetch_add(1, Ordering::Relaxed) + 1;
            sh.swap_index(idx);
            sh.indexing.store(false, std::sync::atomic::Ordering::Relaxed);
            sh.set_status(format!("{} items indexed in {:.1}s", fmt_num(n), mft_secs));
            if !extra.is_empty() {
                // Walk extra roots (e.g. network drives) and merge them in.
                let mut tmp = Index::new();
                let failed = walk_extra(&mut tmp, &extra, &ex);
                merge_into_live(tmp, build);
                let total = sh.index.read().unwrap().live_count();
                sh.set_status(format!("{} items indexed", fmt_num(total)));
                retry_extra_later(failed, build);
            }
            match mft::watch(&mut vol, &ex) {
                mft::WatchEnd::Rebuild => {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            }
        }
    }

    // Fallback: walk the file system periodically.
    loop {
        sh.indexing.store(true, std::sync::atomic::Ordering::Relaxed);
        sh.set_status("Indexing C:\\ (limited mode: not running as admin)…".into());
        let t = Instant::now();
        let mut idx = Index::new();
        if let Err(e) = walk::add_walked(&mut idx, "C:\\", &ex) {
            crate::util::log(&format!("Could not read C:\\: {e}"));
        }
        let failed = walk_extra(&mut idx, &extra, &ex);
        idx.compute_special();
        let n = idx.live_count();
        let build = BUILD.fetch_add(1, Ordering::Relaxed) + 1;
        sh.swap_index(idx);
        sh.indexing.store(false, std::sync::atomic::Ordering::Relaxed);
        sh.set_status(format!(
            "{} items indexed in {:.0}s (limited mode, refreshes every 30 min)",
            fmt_num(n),
            t.elapsed().as_secs_f32()
        ));
        retry_extra_later(failed, build);
        sh.wait_rescan(Duration::from_secs(30 * 60));
    }
}

/// Counts full index builds. A retry of an unreachable extra root only merges into the build
/// it was started for; after a rebuild it stops, since the rebuild walks the roots itself.
static BUILD: AtomicU64 = AtomicU64::new(0);

/// Seconds to wait before each retry of an unreachable extra root (about 18 minutes in all).
const RETRY_DELAYS: [u64; 6] = [15, 30, 60, 120, 300, 600];

/// Walk each extra root into `idx`. Returns the roots that could not be read.
fn walk_extra(idx: &mut Index, roots: &[String], ex: &Excluder) -> Vec<String> {
    let mut failed = Vec::new();
    for r in roots {
        if let Err(e) = walk::add_walked(idx, r, ex) {
            crate::util::log(&format!("Could not read {r}: {e} (will retry)"));
            failed.push(r.clone());
        }
    }
    failed
}

/// A network share is often not reachable yet right after sign-in (network still connecting,
/// NAS waking up). Retry the failed roots a few times on a short-lived thread, then give up
/// until the next rebuild. Nothing runs when every root was read.
fn retry_extra_later(pending: Vec<String>, build: u64) {
    if pending.is_empty() {
        return;
    }
    let spawned = std::thread::Builder::new().name("extra-retry".into()).spawn(move || {
        let sh = shared();
        let ex = Excluder::new(&sh.config);
        let current = || BUILD.load(Ordering::Relaxed) == build;
        let unreachable = retry_roots(
            pending,
            &RETRY_DELAYS,
            |secs| {
                std::thread::sleep(Duration::from_secs(secs));
                current()
            },
            |idx, r| walk::add_walked(idx, r, &ex).map_err(|e| e.to_string()),
            |tmp| {
                if merge_into_live(tmp, build) {
                    let total = sh.index.read().unwrap().live_count();
                    sh.set_status(format!("{} items indexed", fmt_num(total)));
                }
            },
            |msg| crate::util::log(&msg),
        );
        if !unreachable.is_empty() && current() {
            sh.set_status(format!(
                "Could not reach {}. Tray → Rebuild index to try again",
                unreachable.join(", ")
            ));
        }
    });
    if let Err(e) = spawned {
        crate::util::log(&format!("Could not start the extra-root retry: {e}"));
    }
}

/// The retry loop, kept free of threads, sleeps and global state so tests can drive it.
/// Before each attempt `wait(secs)` sleeps and returns false if the index was rebuilt in the
/// meantime (then it stops: the rebuild walks the roots itself). `walk` adds one root to an
/// index or returns why it couldn't be read; `merge` takes whatever an attempt found; `log`
/// gets a line for every attempt, so a share that stays unreachable is visible in the log.
/// Returns the roots that were still unreachable after the last attempt.
fn retry_roots(
    mut pending: Vec<String>,
    delays: &[u64],
    mut wait: impl FnMut(u64) -> bool,
    mut walk: impl FnMut(&mut Index, &str) -> Result<(), String>,
    mut merge: impl FnMut(Index),
    mut log: impl FnMut(String),
) -> Vec<String> {
    let total = delays.len();
    for (n, &secs) in delays.iter().enumerate() {
        if pending.is_empty() {
            break;
        }
        if !wait(secs) {
            return Vec::new();
        }
        let mut tmp = Index::new();
        pending.retain(|r| match walk(&mut tmp, r) {
            Ok(()) => {
                log(format!("Retry {}/{total}: read {r}", n + 1));
                false
            }
            Err(e) => {
                log(format!("Retry {}/{total}: could not read {r}: {e}", n + 1));
                true
            }
        });
        if !tmp.entries.is_empty() {
            merge(tmp);
        }
    }
    pending
}

/// Append a separately built (walked) index into the live one, if the live index is still
/// build number `build`. Returns whether it was merged.
fn merge_into_live(tmp: Index, build: u64) -> bool {
    let sh = shared();
    let mut idx = sh.index.write().unwrap();
    // Checked under the write lock: a rebuild bumps BUILD before it swaps in the new index.
    if BUILD.load(Ordering::Relaxed) != build {
        return false;
    }
    idx.append(&tmp);
    drop(idx);
    sh.post(crate::state::WM_APP_REFRESH);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn find_path_drive_and_share_roots() {
        let mut idx = Index::new();
        let c = idx.push("C:", NONE, F_DIR | F_ROOT, 0);
        let users = idx.push("Users", c, F_DIR, 0);
        let share = idx.push(r"\\HOME\personal_folder", NONE, F_DIR | F_ROOT, 0);
        let docs = idx.push("Docs", share, F_DIR, 0);
        assert_eq!(idx.find_path(r"C:\Users"), Some(users));
        assert_eq!(idx.find_path(r"c:\users\"), Some(users));
        assert_eq!(idx.find_path(r"\\HOME\personal_folder"), Some(share));
        assert_eq!(idx.find_path(r"\\home\Personal_Folder\docs"), Some(docs));
        assert_eq!(idx.find_path(r"\\HOME\personal_folder2"), None);
        assert_eq!(idx.path(docs), r"\\HOME\personal_folder\Docs");
    }

    #[test]
    fn append_keeps_paths_and_deleted_count() {
        let mut live = Index::new();
        let c = live.push("C:", NONE, F_DIR | F_ROOT, 0);
        live.push("Users", c, F_DIR, 0);
        let mut nas = Index::new();
        let share = nas.push(r"\\HOME\personal_folder", NONE, F_DIR | F_ROOT, 0);
        let shows = nas.push("Shows", share, F_DIR, 0);
        nas.push("New girl", shows, F_DIR, 0);
        nas.push("gone.txt", shows, F_DEL, 0);
        live.append(&nas);
        let found = live.find_path(r"\\HOME\personal_folder\Shows\New girl").unwrap();
        assert_eq!(live.path(found), r"\\HOME\personal_folder\Shows\New girl");
        assert!(live.find_path(r"C:\Users").is_some());
        assert_eq!(live.deleted, 1);
        assert_eq!(live.live_count(), 5);
    }

    /// Fake walker for `retry_roots`: root `r` becomes readable on attempt `ok_on[r]`
    /// (0 = never), and adds one entry when it is read.
    fn fake_walk<'a>(
        ok_on: &'a [(&'a str, usize)],
        tries: &'a std::cell::RefCell<HashMap<String, usize>>,
    ) -> impl FnMut(&mut Index, &str) -> Result<(), String> + 'a {
        move |idx, r| {
            let mut t = tries.borrow_mut();
            let n = t.entry(r.to_string()).or_default();
            *n += 1;
            if ok_on.iter().any(|&(name, k)| name == r && k != 0 && *n >= k) {
                idx.push(r, NONE, F_DIR | F_ROOT, 0);
                Ok(())
            } else {
                Err("The user name or password is incorrect.".into())
            }
        }
    }

    #[test]
    fn retry_logs_every_attempt() {
        // The NAS bug: failed retries were silent for ~18 minutes, so the log never said why
        // the share was missing.
        let tries = Default::default();
        let mut lines = Vec::new();
        retry_roots(
            vec![r"\\HOME\personal_folder".into()],
            &[1, 2, 3],
            |_| true,
            fake_walk(&[(r"\\HOME\personal_folder", 3)], &tries),
            |_| {},
            |m| lines.push(m),
        );
        assert_eq!(
            lines,
            [
                r"Retry 1/3: could not read \\HOME\personal_folder: The user name or password is incorrect.",
                r"Retry 2/3: could not read \\HOME\personal_folder: The user name or password is incorrect.",
                r"Retry 3/3: read \\HOME\personal_folder",
            ]
        );
    }

    #[test]
    fn retry_merges_a_share_once_it_becomes_reachable() {
        let tries = Default::default();
        let mut waits = Vec::new();
        let mut merged = Vec::new();
        let left = retry_roots(
            vec![r"\\HOME\personal_folder".into()],
            &[15, 30, 60, 120],
            |s| {
                waits.push(s);
                true
            },
            fake_walk(&[(r"\\HOME\personal_folder", 3)], &tries),
            |tmp| merged.push(tmp.name(0).to_string()),
            |_| {},
        );
        assert!(left.is_empty());
        assert_eq!(waits, [15, 30, 60], "stops retrying once it succeeds");
        assert_eq!(merged, [r"\\HOME\personal_folder"]);
    }

    #[test]
    fn retry_reports_roots_that_never_become_reachable() {
        let tries = Default::default();
        let mut merged = 0;
        let left = retry_roots(
            vec!["Z:\\".into(), r"\\HOME\personal_folder".into()],
            &[1, 2, 3],
            |_| true,
            fake_walk(&[(r"\\HOME\personal_folder", 1), ("Z:\\", 0)], &tries),
            |_| merged += 1,
            |_| {},
        );
        assert_eq!(left, ["Z:\\"]);
        assert_eq!(merged, 1, "the reachable share is merged once, not on every attempt");
        assert_eq!(tries.borrow()["Z:\\"], 3);
    }

    #[test]
    fn retry_stops_after_a_rebuild() {
        let tries = Default::default();
        let mut calls = 0;
        let left = retry_roots(
            vec![r"\\HOME\personal_folder".into()],
            &[1, 2, 3],
            |_| {
                calls += 1;
                calls < 2 // the index is rebuilt during the second wait
            },
            fake_walk(&[(r"\\HOME\personal_folder", 0)], &tries),
            |_| panic!("nothing to merge"),
            |_| {},
        );
        assert!(left.is_empty(), "the rebuild owns the roots now; no failure is reported");
        assert_eq!(tries.borrow()[r"\\HOME\personal_folder"], 1);
    }
}
