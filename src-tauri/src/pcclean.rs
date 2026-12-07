//! PC 全体のそうじ（一時ファイル・ブラウザーの控え・シェーダー・ごみ箱など）
//! 管理者の権限が要る場所（Windows Update の控えなど）は扱わず、Windows の「ディスク クリーンアップ」に任せる
use crate::fsops::{self, measure};
use crate::kinds::Level;
use rayon::prelude::*;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq)]
pub enum How {
    /// フォルダの中身を消す（フォルダそのものは残す）。older_days より新しいものは残す
    Contents { older_days: u64 },
    /// ごみ箱を空にする（Windows の機能で）
    RecycleBin,
    /// paths が消すものそのもの（ごみ箱の取り残しなど）
    Exact,
}

pub struct PcDef {
    pub key: &'static str,
    pub group: &'static str,
    pub title: &'static str,
    note: &'static str,
    level: Level,
    pub how: How,
    /// 消す場所（見つかったものだけ使う）
    paths: fn() -> Vec<PathBuf>,
    /// これが動いている間は消さない（exe の名前）
    procs: &'static [&'static str],
}

fn env_dir(name: &str) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or_default()
}

fn local() -> PathBuf {
    env_dir("LOCALAPPDATA")
}

fn roaming() -> PathBuf {
    env_dir("APPDATA")
}

/// Chromium 系のブラウザーの、プロファイルごとの控え（Default・Profile 1 など）
fn chromium_caches(user_data: PathBuf) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(&user_data) else { return out };
    for e in rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
        // プロファイルには Preferences がある
        if !e.path().join("Preferences").is_file() {
            continue;
        }
        for sub in ["Cache", "Code Cache", "GPUCache"] {
            out.push(e.path().join(sub));
        }
    }
    out
}

fn fixed_drive_roots() -> Vec<PathBuf> {
    crate::fixed_drives().into_iter().map(PathBuf::from).collect()
}

