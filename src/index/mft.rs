//! NTFS fast path: enumerate the Master File Table, then follow the USN change journal.
//! Requires administrator rights (raw volume handle).

use std::ffi::c_void;
use std::time::Duration;

use windows::core::{Result, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_HANDLE_EOF, ERROR_JOURNAL_NOT_ACTIVE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FileIdBothDirectoryInfo, GetFileInformationByHandleEx, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::{
    CREATE_USN_JOURNAL_DATA, FSCTL_CREATE_USN_JOURNAL, FSCTL_ENUM_USN_DATA,
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0, READ_USN_JOURNAL_DATA_V0,
    USN_JOURNAL_DATA_V0, USN_REASON_CLOSE, USN_REASON_DATA_EXTEND, USN_REASON_DATA_OVERWRITE,
    USN_REASON_DATA_TRUNCATION, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE,
    USN_REASON_RENAME_NEW_NAME,
};
use windows::Win32::System::IO::DeviceIoControl;

use super::{Excluder, Index, F_DIR, F_HIDDEN, F_ROOT, F_SYSTEM, NONE};
use crate::state::shared;
use crate::util::wide;

const GENERIC_READ: u32 = 0x8000_0000;
const ROOT_RECORD: u32 = 5;

pub struct Volume {
    h: HANDLE,
    letter: char,
    journal_id: u64,
    first_usn: i64,
    next_usn: i64,
}

unsafe impl Send for Volume {}

impl Drop for Volume {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.h);
        }
    }
}

impl Volume {
    pub fn open(letter: char) -> Result<Volume> {
        let path = wide(&format!("\\\\.\\{letter}:"));
        let h = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )?
        };
        let mut v = Volume { h, letter, journal_id: 0, first_usn: 0, next_usn: 0 };
        if let Err(e) = v.query() {
            if e.code() == ERROR_JOURNAL_NOT_ACTIVE.to_hresult() {
                v.create_journal()?;
                v.query()?;
            } else {
                return Err(e);
            }
        }
        Ok(v)
    }

    fn query(&mut self) -> Result<()> {
        let mut jd = USN_JOURNAL_DATA_V0::default();
        let mut ret = 0u32;
        unsafe {
            DeviceIoControl(
                self.h,
                FSCTL_QUERY_USN_JOURNAL,
                None,
                0,
                Some(&mut jd as *mut _ as *mut c_void),
                std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
                Some(&mut ret),
                None,
            )?;
        }
        self.journal_id = jd.UsnJournalID;
        self.first_usn = jd.FirstUsn;
        self.next_usn = jd.NextUsn;
        Ok(())
    }

    fn create_journal(&self) -> Result<()> {
        let cd = CREATE_USN_JOURNAL_DATA { MaximumSize: 32 << 20, AllocationDelta: 8 << 20 };
        let mut ret = 0u32;
        unsafe {
            DeviceIoControl(
                self.h,
                FSCTL_CREATE_USN_JOURNAL,
                Some(&cd as *const _ as *const c_void),
                std::mem::size_of::<CREATE_USN_JOURNAL_DATA>() as u32,
                None,
                0,
                Some(&mut ret),
                None,
            )
        }
    }
}

struct Rec<'a> {
    len: usize,
    frn: u64,
    parent: u64,
    usn: i64,
    reason: u32,
    attrs: u32,
    name: &'a [u8],
}

fn rd_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn rd_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn rd_u64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Parse one USN_RECORD_V2 at the start of `b`.
fn parse(b: &[u8]) -> Option<Rec<'_>> {
    if b.len() < 60 {
        return None;
    }
    let len = rd_u32(b, 0) as usize;
    if len < 60 || len > b.len() {
        return None;
    }
    let major = rd_u16(b, 4);
    let name_len = rd_u16(b, 56) as usize;
    let name_off = rd_u16(b, 58) as usize;
    if major != 2 || name_off + name_len > len {
        return Some(Rec { len, frn: 0, parent: 0, usn: 0, reason: 0, attrs: 0, name: &[] });
    }
    Some(Rec {
        len,
        frn: rd_u64(b, 8),
        parent: rd_u64(b, 16),
        usn: rd_u64(b, 24) as i64,
        reason: rd_u32(b, 40),
        attrs: rd_u32(b, 52),
        name: &b[name_off..name_off + name_len],
    })
}

