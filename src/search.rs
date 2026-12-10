//! Query matching and ranking. Runs on a worker thread; a newer keystroke cancels older searches.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

use memchr::memmem::Finder;
use rayon::prelude::*;

use crate::config::Config;
use crate::index::{Index, F_DEL, F_HIDDEN, F_ROOT, F_SYSTEM, NONE};
use crate::rank::{self, C_APP, C_EXE, C_FOLDER, C_LINK};
use crate::state::{shared, WM_APP_RESULTS};
use crate::settings;
use crate::syscmd;
use crate::util::now_secs;

#[derive(Clone)]
pub struct Hit {
    pub name: String,
    pub detail: String,
    pub label: String,
    /// What gets opened (a path, or shell:AppsFolder\<id>).
    pub target: String,
    /// Real file path, for "open folder" / copy.
    pub path: Option<String>,
    pub icon: String,
    pub key: String,
}

/// Queue a query; returns its generation number.
pub fn submit(q: String) -> u64 {
    let sh = shared();
    let g = sh.gen.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = sh.query_tx.lock().unwrap().send((g, q));
    g
}

pub fn worker(rx: Receiver<(u64, String)>) {
    while let Ok(mut job) = rx.recv() {
        while let Ok(j) = rx.try_recv() {
            job = j;
        }
        let sh = shared();
        if job.0 != sh.gen.load(Ordering::SeqCst) {
            continue;
        }
        if let Some(hits) = search(&job.1, job.0) {
            if job.0 == sh.gen.load(Ordering::SeqCst) {
                *sh.results.lock().unwrap() = Some((job.0, hits));
                sh.post(WM_APP_RESULTS);
            }
        }
    }
}

#[inline]
fn is_sep(b: u8) -> bool {
    matches!(b, b' ' | b'_' | b'-' | b'.' | b'(' | b'[' | b'+' | b'&' | b',' | b'\'' | b'#' | b'@')
}

/// Word start: after a separator, or a camelCase / letter-digit boundary in the original name.
#[inline]
fn word_start(n: &[u8], raw: &[u8], k: usize) -> bool {
    if k == 0 || is_sep(n[k - 1]) {
        return true;
    }
    if raw.len() == n.len() {
        let (p, c) = (raw[k - 1], raw[k]);
        if c.is_ascii_uppercase() && p.is_ascii_lowercase() {
            return true;
        }
        if c.is_ascii_digit() != p.is_ascii_digit() && c.is_ascii_alphanumeric() && p.is_ascii_alphanumeric() {
            return true;
        }
    }
    false
}

fn score_term(n: &[u8], raw: &[u8], t: &[u8], f: &Finder) -> Option<i32> {
    if n.len() < t.len() {
        return None;
    }
    if n == t {
        return Some(100);
    }
    if n.starts_with(t) {
        let rest = &n[t.len()..];
        if rest[0] == b'.' && !rest[1..].contains(&b'.') {
            return Some(95); // exact name without extension
        }
        return Some(80);
    }
    let mut best = None;
    for pos in f.find_iter(n) {
        if word_start(n, raw, pos) {
            return Some(68);
        }
        best = Some(50);
    }
    best
}

/// In-order letters ("rsm" -> "ReSuMe"); the first letter must start a word.
fn fuzzy(n: &[u8], raw: &[u8], t: &[u8]) -> Option<i32> {
    let mut ti = 0;
    let mut score = 0;
    let mut prev = usize::MAX;
    for (k, &c) in n.iter().enumerate() {
        if ti == t.len() {
            break;
        }
        if c != t[ti] {
            continue;
        }
        let ws = word_start(n, raw, k);
        if ti == 0 && !ws {
            continue;
        }
        if ws {
            score += 4;
        }
        if prev != usize::MAX && prev + 1 == k {
            score += 2;
        }
        prev = k;
        ti += 1;
    }
    if ti == t.len() {
        Some((10 + score).min(45))
    } else {
        None
    }
}

