//! Fallback indexer: parallel directory walk (used when not elevated, and for extra roots
//! such as network drives that have no MFT we can read).

use std::ffi::c_void;

use rayon::prelude::*;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::NetworkManagement::WNet::{
    WNetAddConnection2W, NETRESOURCEW, NET_CONNECT_FLAGS, RESOURCETYPE_DISK,
};
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};

use super::{Excluder, Index, F_DIR, F_HIDDEN, F_ROOT, F_SYSTEM, F_TIME, NONE};
use crate::util::{from_wide, wide};

struct Node {
    name: String,
    flags: u8,
    stamp: u32,
    kids: Vec<Node>,
}

fn filetime_minutes(lo: u32, hi: u32) -> u32 {
    let ft = ((hi as u64) << 32) | lo as u64;
    let secs = (ft / 10_000_000).saturating_sub(11_644_473_600);
    (secs / 60).min(u32::MAX as u64) as u32
}

/// List `dir` and, in parallel, everything under it. Fails only if `dir` itself can't be
/// listed; unreadable subfolders are just left empty.
fn scan(dir: &str, is_root: bool, ex: &Excluder) -> windows::core::Result<Vec<Node>> {
    let pattern = wide(&format!("{dir}\\*"));
    let mut data = WIN32_FIND_DATAW::default();
    let h = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut c_void,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    }?;
    let mut out: Vec<Node> = Vec::new();
    let mut subdirs: Vec<usize> = Vec::new();
    loop {
        let name = from_wide(&data.cFileName);
        if name != "." && name != ".." {
            let a = data.dwFileAttributes;
            let is_dir = a & 0x10 != 0;
            // Only junctions/symlinks (name-surrogate reparse tags) are skipped to avoid loops;
            // cloud placeholders such as the OneDrive folder are normal folders to us.
            let reparse = a & 0x400 != 0 && data.dwReserved0 & 0x2000_0000 != 0;
            let mut flags = if is_dir { F_DIR } else { 0 } | F_TIME;
            if a & 0x2 != 0 {
                flags |= F_HIDDEN;
            }
            if a & 0x4 != 0 {
                flags |= F_SYSTEM;
            }
            let stamp =
                filetime_minutes(data.ftLastWriteTime.dwLowDateTime, data.ftLastWriteTime.dwHighDateTime);
            let skip = (is_root && name.starts_with('$'))
                || (is_dir
                    && (ex.name_excluded(&name) || ex.path_excluded(&format!("{dir}\\{name}"))));
            if !skip {
                if is_dir && !reparse {
                    subdirs.push(out.len());
                }
                out.push(Node { name, flags, stamp, kids: Vec::new() });
            }
        }
        if unsafe { FindNextFileW(h, &mut data) }.is_err() {
            break;
        }
    }
    unsafe {
        let _ = FindClose(h);
    }
    let jobs: Vec<(usize, String)> =
        subdirs.iter().map(|&i| (i, format!("{dir}\\{}", out[i].name))).collect();
    let results: Vec<(usize, Vec<Node>)> =
        jobs.into_par_iter().map(|(i, p)| (i, scan(&p, false, ex).unwrap_or_default())).collect();
    for (i, kids) in results {
        out[i].kids = kids;
    }
    Ok(out)
}

/// The `\\server\share` part of a UNC root, or None for drive paths and `\\?\` / `\\.\` paths.
fn unc_share(root: &str) -> Option<String> {
    let rest = root.strip_prefix(r"\\")?;
    if rest.starts_with(r"?\") || rest.starts_with(r".\") {
        return None;
    }
    let mut parts = rest.split('\\').filter(|p| !p.is_empty());
    let server = parts.next()?;
    let share = parts.next()?;
    Some(format!(r"\\{server}\{share}"))
}

/// Connect to `share` the way `net use \\server\share` does, so Windows signs in with the
/// password saved in Credential Manager. An elevated process that just opens a UNC path signs
/// in with the Windows account instead, which a NAS rejects ("The user name or password is
/// incorrect"). The connection is not saved to the profile; it lasts until sign-out.
fn connect_share(share: &str) -> windows::core::Result<()> {
    let mut remote = wide(share);
    let res = NETRESOURCEW {
        dwType: RESOURCETYPE_DISK,
        lpRemoteName: PWSTR(remote.as_mut_ptr()),
        ..Default::default()
    };
    unsafe { WNetAddConnection2W(&res, PCWSTR::null(), PCWSTR::null(), NET_CONNECT_FLAGS(0)) }.ok()
}