fn decode_into(utf16le: &[u8], out: &mut String) {
    out.clear();
    let it = utf16le.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
    for ch in char::decode_utf16(it) {
        out.push(ch.unwrap_or('\u{FFFD}'));
    }
}

#[inline]
fn rec_no(frn: u64) -> u32 {
    (frn & 0x0000_FFFF_FFFF_FFFF) as u32
}

#[inline]
pub fn usn_stamp(usn: i64) -> u32 {
    ((usn.max(0) as u64) >> 8).min(u32::MAX as u64) as u32
}

fn attr_flags(a: u32) -> u8 {
    let mut f = 0;
    if a & 0x10 != 0 {
        f |= F_DIR;
    }
    if a & 0x2 != 0 {
        f |= F_HIDDEN;
    }
    if a & 0x4 != 0 {
        f |= F_SYSTEM;
    }
    f
}

/// Read the whole MFT of the volume into a fresh index.
pub fn build(vol: &mut Volume, ex: &Excluder) -> Result<Index> {
    vol.query()?;
    let mut idx = Index::new();
    let root = idx.push(&format!("{}:", vol.letter), NONE, F_DIR | F_ROOT, 0);
    idx.map_set(ROOT_RECORD, root);

    let mut buf = vec![0u8; 1 << 20];
    let mut med = MFT_ENUM_DATA_V0 { StartFileReferenceNumber: 0, LowUsn: 0, HighUsn: vol.next_usn };
    let mut name = String::new();
    loop {
        let mut ret = 0u32;
        let r = unsafe {
            DeviceIoControl(
                vol.h,
                FSCTL_ENUM_USN_DATA,
                Some(&med as *const _ as *const c_void),
                std::mem::size_of::<MFT_ENUM_DATA_V0>() as u32,
                Some(buf.as_mut_ptr() as *mut c_void),
                buf.len() as u32,
                Some(&mut ret),
                None,
            )
        };
        if let Err(e) = r {
            if e.code() == ERROR_HANDLE_EOF.to_hresult() {
                break;
            }
            return Err(e);
        }
        let ret = ret as usize;
        if ret <= 8 {
            break;
        }
        let next = rd_u64(&buf, 0);
        let mut off = 8;
        while off < ret {
            let Some(rec) = parse(&buf[off..ret]) else { break };
            off += rec.len;
            if rec.name.is_empty() {
                continue;
            }
            let r = rec_no(rec.frn);
            if r == ROOT_RECORD {
                continue;
            }
            decode_into(rec.name, &mut name);
            // parent temporarily holds the parent's record number
            let i = idx.push(&name, rec_no(rec.parent), attr_flags(rec.attrs), usn_stamp(rec.usn));
            idx.map_set(r, i);
        }
        med.StartFileReferenceNumber = next;
    }

    // Resolve parent record numbers to entry indices.
    {
        let map = &idx.map;
        for e in idx.entries.iter_mut() {
            if e.flags & F_ROOT != 0 {
                continue;
            }
            e.parent = map.get(e.parent as usize).copied().unwrap_or(NONE);
        }
    }
    idx.usn_lo = usn_stamp(vol.first_usn);
    idx.usn_hi = usn_stamp(vol.next_usn);
    idx.apply_exclusions(ex);
    idx.compact();
    idx.compute_special();
    Ok(idx)
}

pub enum WatchEnd {
    Rebuild,
}

struct Change {
    rec: u32,
    parent: u32,
    reason: u32,
    flags: u8,
    usn: i64,
    name: String,
}