struct Terms<'a> {
    terms: &'a [Vec<u8>],
    finders: Vec<Finder<'a>>,
    total_len: usize,
}

impl<'a> Terms<'a> {
    fn new(terms: &'a [Vec<u8>]) -> Self {
        Terms {
            finders: terms.iter().map(|t| Finder::new(t.as_slice())).collect(),
            total_len: terms.iter().map(|t| t.len()).sum(),
            terms,
        }
    }

    fn score(&self, n: &[u8], raw: &[u8]) -> Option<i32> {
        let s = if self.terms.len() == 1 {
            let t = &self.terms[0];
            score_term(n, raw, t, &self.finders[0])
                .or_else(|| if t.len() >= 3 { fuzzy(n, raw, t) } else { None })?
        } else {
            let mut total = 0;
            for (t, f) in self.terms.iter().zip(&self.finders) {
                total += score_term(n, raw, t, f)?;
            }
            total / self.terms.len() as i32
        };
        let extra = n.len().saturating_sub(self.total_len) as i32;
        Some(s - (extra / 3).min(10))
    }
}

/// "od resume" -> (Some(OneDrive path), "resume").
fn parse_scope<'a>(q: &'a str, cfg: &'a Config) -> (Option<&'a str>, &'a str) {
    let q = q.trim_start();
    if let Some((first, rest)) = q.split_once(char::is_whitespace) {
        if let Some((_, p)) = cfg.scopes.iter().find(|(k, _)| k.eq_ignore_ascii_case(first)) {
            return (Some(p.as_str()), rest.trim());
        }
    }
    (None, q.trim())
}

/// Percent-encode everything except RFC 3986 unreserved characters.
fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// "aram Miss Fortune" -> a hit that opens the [web] link for "aram" with the text filled in.
fn web_hit(q: &str, cfg: &Config) -> Option<Hit> {
    let (key, text) = q.trim_start().split_once(char::is_whitespace)?;
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (_, tpl) = cfg.web.iter().find(|(k, _)| k.eq_ignore_ascii_case(key))?;
    let slug: String = text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect();
    let url = tpl.replace("{slug}", &url_encode(&slug)).replace("{}", &url_encode(text));
    Some(Hit {
        name: text.to_string(),
        detail: url.clone(),
        label: "Web".into(),
        target: format!("web:{url}"),
        path: None,
        icon: "glyph:\u{E774}".into(),
        key: String::new(),
    })
}

fn resolve_scope(idx: &Index, path: &str) -> Option<u32> {
    let sh = shared();
    let mut cache = sh.scope_cache.lock().unwrap();
    if cache.0 != idx.gen {
        cache.0 = idx.gen;
        cache.1.clear();
    }
    if let Some(&i) = cache.1.get(path) {
        return Some(i);
    }
    let i = idx.find_path(path)?;
    cache.1.insert(path.to_string(), i);
    Some(i)
}

enum Src {
    App(usize),
    Cmd(usize),
    Setting(usize),
    File(u32, String),
}

/// Scored Windows Settings pages. The word "settings" in the query is ignored, so
/// "bluetooth settings" works; only word-start matches count (no substrings or fuzzy).
fn match_settings(terms: &[Vec<u8>]) -> Vec<(i32, usize)> {
    let st: Vec<Vec<u8>> =
        terms.iter().filter(|t| !matches!(t.as_slice(), b"settings" | b"setting")).cloned().collect();
    if st.is_empty() {
        return Vec::new();
    }
    let tm = Terms::new(&st);
    let mut out = Vec::new();
    for (i, p) in settings::PAGES.iter().enumerate() {
        let name = p.name.to_lowercase();
        let best = std::iter::once((name.as_str(), p.name))
            .chain(p.words.iter().map(|w| (*w, *w)))
            .filter_map(|(n, raw)| tm.score(n.as_bytes(), raw.as_bytes()))
            .max();
        if let Some(s) = best.filter(|&s| s >= 60) {
            // A bit below apps and commands, and only once the query is specific enough.
            let boost = if tm.total_len >= 4 || s >= 100 { 45 } else { 0 };
            out.push((s + boost, i));
        }
    }
    out
}

