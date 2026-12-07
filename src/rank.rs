//! File-type classes (what you'd actually open vs. system noise) and launch history.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::util::{data_dir, now_secs};

pub const C_FOLDER: u8 = 0;
pub const C_APP: u8 = 1; // Start menu / Store app (AppsFolder)
pub const C_EXE: u8 = 2;
pub const C_LINK: u8 = 3;
pub const C_DOC: u8 = 4;
pub const C_MEDIA: u8 = 5;
pub const C_ARCHIVE: u8 = 6;
pub const C_CODE: u8 = 7;
pub const C_OTHER: u8 = 8;
pub const C_SYSTEM: u8 = 9;

pub fn ext_of(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => &name[i + 1..],
        _ => "",
    }
}

pub fn classify(name: &str, is_dir: bool) -> u8 {
    if is_dir {
        return C_FOLDER;
    }
    let ext = ext_of(name);
    if ext.is_empty() {
        return C_OTHER;
    }
    if ext.len() > 10 {
        return C_OTHER;
    }
    let mut buf = [0u8; 10];
    for (i, b) in ext.bytes().enumerate() {
        buf[i] = b.to_ascii_lowercase();
    }
    let e = std::str::from_utf8(&buf[..ext.len()]).unwrap_or("");
    match e {
        "exe" | "msc" | "appref-ms" => C_EXE,
        "lnk" | "url" => C_LINK,
        "pdf" | "doc" | "docx" | "docm" | "dot" | "dotx" | "odt" | "rtf" | "txt" | "md" | "xls"
        | "xlsx" | "xlsm" | "xlsb" | "csv" | "tsv" | "ods" | "ppt" | "pptx" | "pptm" | "odp"
        | "pages" | "numbers" | "key" | "epub" | "mobi" | "one" | "vsd" | "vsdx" | "tex"
        | "pub" | "xps" | "oxps" | "eml" | "msg" => C_DOC,
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "heic" | "heif" | "tif" | "tiff"
        | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "psd" | "ai" | "xcf" | "avif"
        | "mp4" | "mkv" | "mov" | "avi" | "wmv" | "webm" | "m4v" | "flv" | "mpg" | "mpeg"
        | "3gp" | "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "wma" | "opus" | "aiff"
        | "mid" | "midi" => C_MEDIA,
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "iso" | "img"
        | "vhd" | "vhdx" | "msi" | "msix" | "appx" | "dmg" | "apk" => C_ARCHIVE,
        "py" | "rs" | "js" | "ts" | "jsx" | "tsx" | "java" | "c" | "cpp" | "cc" | "h" | "hpp"
        | "cs" | "go" | "rb" | "php" | "html" | "htm" | "css" | "scss" | "json" | "yaml"
        | "yml" | "toml" | "xml" | "sql" | "sh" | "ps1" | "bat" | "cmd" | "ipynb" | "kt"
        | "swift" | "lua" | "r" | "vue" | "svelte" | "ini" | "cfg" | "conf" | "sln"
        | "csproj" | "gradle" | "dart" => C_CODE,
        "dll" | "sys" | "mui" | "pdb" | "cat" | "manifest" | "dat" | "etl" | "tmp" | "ocx"
        | "cpl" | "drv" | "inf" | "pnf" | "lib" | "obj" | "o" | "a" | "so" | "dylib" | "pyc"
        | "pyo" | "pyd" | "class" | "node" | "cab" | "msp" | "mum" | "nls" | "tlb" | "winmd"
        | "idx" | "pak" | "bin" | "lock" | "cache" | "regtrans-ms" | "blf" | "evtx" | "db-wal"
        | "db-shm" | "ldb" | "sst" | "jfm" | "edb" | "chk" | "aux" | "mof" | "mfl" | "cdxml"
        | "ps1xml" | "psd1" | "psm1" | "admx" | "adml" | "ax" | "efi" | "ttc" | "fon" | "rll"
        | "dic" | "lex" | "tbl" | "rsrc" | "res" | "resources" | "map" | "log1" | "log2"
        | "ilk" | "exp" | "rlib" | "rmeta" | "d" | "pch" | "ipch" | "tlog" | "lastbuildstate" => {
            C_SYSTEM
        }
        _ => C_OTHER,
    }
}

pub fn class_boost(c: u8) -> i32 {
    match c {
        C_APP => 60,
        C_EXE => 5,
        C_LINK => 25,
        C_DOC => 28,
        C_MEDIA => 20,
        C_FOLDER => 18,
        C_ARCHIVE => 10,
        C_CODE => 8,
        C_OTHER => 0,
        C_SYSTEM => -60,
        _ => 0,
    }
}

pub fn label(c: u8, name: &str) -> String {
    match c {
        C_FOLDER => "Folder".into(),
        C_APP => "App".into(),
        C_EXE => "Program".into(),
        C_LINK => "Shortcut".into(),
        _ => {
            let e = ext_of(name);
            if e.is_empty() {
                "File".into()
            } else {
                e.to_ascii_uppercase()
            }
        }
    }
}

// ---------------------------------------------------------------- history

#[derive(Serialize, Deserialize, Clone, Copy, Default)]
pub struct Usage {
    pub count: u32,
    pub last: u64,
}

#[derive(Serialize, Deserialize, Default)]
pub struct History {
    #[serde(default)]
    pub items: HashMap<String, Usage>,
}

impl History {
    fn path() -> std::path::PathBuf {
        data_dir().join("history.json")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Ok(s) = serde_json::to_string(self) {
            let tmp = Self::path().with_extension("tmp");
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, Self::path());
            }
        }
    }

    pub fn record(&mut self, key: &str) {
        let u = self.items.entry(key.to_string()).or_default();
        u.count = u.count.saturating_add(1);
        u.last = now_secs();
        if self.items.len() > 3000 {
            // drop the 500 least recently used
            let mut v: Vec<(String, u64)> =
                self.items.iter().map(|(k, u)| (k.clone(), u.last)).collect();
            v.sort_by_key(|x| x.1);
            for (k, _) in v.into_iter().take(500) {
                self.items.remove(&k);
            }
        }
    }

    pub fn boost(&self, key: &str, now: u64) -> i32 {
        match self.items.get(key) {
            None => 0,
            Some(u) => {
                let c = (8.0 * (1.0 + u.count as f32).ln()).min(25.0) as i32;
                let age = now.saturating_sub(u.last);
                let r = if age < 86_400 {
                    15
                } else if age < 7 * 86_400 {
                    10
                } else if age < 30 * 86_400 {
                    5
                } else {
                    0
                };
                c + r
            }
        }
    }
}
