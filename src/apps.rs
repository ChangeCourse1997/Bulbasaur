//! Installed apps from shell:AppsFolder (desktop apps and Store/UWP apps).

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, SHGetKnownFolderItem,
    KF_FLAG_DEFAULT, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};

use crate::state::{shared, AppEntry, WM_APP_REFRESH};

static RUNNING: AtomicBool = AtomicBool::new(false);

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(kind).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn enumerate() -> Vec<AppEntry> {
    let mut out = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res: windows::core::Result<()> = (|| {
            let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
            let en: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
            loop {
                let mut items: [Option<IShellItem>; 16] = Default::default();
                let mut fetched = 0u32;
                let _ = en.Next(&mut items, Some(&mut fetched));
                if fetched == 0 {
                    break;
                }
                for item in items.iter().take(fetched as usize).flatten() {
                    let (Some(name), Some(id)) = (
                        display_name(item, SIGDN_NORMALDISPLAY),
                        display_name(item, SIGDN_PARENTRELATIVEPARSING),
                    ) else {
                        continue;
                    };
                    if name.is_empty() || id.is_empty() {
                        continue;
                    }
                    out.push(AppEntry { lower: name.to_lowercase(), name, id });
                }
            }
            Ok(())
        })();
        if let Err(e) = res {
            crate::util::log(&format!("apps enumeration failed: {e}"));
        }
        CoUninitialize();
    }
    out
}

/// Re-read the app list in the background (no-op if fresh or already running).
pub fn refresh_async(max_age: Duration) {
    let sh = shared();
    if let Some(t) = sh.apps.read().unwrap().loaded {
        if t.elapsed() < max_age {
            return;
        }
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let list = enumerate();
        let names: HashSet<String> = list.iter().map(|a| a.lower.clone()).collect();
        {
            let sh = shared();
            let mut w = sh.apps.write().unwrap();
            w.list = list;
            w.names = names;
            w.loaded = Some(Instant::now());
        }
        RUNNING.store(false, Ordering::SeqCst);
        shared().post(WM_APP_REFRESH);
    });
}