const CHUNK: usize = 16 * 1024;
const TOP_K: usize = 400;

pub fn search(query: &str, gen: u64) -> Option<Vec<Hit>> {
    let sh = shared();
    let cfg = &sh.config;
    if query.trim().is_empty() {
        return Some(Vec::new());
    }
    // A leading space means "folders only": " projects", " od resume", " od " (recent folders).
    let folders_only = query.starts_with(char::is_whitespace);
    let (scope_path, term) = parse_scope(query, cfg);
    if scope_path.is_none() && !folders_only {
        if let Some(h) = web_hit(query, cfg) {
            return Some(vec![h]);
        }
    }
    let terms: Vec<Vec<u8>> =
        term.to_lowercase().split_whitespace().map(|s| s.as_bytes().to_vec()).collect();
    if terms.is_empty() && scope_path.is_none() {
        return Some(Vec::new());
    }
    let tm = Terms::new(&terms);
    let now = now_secs();
    let now_min = (now / 60) as u32;

    let mut cands: Vec<(i32, Src)> = Vec::new();
    let calc = if scope_path.is_none() && !folders_only { crate::calc::eval(query) } else { None };

    // ---- system commands (prefix / word matches only, no fuzzy)
    if scope_path.is_none() && !folders_only {
        for (i, c) in syscmd::CMDS.iter().enumerate() {
            let best = c.words.iter().filter_map(|w| tm.score(w.as_bytes(), w.as_bytes())).max();
            if let Some(s) = best.filter(|&s| s >= 50) {
                // "res" is more likely a resume than "restart": only boost commands once
                // the query is specific enough.
                let boost = if tm.total_len >= 4 || s >= 100 { rank::class_boost(C_APP) } else { 0 };
                cands.push((s + boost, Src::Cmd(i)));
            }
        }
    }

    // ---- Windows Settings pages ("bluetooth", "wifi settings"): word-start matches only
    if scope_path.is_none() && !folders_only {
        cands.extend(match_settings(&terms).into_iter().map(|(s, i)| (s, Src::Setting(i))));
    }

    // ---- apps
    let apps = sh.apps.read().unwrap();
    if scope_path.is_none() && !folders_only {
        for (i, a) in apps.list.iter().enumerate() {
            let n = a.lower.as_bytes();
            let raw = a.name.as_bytes();
            if let Some(s) = tm.score(n, raw) {
                let mut s = s + rank::class_boost(C_APP);
                if a.lower.contains("uninstall") {
                    s -= 40;
                } else if ["readme", "help", "documentation", "website", "release notes", "license"]
                    .iter()
                    .any(|w| a.lower.contains(w))
                {
                    s -= 20;
                }
                cands.push((s, Src::App(i)));
            }
        }
    }

    // ---- files
    let idx = sh.index.read().unwrap();
    let scope = match scope_path {
        Some(p) => match resolve_scope(&idx, p) {
            Some(i) => i,
            None => return Some(Vec::new()),
        },
        None => NONE,
    };
    let cancelled = AtomicBool::new(false);
    let empty_term = terms.is_empty();
    let mut files: Vec<(i32, u32)> = idx
        .entries
        .par_chunks(CHUNK)
        .enumerate()
        .flat_map_iter(|(ci, chunk)| {
            let mut out: Vec<(i32, u32)> = Vec::new();
            if cancelled.load(Ordering::Relaxed) || sh.gen.load(Ordering::Relaxed) != gen {
                cancelled.store(true, Ordering::Relaxed);
                return out.into_iter();
            }
            let mut buf = [0u8; 1024];
            let mut owned: Vec<u8> = Vec::new();
            for (j, e) in chunk.iter().enumerate() {
                if e.flags & (F_DEL | F_ROOT) != 0 {
                    continue;
                }
                let is_dir = e.flags & crate::index::F_DIR != 0;
                if folders_only && !is_dir {
                    continue;
                }
                let i = (ci * CHUNK + j) as u32;
                let name_score = if empty_term {
                    // "od " alone: recent files in that folder ("od \": recent folders)
                    if is_dir && !folders_only {
                        continue;
                    }
                    0
                } else {
                    let raw = &idx.names[e.name_off as usize..e.name_off as usize + e.name_len as usize];
                    let n: &[u8] = if raw.is_ascii() && raw.len() <= buf.len() {
                        for (k, b) in raw.iter().enumerate() {
                            buf[k] = b.to_ascii_lowercase();
                        }
                        &buf[..raw.len()]
                    } else {
                        owned.clear();
                        owned.extend_from_slice(String::from_utf8_lossy(raw).to_lowercase().as_bytes());
                        &owned
                    };
                    match tm.score(n, raw) {
                        Some(s) => s,
                        None => continue,
                    }
                };
                let (loc, in_scope) = idx.locate(i, scope);
                if !in_scope {
                    continue;
                }
                let rec = idx.recency(e, now_min) * if empty_term { 4 } else { 1 };
                let mut s = name_score + rank::class_boost(e.class) + loc + rec;
                if e.flags & (F_HIDDEN | F_SYSTEM) != 0 {
                    s -= 25;
                }
                out.push((s, i));
            }
            out.into_iter()
        })
        .collect();
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    if files.len() > TOP_K {
        files.select_nth_unstable_by(TOP_K, |a, b| b.0.cmp(&a.0));
        files.truncate(TOP_K);
    }

    // ---- history boost + merge
    {
        let hist = sh.history.lock().unwrap();
        for (s, i) in files {
            let path = idx.path(i);
            let key = path.to_lowercase();
            cands.push((s + hist.boost(&key, now), Src::File(i, path)));
        }
        for c in cands.iter_mut() {
            match c.1 {
                Src::App(i) => {
                    let key = format!("app:{}", apps.list[i].id.to_lowercase());
                    c.0 += hist.boost(&key, now);
                }
                Src::Cmd(i) => c.0 += hist.boost(&format!("cmd:{}", syscmd::CMDS[i].id), now),
                Src::Setting(i) => c.0 += hist.boost(&format!("set:{}", settings::PAGES[i].cmd), now),
                Src::File(..) => {}
            }
        }
    }
    cands.sort_by(|a, b| b.0.cmp(&a.0));

    let mut hits = Vec::with_capacity(cfg.max_results);
    if let Some((display, plain)) = calc {
        hits.push(Hit {
            name: format!("= {display}"),
            detail: "Enter copies the result".into(),
            label: "Calculator".into(),
            target: format!("calc:{plain}"),
            path: None,
            icon: "glyph:\u{E8EF}".into(),
            key: String::new(),
        });
    }
    for (_, src) in cands {
        if hits.len() >= cfg.max_results {
            break;
        }
        match src {
            Src::App(i) => {
                let a = &apps.list[i];
                hits.push(Hit {
                    name: a.name.clone(),
                    detail: "Application".into(),
                    label: "App".into(),
                    target: format!("shell:AppsFolder\\{}", a.id),
                    path: if a.id.contains(":\\") { Some(a.id.clone()) } else { None },
                    icon: format!("app:{}", a.id),
                    key: format!("app:{}", a.id.to_lowercase()),
                });
            }
            Src::Cmd(i) => {
                let c = &syscmd::CMDS[i];
                hits.push(Hit {
                    name: syscmd::name(c),
                    detail: syscmd::detail(c),
                    label: "Command".into(),
                    target: format!("cmd:{}", c.id),
                    path: None,
                    icon: format!("glyph:{}", c.glyph),
                    key: format!("cmd:{}", c.id),
                });
            }
            Src::Setting(i) => {
                let p = &settings::PAGES[i];
                hits.push(Hit {
                    name: p.name.into(),
                    detail: p.detail.into(),
                    label: "Settings".into(),
                    target: format!("set:{}", p.cmd),
                    path: None,
                    icon: format!("glyph:{}", p.glyph),
                    key: format!("set:{}", p.cmd),
                });
            }
            Src::File(i, path) => {
                let e = idx.entries[i as usize];
                let name = idx.name(i);
                let mut display = name.to_string();
                if e.class == C_LINK {
                    let stem = match name.rfind('.') {
                        Some(p) => &name[..p],
                        None => name,
                    };
                    // Start-menu shortcuts duplicate the App entries.
                    if apps.names.contains(&stem.to_lowercase()) {
                        continue;
                    }
                    display = stem.to_string();
                }
                let ext = rank::ext_of(name).to_ascii_lowercase();
                let icon = if e.class == C_FOLDER {
                    "folder".to_string()
                } else if e.class == C_EXE
                    || e.class == C_LINK
                    || matches!(ext.as_str(), "ico" | "msc" | "cpl" | "appref-ms")
                {
                    format!("path:{path}")
                } else if ext.is_empty() {
                    "ext:.file".to_string()
                } else {
                    format!("ext:.{ext}")
                };
                hits.push(Hit {
                    label: rank::label(e.class, name),
                    name: display,
                    detail: idx.parent_path(i),
                    key: path.to_lowercase(),
                    target: path.clone(),
                    path: Some(path),
                    icon,
                });
            }
        }
    }
    Some(hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sc(name: &str, q: &str) -> Option<i32> {
        let terms: Vec<Vec<u8>> = q.split_whitespace().map(|s| s.as_bytes().to_vec()).collect();
        let tm = Terms::new(&terms);
        tm.score(name.to_lowercase().as_bytes(), name.as_bytes())
    }

    #[test]
    fn multi_word_any_order() {
        assert!(sc("Quarterly Report Q3.xlsx", "q3 report").is_some());
        assert!(sc("Quarterly Report Q3.xlsx", "report q4").is_none());
    }

    fn top_setting(q: &str) -> Option<&'static str> {
        let terms: Vec<Vec<u8>> = q.split_whitespace().map(|s| s.as_bytes().to_vec()).collect();
        let mut m = match_settings(&terms);
        m.sort_by(|a, b| b.0.cmp(&a.0));
        m.first().map(|&(_, i)| settings::PAGES[i].name)
    }

    #[test]
    fn settings_pages() {
        assert_eq!(top_setting("bluetooth"), Some("Bluetooth & devices"));
        assert_eq!(top_setting("bluetooth settings"), Some("Bluetooth & devices"));
        assert_eq!(top_setting("internet"), Some("Network & internet"));
        assert_eq!(top_setting("wifi"), Some("Wi-Fi"));
        assert_eq!(top_setting("display"), Some("Display"));
        assert_eq!(top_setting("env vars"), Some("Environment Variables"));
        assert_eq!(top_setting("night light"), Some("Night light"));
        assert_eq!(top_setting("settings"), None);
        // substrings don't count
        assert_eq!(top_setting("tooth"), None);
    }

    #[test]
    fn ranking_order() {
        let exact = sc("resume.pdf", "resume").unwrap();
        let prefix = sc("resumes_old.pdf", "resume").unwrap();
        let word = sc("my_resume_2024.docx", "resume").unwrap();
        let sub = sc("presumed.txt", "resume").unwrap();
        assert!(exact > prefix && prefix > word && word > sub, "{exact} {prefix} {word} {sub}");
        assert!(sc("ReSuMe.pdf", "rsm").is_some());
        assert!(sc("notes.txt", "rsm").is_none());
        assert!(sc("Quarterly Report Q3.xlsx", "report q3").is_some());
        // camelCase word start beats a plain substring of the same length
        assert!(sc("MyResume.pdf", "resume").unwrap() > sc("myresume.pdf", "resume").unwrap());
    }
}