/// Follow the USN journal forever, applying changes to the live index.
/// Blocks inside the kernel while nothing changes, so it costs no CPU when idle.
pub fn watch(vol: &mut Volume, ex: &Excluder) -> WatchEnd {
    let sh = shared();
    let mut start = vol.next_usn;
    let mut buf = vec![0u8; 256 * 1024];
    let mut name = String::new();
    let mask = USN_REASON_FILE_CREATE
        | USN_REASON_FILE_DELETE
        | USN_REASON_RENAME_NEW_NAME
        | USN_REASON_DATA_OVERWRITE
        | USN_REASON_DATA_EXTEND
        | USN_REASON_DATA_TRUNCATION
        | USN_REASON_CLOSE;
    loop {
        let rd = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: start,
            ReasonMask: mask,
            ReturnOnlyOnClose: 1,
            Timeout: 0,
            BytesToWaitFor: 1,
            UsnJournalID: vol.journal_id,
        };
        let mut ret = 0u32;
        let r = unsafe {
            DeviceIoControl(
                vol.h,
                FSCTL_READ_USN_JOURNAL,
                Some(&rd as *const _ as *const c_void),
                std::mem::size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
                Some(buf.as_mut_ptr() as *mut c_void),
                buf.len() as u32,
                Some(&mut ret),
                None,
            )
        };
        if let Err(e) = r {
            crate::util::log(&format!("USN journal read failed: {e}; rebuilding"));
            return WatchEnd::Rebuild;
        }
        let ret = ret as usize;
        if ret < 8 {
            continue;
        }
        start = rd_u64(&buf, 0) as i64;
        let mut changes = Vec::new();
        let mut off = 8;
        while off < ret {
            let Some(rec) = parse(&buf[off..ret]) else { break };
            off += rec.len;
            if rec.name.is_empty() {
                continue;
            }
            decode_into(rec.name, &mut name);
            changes.push(Change {
                rec: rec_no(rec.frn),
                parent: rec_no(rec.parent),
                reason: rec.reason,
                flags: attr_flags(rec.attrs),
                usn: rec.usn,
                name: name.clone(),
            });
        }
        let mut pending: Vec<(String, u32)> = Vec::new();
        if !changes.is_empty() {
            let mut idx = sh.index.write().unwrap();
            let mut dir_gone = false;
            for c in &changes {
                apply(&mut idx, c, ex, &mut dir_gone, &mut pending);
            }
            if let Some(last) = changes.last() {
                idx.usn_hi = usn_stamp(last.usn).max(idx.usn_hi);
            }
            if dir_gone {
                idx.purge_orphans();
            }
            if idx.deleted > 50_000 && idx.deleted * 5 > idx.entries.len() {
                idx.compact();
            }
        }
        if !pending.is_empty() {
            // Folders moved in from unindexed places: list their contents (outside the lock).
            let mut found = Vec::new();
            for (path, rec) in &pending {
                scan_subtree(path, *rec, ex, &mut found);
            }
            let mut idx = sh.index.write().unwrap();
            let stamp = idx.usn_hi;
            for f in found {
                let parent = idx.map_get(f.parent);
                if parent == NONE || idx.map_get(f.rec) != NONE {
                    continue;
                }
                let i = idx.push(&f.name, parent, f.flags, stamp);
                idx.map_set(f.rec, i);
            }
        }
        if sh.take_rescan() {
            return WatchEnd::Rebuild;
        }
        // Batch changes: at most ~2 wake-ups per second even under heavy disk activity.
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn apply(idx: &mut Index, c: &Change, ex: &Excluder, dir_gone: &mut bool, pending: &mut Vec<(String, u32)>) {
    let cur = idx.map_get(c.rec);
    let cur = if cur != NONE && (cur as usize) < idx.entries.len() && idx.entries[cur as usize].flags & super::F_DEL == 0 {
        cur
    } else {
        NONE
    };
    let is_dir = c.flags & F_DIR != 0;
    let remove = |idx: &mut Index, dir_gone: &mut bool| {
        if cur != NONE {
            if idx.entries[cur as usize].flags & F_DIR != 0 {
                *dir_gone = true;
            }
            idx.delete(cur);
            idx.map_set(c.rec, NONE);
        }
    };
    if c.reason & USN_REASON_FILE_DELETE != 0 {
        remove(idx, dir_gone);
        return;
    }
    let parent = idx.map_get(c.parent);
    let parent_ok = parent != NONE
        && (parent as usize) < idx.entries.len()
        && idx.entries[parent as usize].flags & super::F_DEL == 0;
    let mut excluded = !parent_ok;
    if !excluded {
        let pe = idx.entries[parent as usize];
        if pe.flags & F_ROOT != 0 && c.name.starts_with('$') {
            excluded = true;
        } else if is_dir
            && (ex.name_excluded(&c.name)
                || ex.path_excluded(&format!("{}\\{}", idx.path(parent), c.name)))
        {
            excluded = true;
        }
    }
    if excluded {
        remove(idx, dir_gone);
        return;
    }
    let stamp = usn_stamp(c.usn);
    if cur != NONE {
        idx.rename(cur, &c.name);
        let e = &mut idx.entries[cur as usize];
        e.parent = parent;
        e.flags = (e.flags & !(F_DIR | F_HIDDEN | F_SYSTEM)) | c.flags;
        e.stamp = stamp;
    } else {
        let i = idx.push(&c.name, parent, c.flags, stamp);
        idx.map_set(c.rec, i);
        // A folder moved in from an unindexed place: its contents are unknown.
        if is_dir
            && c.reason & USN_REASON_RENAME_NEW_NAME != 0
            && c.reason & USN_REASON_FILE_CREATE == 0
        {
            pending.push((idx.path(i), c.rec));
        }
    }
}

struct Found {
    rec: u32,
    parent: u32,
    flags: u8,
    name: String,
}

/// List a folder tree with FILE_ID_BOTH_DIR_INFO so every item gets its MFT record number.
fn scan_subtree(root: &str, root_rec: u32, ex: &Excluder, out: &mut Vec<Found>) {
    const FILE_LIST_DIRECTORY: u32 = 1;
    let mut queue = vec![(root.to_string(), root_rec)];
    let mut buf = vec![0u8; 64 * 1024];
    while let Some((dir, rec)) = queue.pop() {
        if out.len() > 2_000_000 {
            return;
        }
        let w = wide(&dir);
        let h = match unsafe {
            CreateFileW(
                PCWSTR(w.as_ptr()),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )
        } {
            Ok(h) => h,
            Err(_) => continue,
        };
        loop {
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    h,
                    FileIdBothDirectoryInfo,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                )
            };
            if ok.is_err() {
                break;
            }
            let mut off = 0usize;
            loop {
                let b = &buf[off..];
                if b.len() < 104 {
                    break;
                }
                let next = rd_u32(b, 0) as usize;
                let attrs = rd_u32(b, 56);
                let name_len = rd_u32(b, 60) as usize;
                let file_id = rd_u64(b, 96);
                if 104 + name_len <= b.len() {
                    let mut name = String::new();
                    decode_into(&b[104..104 + name_len], &mut name);
                    if name != "." && name != ".." {
                        let flags = attr_flags(attrs);
                        let child = rec_no(file_id);
                        let is_dir = flags & F_DIR != 0;
                        // EaSize holds the reparse tag; skip only junctions/symlinks.
                        let reparse = attrs & 0x400 != 0 && rd_u32(b, 64) & 0x2000_0000 != 0;
                        if !(is_dir && ex.name_excluded(&name)) {
                            if is_dir && !reparse {
                                queue.push((format!("{dir}\\{name}"), child));
                            }
                            out.push(Found { rec: child, parent: rec, flags, name });
                        }
                    }
                }
                if next == 0 {
                    break;
                }
                off += next;
            }
        }
        unsafe {
            let _ = CloseHandle(h);
        }
    }
}