/// Walk `root` (e.g. "C:\\", "Z:\\" or "\\\\server\\share") and append it to `idx` as a new
/// root. If the root itself can't be listed (e.g. a network share that isn't reachable yet),
/// nothing is added and the error is returned.
pub fn add_walked(idx: &mut Index, root: &str, ex: &Excluder) -> windows::core::Result<()> {
    let base = root.trim().trim_end_matches('\\').to_string();
    if base.is_empty() {
        return Ok(());
    }
    // Sign in to a network share first. If that fails, still try to read it (it may already be
    // connected another way); if reading fails too, the sign-in error says why.
    let connect_err = unc_share(&base).and_then(|s| connect_share(&s).err());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .start_handler(|_| unsafe {
            // Lower CPU and I/O priority so walking never makes the PC feel slow.
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
        })
        .build();
    let nodes = match pool {
        Ok(p) => p.install(|| scan(&base, true, ex)),
        Err(_) => scan(&base, true, ex),
    }
    .map_err(|e| connect_err.unwrap_or(e))?;
    let r = idx.push(&base, NONE, F_DIR | F_ROOT | F_TIME, 0);
    // Iterative flatten (folder depth can be large).
    let mut stack: Vec<(u32, Vec<Node>)> = vec![(r, nodes)];
    while let Some((parent, list)) = stack.pop() {
        for n in list {
            let i = idx.push(&n.name, parent, n.flags, n.stamp);
            if !n.kids.is_empty() {
                stack.push((i, n.kids));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    /// A fresh, empty folder under %TEMP% for one test.
    fn temp_dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("bulbasaur-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn unreadable_root_is_an_error_and_adds_nothing() {
        // The NAS bug: a share that couldn't be listed used to be added as an empty folder,
        // silently, with nothing logged and nothing retried.
        let missing = temp_dir("missing").join("not-there");
        let ex = Excluder::new(&Config::default());
        let mut idx = Index::new();
        assert!(add_walked(&mut idx, missing.to_str().unwrap(), &ex).is_err());
        assert_eq!(idx.entries.len(), 0);
    }

    #[test]
    fn unc_share_finds_server_and_share() {
        // Only network shares get the explicit sign-in (the elevated-NAS bug).
        assert_eq!(unc_share(r"\\HOME\personal_folder").as_deref(), Some(r"\\HOME\personal_folder"));
        assert_eq!(unc_share(r"\\HOME\personal_folder\Shows").as_deref(), Some(r"\\HOME\personal_folder"));
        assert_eq!(unc_share(r"\\HOME"), None);
        assert_eq!(unc_share(r"C:\Users"), None);
        assert_eq!(unc_share(r"Z:\"), None);
        assert_eq!(unc_share(r"\\?\C:\Users"), None);
        assert_eq!(unc_share(r"\\.\PhysicalDrive0"), None);
    }

    #[test]
    fn unreachable_share_reports_an_error() {
        // `.invalid` never resolves, so both the sign-in and the read fail.
        let ex = Excluder::new(&Config::default());
        let mut idx = Index::new();
        assert!(add_walked(&mut idx, r"\\bulbasaur-test.invalid\share", &ex).is_err());
        assert_eq!(idx.entries.len(), 0);
    }

    #[test]
    fn walks_nested_folders_and_skips_excluded_names() {
        let root = temp_dir("tree");
        let show = root.join("Shows").join("New girl").join("S01");
        std::fs::create_dir_all(&show).unwrap();
        std::fs::write(show.join("E01.mkv"), b"").unwrap();
        std::fs::create_dir_all(root.join("node_modules").join("pkg")).unwrap();
        let ex = Excluder::new(&Config::default());
        let mut idx = Index::new();
        let r = root.to_str().unwrap();
        add_walked(&mut idx, r, &ex).unwrap();
        // root, Shows, New girl, S01, E01.mkv. node_modules is excluded by default.
        assert_eq!(idx.live_count(), 5);
        let ep = idx.find_path(&format!(r"{r}\Shows\New girl\S01\E01.mkv")).unwrap();
        assert_eq!(idx.entries[ep as usize].flags & F_DIR, 0);
        assert!(idx.find_path(&format!(r"{r}\node_modules")).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