const DEFS: &[PcDef] = &[
    PcDef {
        key: "temp",
        group: "Windows",
        title: "一時ファイル（2日より前のもの）",
        note: "アプリが作業中に置いて、そのまま残ったファイルです。いま使っているかもしれない新しいもの（2日以内）は残します。使用中で消せないものは飛ばします",
        level: Level::Safe,
        how: How::Contents { older_days: 2 },
        paths: || vec![env_dir("TEMP")],
        procs: &[],
    },
    PcDef {
        key: "crash",
        group: "Windows",
        title: "アプリが落ちたときの記録",
        note: "アプリやゲームが落ちたときに Windows が残した記録です。原因を調べないなら要りません",
        level: Level::Safe,
        how: How::Contents { older_days: 0 },
        paths: || {
            let wer = local().join("Microsoft\\Windows\\WER");
            vec![local().join("CrashDumps"), wer.join("ReportArchive"), wer.join("ReportQueue"), wer.join("Temp")]
        },
        procs: &[],
    },
    PcDef {
        key: "amd-installer",
        group: "Windows",
        title: "AMD のドライバーを入れたときの残り（C:\\AMD）",
        note: "ドライバーを入れるときに広げたファイルです。入れ終わったら要りません。入れ直すときは公式サイトからまたダウンロードします",
        level: Level::Safe,
        how: How::Contents { older_days: 0 },
        paths: || vec![PathBuf::from("C:\\AMD")],
        procs: &[],
    },
    PcDef {
        key: "chrome",
        group: "ブラウザー",
        title: "Chrome の控え",
        note: "見たページの画像などの控えです。ログインやブックマークは消えません。消したあと、最初の1回だけページの表示が少し遅くなります",
        level: Level::Safe,
        how: How::Contents { older_days: 0 },
        paths: || chromium_caches(local().join("Google\\Chrome\\User Data")),
        procs: &["chrome.exe"],
    },
    PcDef {
        key: "edge",
        group: "ブラウザー",
        title: "Edge の控え",
        note: "見たページの画像などの控えです。ログインやブックマークは消えません。消したあと、最初の1回だけページの表示が少し遅くなります",
        level: Level::Safe,
        how: How::Contents { older_days: 0 },
        paths: || chromium_caches(local().join("Microsoft\\Edge\\User Data")),
        procs: &["msedge.exe"],
    },
    PcDef {
        key: "brave",
        group: "ブラウザー",
        title: "Brave の控え",
        note: "見たページの画像などの控えです。ログインやブックマークは消えません。消したあと、最初の1回だけページの表示が少し遅くなります",
        level: Level::Safe,
        how: How::Contents { older_days: 0 },
        paths: || chromium_caches(local().join("BraveSoftware\\Brave-Browser\\User Data")),
        procs: &["brave.exe"],
    },
    PcDef {
        key: "chromium",
        group: "ブラウザー",
        title: "Chromium の控え",
        note: "見たページの画像などの控えです。ログインやブックマークは消えません",
        level: Level::Safe,
        how: How::Contents { older_days: 0 },
        paths: || chromium_caches(local().join("Chromium\\User Data")),
        procs: &["chrome.exe"],
    },
    PcDef {
        key: "firefox",
        group: "ブラウザー",
        title: "Firefox の控え",
        note: "見たページの画像などの控えです。ログインやブックマークは消えません",
        level: Level::Safe,
        how: How::Contents { older_days: 0 },
        paths: || {
            let Ok(rd) = fs::read_dir(local().join("Mozilla\\Firefox\\Profiles")) else { return Vec::new() };
            rd.flatten().map(|e| e.path().join("cache2")).collect()
        },
        procs: &["firefox.exe"],
    },
    PcDef {
        key: "discord",
        group: "アプリ",
        title: "Discord の控え",
        note: "見た画像やスタンプの控えです。ログインやメッセージは消えません",
        level: Level::Safe,
        how: How::Contents { older_days: 0 },
        paths: || {
            let d = roaming().join("discord");
            vec![d.join("Cache"), d.join("Code Cache"), d.join("GPUCache")]
        },
        procs: &["Discord.exe"],
    },
    PcDef {
        key: "shader-gpu",
        group: "ゲーム・GPU",
        title: "グラフィックの控え（シェーダー）",
        note: "ゲームの描画の部品を GPU 用に作ったものの控えです（AMD・NVIDIA・DirectX）。消しても自動で作り直しますが、次にゲームを起動したときだけ、読み込みが長くなったり、少しカクついたりします",
        level: Level::Rebuild,
        how: How::Contents { older_days: 0 },
        paths: || {
            let l = local();
            let mut v = vec![l.join("D3DSCache"), l.join("NVIDIA\\DXCache"), l.join("NVIDIA\\GLCache"), l.join("NVIDIA Corporation\\NV_Cache")];
            for s in ["DxCache", "DxcCache", "VkCache", "GLCache", "OglCache"] {
                v.push(l.join("AMD").join(s));
            }
            v
        },
        procs: &[],
    },
    PcDef {
        key: "shader-steam",
        group: "ゲーム・GPU",
        title: "Steam のシェーダーの控え",
        note: "Steam のゲームのシェーダーの控えです。消しても Steam が作り直しますが、次にゲームを起動したときだけ、準備に時間がかかります",
        level: Level::Rebuild,
        how: How::Contents { older_days: 0 },
        paths: || {
            let mut v = vec![PathBuf::from("C:\\Program Files (x86)\\Steam\\steamapps\\shadercache")];
            for d in fixed_drive_roots() {
                v.push(d.join("SteamLibrary\\steamapps\\shadercache"));
            }
            v
        },
        procs: &["steam.exe"],
    },
    PcDef {
        key: "recycle-orphans",
        group: "Windows",
        title: "ごみ箱の取り残し",
        note: "ごみ箱に入ったのに、目録（$I）が無くなったものです。ごみ箱の画面にも出ず、「ごみ箱を空にする」でも消えません。もう消したファイルなので、消しても困りません",
        level: Level::Safe,
        how: How::Exact,
        paths: recycle_orphans,
        procs: &[],
    },
    PcDef {
        key: "recycle",
        group: "Windows",
        title: "ごみ箱（すべてのドライブ）",
        note: "ごみ箱に入っているファイルを、本当に消します。消したものは元に戻せません。中身はエクスプローラーのごみ箱で確かめてください",
        level: Level::Rebuild,
        how: How::RecycleBin,
        paths: Vec::new,
        procs: &[],
    },
];

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn cutoff_of(how: How) -> Option<i64> {
    match how {
        How::Contents { older_days } if older_days > 0 => Some(now_ms() - older_days as i64 * 86_400_000),
        _ => None,
    }
}

use crate::fsops::mtime_ms;

/// フォルダの直下のうち、消す対象（cutoff より古いもの）と、その大きさ
fn targets_in(dir: &Path, cutoff: Option<i64>) -> Vec<(PathBuf, bool, u64)> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let entries: Vec<_> = rd.flatten().collect();
    entries
        .par_iter()
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            if ft.is_symlink() {
                return None;
            }
            let (bytes, newest) = if ft.is_dir() {
                let m = measure(&e.path());
                // 空のフォルダは、フォルダ自身の時刻で決める
                let t = if m.newest > 0 { m.newest } else { e.metadata().map(|md| mtime_ms(&md)).unwrap_or(0) };
                (m.bytes, t)
            } else {
                let md = e.metadata().ok()?;
                (md.len(), mtime_ms(&md))
            };
            if cutoff.is_some_and(|c| newest > c) {
                return None;
            }
            Some((e.path(), ft.is_dir(), bytes))
        })
        .collect()
}

fn existing(def: &PcDef) -> Vec<PathBuf> {
    (def.paths)().into_iter().filter(|p| if def.how == How::Exact { p.exists() } else { p.is_dir() }).collect()
}

