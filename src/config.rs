//! User configuration, stored at %LOCALAPPDATA%\Bulbasaur\config.toml.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Videos,
};

use crate::util::{data_dir, expand_env, known_folder};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// Global shortcut, e.g. "alt+space", "ctrl+shift+f".
    pub hotkey: String,
    /// Maximum number of results kept per query.
    pub max_results: usize,
    /// Rows visible in the popup before scrolling.
    pub visible_rows: usize,
    /// Folders with these names are never indexed (anywhere on disk).
    pub exclude_dir_names: Vec<String>,
    /// These exact folders (and everything below them) are never indexed.
    pub exclude_paths: Vec<String>,
    /// Extra folders/drives to index by walking them (e.g. "Z:\\" for a NAS share).
    pub extra_roots: Vec<String>,
    /// Brightness hotkeys for the monitor under the cursor ("" disables).
    pub brightness_down: String,
    pub brightness_up: String,
    /// Brightness change per key press, in percent.
    pub brightness_step: u32,
    /// Full path of Code.exe for Ctrl+Shift+Enter ("" = find it automatically).
    pub vscode_path: String,
    /// Brings Firefox (an open window, else a new one) to the monitor under the mouse ("" disables).
    pub firefox_hotkey: String,
    /// Full path of firefox.exe ("" = find it automatically).
    pub firefox_path: String,
    /// Game boost always closes these exes (if running).
    pub game_boost_close: Vec<String>,
    /// Game boost never closes these exes.
    pub game_boost_keep: Vec<String>,
    /// Game boost also closes any other app using at least this much RAM (MB).
    pub game_boost_min_mb: u32,
    /// Scope prefixes: typing "<key> <term>" searches only inside that folder.
    pub scopes: BTreeMap<String, String>,
    /// Web shortcuts: typing "<key> <text>" opens the link with the text filled in.
    pub web: BTreeMap<String, String>,
    /// What was wrong with config.toml when it was loaded, shown in the tray tooltip.
    /// Never saved to the file.
    #[serde(skip)]
    pub problem: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            hotkey: "alt+space".into(),
            max_results: 60,
            visible_rows: 8,
            exclude_dir_names: [
                "node_modules", ".git", ".svn", ".hg", "__pycache__", ".pytest_cache", ".mypy_cache",
                ".cache", "cache", "cache2", "code cache", "gpucache", "shadercache", "dawncache",
                "grshadercache", "cache_data", "$recycle.bin", "system volume information",
                "$windows.~bt", "$windows.~ws", "$winreagent",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            exclude_paths: [
                "C:\\Windows\\WinSxS",
                "C:\\Windows\\Installer",
                "C:\\Windows\\servicing",
                "C:\\Windows\\Temp",
                "C:\\Windows\\SoftwareDistribution",
                "C:\\Windows\\assembly",
                "C:\\Windows\\Prefetch",
                "C:\\Windows\\Logs",
                "C:\\Windows\\System32\\DriverStore",
                "C:\\Windows\\System32\\catroot",
                "C:\\Windows\\System32\\catroot2",
                "C:\\Windows\\Microsoft.NET\\assembly",
                "C:\\ProgramData\\Microsoft\\Windows Defender",
                "C:\\ProgramData\\Package Cache",
                "%LOCALAPPDATA%\\Temp",
                "%LOCALAPPDATA%\\Packages",
                "%LOCALAPPDATA%\\Microsoft\\Windows\\INetCache",
                "%LOCALAPPDATA%\\Microsoft\\Windows\\WebCache",
                "%LOCALAPPDATA%\\Microsoft\\Windows\\Explorer",
                "%LOCALAPPDATA%\\D3DSCache",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            extra_roots: vec![],
            brightness_down: "f9".into(),
            brightness_up: "f10".into(),
            brightness_step: 5,
            vscode_path: String::new(),
            firefox_hotkey: "ctrl+alt+f".into(),
            firefox_path: String::new(),
            game_boost_close: [
                "onedrive.exe", "teams.exe", "ms-teams.exe", "msedge.exe", "chrome.exe",
                "adobe desktop service.exe", "creative cloud.exe", "dropbox.exe",
                "googledrivefs.exe", "skype.exe", "phoneexperiencehost.exe", "widgets.exe",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            game_boost_keep: [
                "steam.exe", "steamwebhelper.exe", "epicgameslauncher.exe", "discord.exe",
                "obs64.exe", "nvcontainer.exe", "nvidia app.exe", "rtkauduservice64.exe",
                "code.exe", "bulbasaur.exe",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            game_boost_min_mb: 400,
            scopes: default_scopes(),
            web: default_web(),
            problem: None,
        }
    }
}

fn default_web() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("aram".into(), "https://op.gg/lol/modes/aram-mayhem/{slug}/build".into());
    m
}

fn default_scopes() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    if let Ok(od) = std::env::var("OneDrive") {
        m.insert("od".into(), od);
    }
    let kf = [
        ("dl", &FOLDERID_Downloads),
        ("doc", &FOLDERID_Documents),
        ("dt", &FOLDERID_Desktop),
        ("pic", &FOLDERID_Pictures),
        ("vid", &FOLDERID_Videos),
        ("mus", &FOLDERID_Music),
    ];
    for (k, id) in kf {
        if let Some(p) = known_folder(id) {
            m.insert(k.into(), p);
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        m.insert("home".into(), home);
    }
    m.insert("pf".into(), "C:\\Program Files".into());
    m
}

