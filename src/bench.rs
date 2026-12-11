//! `bulbasaur.exe --bench [out-file] [query...]`: build the index, then print timings,
//! memory use and the top results for some queries. A diagnostic, not part of the UI.

use std::io::Write;
use std::time::Instant;

use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::index::{mft, walk, Excluder, Index};
use crate::state::shared;
use crate::util::fmt_num;

fn mem_mb() -> f64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb);
    }
    pmc.WorkingSetSize as f64 / 1_048_576.0
}

pub fn run(args: &[String]) {
    let out_path = args.first().cloned().unwrap_or_else(|| "bench.txt".into());
    let queries: Vec<String> = if args.len() > 1 {
        args[1..].to_vec()
    } else {
        ["resume", "chrome", "notepad", "word", "od resume", "dl ", "pdf", "rsm", "bulbasaur"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    };
    let mut out = std::fs::File::create(&out_path).expect("create output file");
    let sh = shared();
    let ex = Excluder::new(&sh.config);
    let _ = writeln!(out, "elevated: {}   memory at start: {:.1} MB", sh.elevated, mem_mb());

    let t = Instant::now();
    let mut vol_for_watch = None;
    let idx = if sh.elevated {
        let mut vol = mft::Volume::open('C').expect("open volume");
        let i = mft::build(&mut vol, &ex).expect("mft build");
        vol_for_watch = Some(vol);
        i
    } else {
        let mut i = Index::new();
        let _ = walk::add_walked(&mut i, "C:\\", &ex);
        i.compute_special();
        i
    };
    let build = t.elapsed();
    let n = idx.live_count();
    let (ecap, ncap, mcap) = (idx.entries.capacity(), idx.names.capacity(), idx.map.capacity());
    sh.swap_index(idx);
    let _ = writeln!(
        out,
        "index: {} items in {:.2}s | entries {:.1} MB, names {:.1} MB, map {:.1} MB | process working set {:.1} MB",
        fmt_num(n),
        build.as_secs_f64(),
        (ecap * 16) as f64 / 1_048_576.0,
        ncap as f64 / 1_048_576.0,
        (mcap * 4) as f64 / 1_048_576.0,
        mem_mb()
    );

    // apps
    let t = Instant::now();
    crate::apps::refresh_async(std::time::Duration::ZERO);
    while sh.apps.read().unwrap().loaded.is_none() && t.elapsed().as_secs() < 20 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = writeln!(out, "apps: {} in {:.2}s", sh.apps.read().unwrap().list.len(), t.elapsed().as_secs_f64());

    for q in &queries {
        // warm + timed run
        let g = sh.gen.load(std::sync::atomic::Ordering::SeqCst);
        let _ = crate::search::search(q, g);
        let t = Instant::now();
        let hits = crate::search::search(q, g).unwrap_or_default();
        let _ = writeln!(out, "\nquery {:?}: {} hits in {:.1} ms", q, hits.len(), t.elapsed().as_secs_f64() * 1000.0);
        for h in hits.iter().take(8) {
            let _ = writeln!(out, "  {:<40} {:<9} {}", h.name, h.label, h.detail);
        }
    }
    if let Some(mut vol) = vol_for_watch {
        std::thread::spawn(move || {
            let ex = Excluder::new(&shared().config);
            let _ = mft::watch(&mut vol, &ex);
        });
        usn_probe(&mut out);
    }
    let _ = writeln!(out, "\nprocess working set at end: {:.1} MB", mem_mb());
}

fn count(q: &str) -> usize {
    let g = shared().gen.load(std::sync::atomic::Ordering::SeqCst);
    crate::search::search(q, g)
        .unwrap_or_default()
        .iter()
        .filter(|h| h.name.to_lowercase().contains(&q.to_lowercase()))
        .count()
}

/// Live-update check through the USN journal watcher.
fn usn_probe(out: &mut std::fs::File) {
    let wait = || std::thread::sleep(std::time::Duration::from_millis(1500));
    let dir = crate::util::data_dir();
    let a = dir.join("zzprobe_alpha.txt");
    let b = dir.join("zzprobe_beta.txt");
    let _ = std::fs::write(&a, "probe");
    wait();
    let _ = writeln!(out, "\nUSN probe: created zzprobe_alpha.txt -> found {}", count("zzprobe_alpha"));
    let _ = std::fs::rename(&a, &b);
    wait();
    let _ = writeln!(
        out,
        "USN probe: renamed to zzprobe_beta.txt -> alpha {}, beta {}",
        count("zzprobe_alpha"),
        count("zzprobe_beta")
    );
    let _ = std::fs::remove_file(&b);
    wait();
    let _ = writeln!(out, "USN probe: deleted -> beta {}", count("zzprobe_beta"));
    // A folder moved in from an excluded place (%LOCALAPPDATA%\Temp) must get its contents indexed.
    let tmp = std::path::PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default())
        .join("Temp")
        .join("zzprobe_dir");
    let _ = std::fs::create_dir_all(tmp.join("sub"));
    let _ = std::fs::write(tmp.join("sub").join("zzprobe_inner.txt"), "x");
    wait();
    let dest = dir.join("zzprobe_dir");
    let _ = std::fs::rename(&tmp, &dest);
    wait();
    let _ = writeln!(out, "USN probe: folder moved in from Temp -> inner file found {}", count("zzprobe_inner"));
    let _ = std::fs::remove_dir_all(&dest);
    wait();
    let _ = writeln!(out, "USN probe: folder deleted -> inner file found {}", count("zzprobe_inner"));
}