/// 各ドライブのごみ箱で、本体（$R…）があるのに目録（$I…）が無いもの。
/// 入れている途中のものを避けるため、1日より前のものだけ
fn recycle_orphans() -> Vec<PathBuf> {
    let cutoff = now_ms() - 86_400_000;
    let mut out = Vec::new();
    for d in fixed_drive_roots() {
        let Ok(users) = fs::read_dir(d.join("$Recycle.Bin")) else { continue };
        for u in users.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
            let Ok(rd) = fs::read_dir(u.path()) else { continue };
            let names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            for n in &names {
                let Some(id) = n.strip_prefix("$R") else { continue };
                if names.iter().any(|m| m.strip_prefix("$I") == Some(id)) {
                    continue;
                }
                let p = u.path().join(n);
                let t = fs::symlink_metadata(&p).map(|m| mtime_ms(&m)).unwrap_or(0);
                if t > 0 && t < cutoff {
                    out.push(p);
                }
            }
        }
    }
    out
}

#[derive(Serialize)]
pub struct PcItem {
    key: &'static str,
    group: &'static str,
    title: &'static str,
    note: &'static str,
    level: Level,
    paths: Vec<String>,
    bytes: u64,
    /// ごみ箱のときのファイルの数
    count: Option<u64>,
}

pub fn list() -> Vec<PcItem> {
    let mut out: Vec<PcItem> = DEFS
        .par_iter()
        .filter_map(|d| {
            let (paths, bytes, count) = match d.how {
                How::RecycleBin => {
                    let (b, n) = recycle_bin_size();
                    (Vec::new(), b, Some(n))
                }
                How::Exact => {
                    let ps = existing(d);
                    let bytes = ps.par_iter().map(|p| if p.is_dir() { measure(p).bytes } else { fs::metadata(p).map(|m| m.len()).unwrap_or(0) }).sum();
                    (ps.iter().map(|p| p.display().to_string()).collect(), bytes, None)
                }
                How::Contents { .. } => {
                    let cutoff = cutoff_of(d.how);
                    let ps = existing(d);
                    let bytes = ps.par_iter().map(|p| targets_in(p, cutoff).iter().map(|t| t.2).sum::<u64>()).sum();
                    (ps.iter().map(|p| p.display().to_string()).collect(), bytes, None)
                }
            };
            Some(PcItem { key: d.key, group: d.group, title: d.title, note: d.note, level: d.level, paths, bytes, count })
        })
        .filter(|c| c.bytes >= 1024 * 1024)
        .collect();
    out.sort_by(|a, b| a.level.cmp(&b.level).then(b.bytes.cmp(&a.bytes)));
    out
}

pub fn find(key: &str) -> Option<&'static PcDef> {
    DEFS.iter().find(|d| d.key == key)
}

/// 消してはいけない理由（無ければ None）
pub fn busy_reason(def: &PcDef) -> Option<String> {
    let mut running: Vec<String> = crate::procs::list()
        .into_iter()
        .map(|p| p.name)
        .filter(|n| def.procs.iter().any(|x| n.eq_ignore_ascii_case(x)))
        .collect();
    running.sort();
    running.dedup();
    if !running.is_empty() {
        return Some(format!("{} が動いています。閉じてからもう一度押してください", running.join("、")));
    }
    None
}

/// 中身を消す。戻り値はドライブを測るための場所
pub fn clean(def: &PcDef, prog: &fsops::Progress) -> PathBuf {
    let cutoff = cutoff_of(def.how);
    let dirs = existing(def);
    if def.how == How::Exact {
        for p in &dirs {
            if p.is_dir() {
                fsops::remove_tree(p, prog);
            } else {
                fsops::remove_file_counted(p, prog);
            }
        }
        return dirs.into_iter().next().unwrap_or_else(|| PathBuf::from("C:\\"));
    }
    for dir in &dirs {
        for (p, is_dir, _) in targets_in(dir, cutoff) {
            // 動いているプログラムの入ったフォルダ（インストーラーの途中など）は触らない
            if is_dir && crate::running_under(&p).is_some() {
                continue;
            }
            if is_dir {
                fsops::remove_tree(&p, prog);
            } else {
                fsops::remove_file_counted(&p, prog);
            }
        }
    }
    dirs.into_iter().next().unwrap_or_else(|| PathBuf::from("C:\\"))
}

// ---------- ごみ箱 ----------

#[cfg(windows)]
pub fn recycle_bin_size() -> (u64, u64) {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    // 場所を渡さないと、すべてのドライブの合計
    match unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) } {
        Ok(()) => (info.i64Size.max(0) as u64, info.i64NumItems.max(0) as u64),
        Err(_) => (0, 0),
    }
}

#[cfg(windows)]
pub fn empty_recycle_bin() -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::{SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND};
    unsafe { SHEmptyRecycleBinW(HWND::default(), PCWSTR::null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND) }
        .map_err(|e| format!("ごみ箱を空にできませんでした: {e}"))
}

#[cfg(not(windows))]
pub fn recycle_bin_size() -> (u64, u64) {
    (0, 0)
}

#[cfg(not(windows))]
pub fn empty_recycle_bin() -> Result<(), String> {
    Err("Windows だけです".into())
}