const HEADER: &str = "\
# Bulbasaur configuration. Restart Bulbasaur (tray icon -> Exit, then start it again) after editing.
#
# hotkey            : global shortcut, e.g. \"alt+space\", \"ctrl+space\", \"ctrl+shift+f\"
# exclude_dir_names : folder names that are skipped wherever they appear
# exclude_paths     : exact folders that are skipped (%VARIABLES% are expanded)
# extra_roots       : extra drives, folders or network shares to index by walking them,
#                     e.g. ['Z:\\'] or ['\\\\server\\share']
# brightness_down / brightness_up : keys that dim/brighten the monitor under the mouse (\"\" = off)
# brightness_step   : percent per key press
# vscode_path       : Code.exe used by Ctrl+Shift+Enter (\"\" = find it automatically)
# firefox_hotkey    : brings Firefox (or a new window) to the monitor under the mouse (\"\" = off)
# firefox_path      : firefox.exe used by firefox_hotkey (\"\" = find it automatically)
# game_boost_close  : exe names \"Game boost\" always closes, e.g. \"chrome.exe\"
# game_boost_keep   : exe names it never closes (launchers, voice chat, drivers...)
# game_boost_min_mb : it also closes any other app using at least this many MB of RAM
# [scopes]          : type \"<key> <term>\" to search only inside that folder, e.g. \"od resume\"
# [web]             : type \"<key> <text>\" and press Enter to open the link with the text filled in.
#                     {} = the text as typed (URL-encoded); {slug} = lower-case letters/digits only,
#                     e.g. aram = \"https://op.gg/lol/modes/aram-mayhem/{slug}/build\" (\"aram Miss Fortune\")

";

pub fn load() -> Config {
    let path = data_dir().join("config.toml");
    let mut cfg = match std::fs::read_to_string(&path) {
        Ok(s) => parse(&s),
        // Only a missing file gets the defaults written. Any other read error (wrong encoding,
        // file locked) must not overwrite the user's settings.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let c = Config::default();
            if let Ok(body) = toml::to_string_pretty(&c) {
                let _ = std::fs::write(&path, format!("{HEADER}{body}"));
            }
            c
        }
        Err(e) => Config {
            problem: Some(format!("config.toml could not be read ({e}). Using default settings")),
            ..Config::default()
        },
    };
    if let Some(p) = &cfg.problem {
        crate::util::log(p);
    }
    for v in cfg.scopes.values_mut() {
        *v = expand_env(v);
    }
    cfg.exclude_paths = cfg.exclude_paths.iter().map(|p| expand_env(p)).collect();
    cfg.extra_roots = cfg.extra_roots.iter().map(|p| expand_env(p)).collect();
    cfg.max_results = cfg.max_results.clamp(5, 500);
    cfg.visible_rows = cfg.visible_rows.clamp(3, 20);
    cfg
}

/// Parse config.toml. A syntax error or a value of the wrong type means the defaults are used;
/// a setting name that doesn't exist (usually a typo) is ignored. Either way `problem` says so.
fn parse(s: &str) -> Config {
    match toml::from_str::<Config>(s) {
        Ok(mut c) => {
            c.problem = unknown_keys(s)
                .map(|k| format!("config.toml: unknown setting {k} (ignored, check the spelling)"));
            c
        }
        Err(e) => {
            let msg = e.message().lines().next().unwrap_or("").trim();
            let line = e.span().and_then(|r| s.get(..r.start)).map(|b| b.matches('\n').count() + 1);
            let at = line.map(|l| format!(" line {l}")).unwrap_or_default();
            Config {
                problem: Some(format!("config.toml{at}: {msg}. Using default settings")),
                ..Config::default()
            }
        }
    }
}

/// Top-level setting names in `s` that Config doesn't have, e.g. "extra_root".
fn unknown_keys(s: &str) -> Option<String> {
    let Ok(toml::Value::Table(known)) = toml::Value::try_from(Config::default()) else {
        return None;
    };
    let user: toml::Table = toml::from_str(s).ok()?;
    let bad: Vec<&str> =
        user.keys().filter(|k| !known.contains_key(*k)).map(|k| k.as_str()).collect();
    (!bad.is_empty()).then(|| bad.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_file_loads_without_problems() {
        let body = toml::to_string_pretty(&Config::default()).unwrap();
        let c = parse(&format!("{HEADER}{body}"));
        assert_eq!(c.problem, None);
    }

    #[test]
    fn syntax_error_names_the_line_and_uses_defaults() {
        let c = parse("hotkey = \"ctrl+space\"\nextra_roots = ['\\\\HOME\\share'\n");
        let p = c.problem.unwrap();
        assert!(p.starts_with("config.toml line "), "{p}");
        assert!(p.ends_with("Using default settings"), "{p}");
        assert_eq!(c.hotkey, "alt+space");
    }

    #[test]
    fn wrong_value_type_names_the_line() {
        let c = parse("hotkey = \"ctrl+space\"\nmax_results = \"lots\"\n");
        let p = c.problem.unwrap();
        assert!(p.starts_with("config.toml line 2:"), "{p}");
    }

    #[test]
    fn misspelled_setting_is_reported_and_the_rest_kept() {
        let c = parse("hotkey = \"ctrl+space\"\nextra_root = ['Z:\\']\n");
        assert_eq!(
            c.problem.as_deref(),
            Some("config.toml: unknown setting extra_root (ignored, check the spelling)")
        );
        assert_eq!(c.hotkey, "ctrl+space");
        assert!(c.extra_roots.is_empty());
    }

    #[test]
    fn user_scopes_and_web_keys_are_not_unknown() {
        let c = parse("[scopes]\nnas = '\\\\HOME\\personal_folder'\n[web]\nyt = 'https://x/{}'\n");
        assert_eq!(c.problem, None);
    }
}
