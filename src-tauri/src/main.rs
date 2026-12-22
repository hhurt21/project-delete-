#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[allow(unused_imports)]
use crate::ssort::SSort;
mod ssort;
mod caches;
mod consolidate;
mod contents;
mod fsops;
mod history;
mod apps;
mod kinds;
mod pcclean;
mod procs;
mod projects;
mod scan;
mod userfiles;
mod watch;

use kinds::Kind;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_dialog::DialogExt;

// ---------- 設定（探す場所） ----------

#[derive(Serialize, Deserialize, Clone, Default)]
struct Settings {
    roots: Vec<String>,
    /// プロジェクトの置き場（容量の一覧を出す場所）
    #[serde(default = "default_projects_dir")]
    projects_dir: String,
}

/// D:\claude があればそこ、無ければユーザーのフォルダ
fn default_projects_dir() -> String {
    let claude = Path::new("D:\\claude");
    if claude.is_dir() {
        return claude.display().to_string();
    }
    std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).display().to_string()).unwrap_or_default()
}

/// 設定と履歴の置き場（%APPDATA%\rust-cleaner）
fn data_dir() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("rust-cleaner")
}

fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

#[cfg(windows)]
fn fixed_drives() -> Vec<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_FIXED: u32 = 3;
    (b'A'..=b'Z')
        .map(|c| format!("{}:\\", c as char))
        .filter(|d| {
            let w: Vec<u16> = d.encode_utf16().chain([0]).collect();
            unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) == DRIVE_FIXED }
        })
        .collect()
}

#[cfg(not(windows))]
fn fixed_drives() -> Vec<String> {
    Vec::new()
}

/// はじめての既定: ユーザーのフォルダと、C 以外の内蔵ドライブ全体
fn default_settings() -> Settings {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE") {
        roots.push(PathBuf::from(home).display().to_string());
    }
    for d in fixed_drives() {
        if !d.eq_ignore_ascii_case("C:\\") {
            roots.push(d);
        }
    }
    Settings { roots, projects_dir: default_projects_dir() }
}

fn load_settings() -> Settings {
    fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(default_settings)
}

fn save_settings(s: &Settings) -> Result<(), String> {
    let p = settings_path();
    if let Some(dir) = p.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    fs::write(&p, serde_json::to_string_pretty(s).unwrap()).map_err(|e| e.to_string())
}

#[tauri::command]
fn get_settings() -> Settings {
    load_settings()
}

#[tauri::command]
async fn add_root(app: AppHandle) -> Result<Settings, String> {
    let picked = app.dialog().file().set_title("探すフォルダを選んでください").blocking_pick_folder();
    let mut s = load_settings();
    if let Some(p) = picked.and_then(|f| f.into_path().ok()) {
        let p = p.display().to_string();
        if !s.roots.iter().any(|r| r.eq_ignore_ascii_case(&p)) {
            s.roots.push(p);
            save_settings(&s)?;
        }
    }
    Ok(s)
}

#[tauri::command]
fn remove_root(path: String) -> Result<Settings, String> {
    let mut s = load_settings();
    s.roots.retain(|r| !r.eq_ignore_ascii_case(&path));
    save_settings(&s)?;
    Ok(s)
}

#[tauri::command]
fn reset_roots() -> Result<Settings, String> {
    let mut s = load_settings();
    s.roots = default_settings().roots;
    save_settings(&s)?;
    Ok(s)
}

#[tauri::command]
async fn pick_projects_dir(app: AppHandle) -> Result<Settings, String> {
    let picked = app.dialog().file().set_title("プロジェクトの置き場を選んでください").blocking_pick_folder();
    let mut s = load_settings();
    if let Some(p) = picked.and_then(|f| f.into_path().ok()) {
        s.projects_dir = p.display().to_string();
        save_settings(&s)?;
    }
    Ok(s)
}

#[tauri::command]
async fn list_projects(shared: State<'_, Shared>) -> Result<projects::ProjectsReply, String> {
    let dir = PathBuf::from(load_settings().projects_dir);
    let reply =
        tauri::async_runtime::spawn_blocking(move || projects::list(&dir)).await.map_err(|e| e.to_string())??;
    // ここで見つけて「消せる」と出したものだけ、カードのボタンから消せるようにする
    let mut allowed = shared.allowed.lock().unwrap();
    let mut found = shared.found.lock().unwrap();
    for item in reply.projects.iter().flat_map(|p| &p.items).filter(|i| i.deletable) {
        for p in &item.paths {
            allowed.insert(key(Path::new(p)), item.kind);
            if item.kind == Kind::RustTarget {
                found.insert(key(Path::new(p)));
            }
        }
    }
    Ok(reply)
}

#[derive(Serialize)]
struct ItemsReply {
    result: CleanResult,
    /// 消さなかった場所と理由
    skipped: Vec<String>,
}

/// 消してはいけない理由（無ければ None）。種類ごとに確かめる
fn item_busy_reason(path: &Path, kind: Kind) -> Option<String> {
    match kind {
        Kind::RustTarget => busy_reason(path),
        Kind::RustIncremental => kinds::cargo_target_above(path).and_then(busy_reason),
        _ => running_under(path),
    }
}

/// 一覧で「消せる」と出したものを消す
#[tauri::command]
async fn clean_items(
    app: AppHandle,
    shared: State<'_, Shared>,
    paths: Vec<String>,
    label: Option<String>,
) -> Result<ItemsReply, String> {
    let allowed: Vec<(PathBuf, Option<Kind>)> = {
        let a = shared.allowed.lock().unwrap();
        paths.iter().map(|p| (PathBuf::from(p), a.get(&key(Path::new(p))).copied())).collect()
    };
    tauri::async_runtime::spawn_blocking(move || {
        let mut ok = Vec::new();
        let mut skipped = Vec::new();
        for (p, kind) in allowed {
            let Some(kind) = kind else {
                skipped.push(format!("{}：一覧で「消せる」と出したものではないので消しません", p.display()));
                continue;
            };
            if !p.exists() {
                continue;
            }
            // 測った後に中身が変わっていないか、もう一度見分ける
            if kinds::classify(&p) != Some(kind) || !kinds::deletable(kind, &p) {
                skipped.push(format!("{}：中身が変わったので消しません。「測り直す」を押してください", p.display()));
                continue;
            }
            if let Some(why) = item_busy_reason(&p, kind) {
                skipped.push(format!("{}：{why}", p.display()));
                continue;
            }
            ok.push(p);
        }
        let drive = ok.first().cloned().unwrap_or_default();
        let count = ok.len();
        let result = run_clean(&app, ok, &drive);
        history::add(label.as_deref().unwrap_or("片づけ"), freed_of(&result), count);
        Ok(ItemsReply { result, skipped })
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------- 探す ----------

#[derive(Default)]
struct App {
    /// 探して見つけた target（ここに無い場所は消さない）
    found: Mutex<HashSet<String>>,
    /// プロジェクトの一覧で「消せる」と出した場所と種類
    allowed: Mutex<HashMap<String, Kind>>,
    scanning: AtomicBool,
    cancel: AtomicBool,
    /// 中身を1件ずつ出した作業フォルダ（場所 → 回の番号と並び）。ここに出したものだけ消せる
    contents: Mutex<HashMap<String, (u64, Vec<contents::Row>)>>,
    contents_gen: AtomicU64,
}

type Shared = Arc<App>;

fn key(p: &Path) -> String {
    p.display().to_string().to_lowercase()
}

/// 入れ子になった場所は外の方だけ残す
fn outer_roots(roots: &[String]) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = roots.iter().map(PathBuf::from).filter(|p| p.is_dir()).collect();
    // 短い（外側の）方から入れる
    paths.ssort_by_key(|p| key(p).len());
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if !out.iter().any(|o| key(o).trim_end_matches('\\') == key(&p).trim_end_matches('\\') || under(&p, o)) {
            out.push(p);
        }
    }
    out
}

#[derive(Serialize, Clone)]
struct ScanProgress {
    dirs: u64,
    found: usize,
}

#[derive(Serialize, Clone)]
struct ScanDone {
    dirs: u64,
    found: usize,
    cancelled: bool,
    seconds: f64,
}

#[tauri::command]
fn start_scan(app: AppHandle, shared: State<Shared>) -> Result<(), String> {
    if shared.scanning.swap(true, Ordering::SeqCst) {
        return Err("いま探しています。終わるまで待つか「探すのをやめる」を押してください".into());
    }
    shared.cancel.store(false, Ordering::SeqCst);
    let shared = shared.inner().clone();
    let roots = outer_roots(&load_settings().roots);
    std::thread::spawn(move || {
        let started = Instant::now();
        let seen = AtomicU64::new(0);
        let count = AtomicU64::new(0);
        let done = AtomicBool::new(false);
        std::thread::scope(|sc| {
            sc.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let _ = app.emit(
                        "scan-progress",
                        ScanProgress { dirs: seen.load(Ordering::Relaxed), found: count.load(Ordering::Relaxed) as usize },
                    );
                    std::thread::sleep(Duration::from_millis(300));
                }
            });
            let w = scan::Walk { cancel: &shared.cancel, seen_dirs: &seen };
            // 探す場所が重なっても二重に出さない（found は一覧の欄からも足されるので別に持つ）
            let seen_targets = Mutex::new(HashSet::new());
            let found = |target: PathBuf| {
                if !seen_targets.lock().unwrap().insert(key(&target)) {
                    return;
                }
                shared.found.lock().unwrap().insert(key(&target));
                count.fetch_add(1, Ordering::Relaxed);
                let info = scan::inspect(&target);
                let _ = app.emit("scan-found", info);
            };
            for r in &roots {
                if scan::is_cargo_target(r) {
                    found(r.clone());
                } else {
                    scan::walk(r, &w, &found);
                }
            }
            done.store(true, Ordering::Relaxed);
        });
        let _ = app.emit(
            "scan-done",
            ScanDone {
                dirs: seen.load(Ordering::Relaxed),
                found: count.load(Ordering::Relaxed) as usize,
                cancelled: shared.cancel.load(Ordering::Relaxed),
                seconds: started.elapsed().as_secs_f64(),
            },
        );
        shared.scanning.store(false, Ordering::SeqCst);
    });
    Ok(())
}

#[tauri::command]
fn cancel_scan(shared: State<Shared>) {
    shared.cancel.store(true, Ordering::SeqCst);
}

// ---------- 消す ----------

#[derive(Serialize, Clone)]
struct CleanResult {
    /// 消したファイルの大きさの合計
    freed: u64,
    /// ドライブの空きが実際に増えた量（測れたときだけ）
    disk_freed: Option<i64>,
    /// 消せなかったファイルの数（使用中など）
    failed: u64,
    first_error: Option<String>,
}

fn under(path: &Path, dir: &Path) -> bool {
    let p = key(path);
    let d = key(dir);
    let d = d.trim_end_matches('\\');
    p.starts_with(&format!("{d}\\"))
}

/// 消してはいけない理由（無ければ None）
fn busy_reason(target: &Path) -> Option<String> {
    running_under(target).or_else(|| building(target))
}

/// ビルド中なら、その理由。cargo はビルド中これらのファイルを握っている（新しい cargo は2つに分かれた）
fn building(target: &Path) -> Option<String> {
    for dir in lock_dirs(target) {
        for name in [".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"] {
            if let Ok(f) = fs::OpenOptions::new().read(true).write(true).open(dir.join(name)) {
                if let Err(fs::TryLockError::WouldBlock) = f.try_lock() {
                    return Some("いまビルド中です（cargo が使っています）。ビルドが終わってからもう一度押してください".into());
                }
            }
        }
    }
    None
}

/// dir の中の exe が動いているか（覚えない・黙って飛ばすとき用）
fn is_running_under(dir: &Path) -> bool {
    procs::list().iter().any(|p| p.path.as_deref().is_some_and(|x| under(x, dir)))
}

/// dir の中の exe が動いていれば、その理由
fn running_under(dir: &Path) -> Option<String> {
    let all = procs::list();
    let hit: Vec<&procs::Proc> = all.iter().filter(|p| p.path.as_deref().is_some_and(|x| under(x, dir))).collect();
    procs::remember(&hit);
    let mut running: Vec<String> = hit.iter().map(|p| p.name.clone()).collect();
    running.ssort();
    running.dedup();
    (!running.is_empty()).then(|| {
        format!("この中のプログラムが動いています（{}）。閉じてからもう一度押してください", running.join("、"))
    })
}

/// target/debug、target/release、target/<機種>/debug など
fn lock_dirs(target: &Path) -> Vec<PathBuf> {
    let mut out = vec![target.to_path_buf()];
    if let Ok(rd) = fs::read_dir(target) {
        for e in rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
            out.push(e.path());
            if let Ok(rd2) = fs::read_dir(e.path()) {
                out.extend(rd2.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()));
            }
        }
    }
    out
}

fn run_clean(app: &AppHandle, dirs: Vec<PathBuf>, drive_of: &Path) -> CleanResult {
    let before = fsops::free_space(drive_of);
    let prog = fsops::Progress::default();
    let done = AtomicBool::new(false);
    std::thread::scope(|sc| {
        sc.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                let _ = app.emit("clean-progress", prog.freed.load(Ordering::Relaxed));
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        for d in &dirs {
            if d.is_file() {
                fsops::remove_file_counted(d, &prog);
            } else {
                fsops::remove_tree(d, &prog);
            }
        }
        done.store(true, Ordering::Relaxed);
    });
    let after = fsops::free_space(drive_of);
    let first_error = prog.first_error.lock().unwrap().clone();
    CleanResult {
        freed: prog.freed.load(Ordering::Relaxed),
        disk_freed: before.zip(after).map(|(b, a)| a as i64 - b as i64),
        failed: prog.failed.load(Ordering::Relaxed),
        first_error,
    }
}

fn run_clean_old(app: &AppHandle, dirs: Vec<PathBuf>, cutoff_ms: i64, drive_of: &Path) -> CleanResult {
    let before = fsops::free_space(drive_of);
    let prog = fsops::Progress::default();
    let done = AtomicBool::new(false);
    std::thread::scope(|sc| {
        sc.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                let _ = app.emit("clean-progress", prog.freed.load(Ordering::Relaxed));
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        for d in &dirs {
            fsops::remove_old_files(d, cutoff_ms, &prog);
        }
        done.store(true, Ordering::Relaxed);
    });
    let after = fsops::free_space(drive_of);
    let first_error = prog.first_error.lock().unwrap().clone();
    CleanResult {
        freed: prog.freed.load(Ordering::Relaxed),
        disk_freed: before.zip(after).map(|(b, a)| a as i64 - b as i64),
        failed: prog.failed.load(Ordering::Relaxed),
        first_error,
    }
}

/// 空いた量（ドライブで測れた量を優先。ほかの書き込みで減ったときはファイルの合計）
fn freed_of(r: &CleanResult) -> u64 {
    match r.disk_freed {
        Some(d) if d > 0 => d as u64,
        _ => r.freed,
    }
}

#[derive(Serialize)]
struct CleanReply {
    result: CleanResult,
    /// 消した後の様子（target ごと消したときは None）
    info: Option<scan::TargetInfo>,
}

/// mode: "incremental"（途中の記録だけ）/ "part"（debug・release など1つ）/ "all"（target ごと）
#[tauri::command]
async fn clean_target(
    app: AppHandle,
    shared: State<'_, Shared>,
    path: String,
    mode: String,
    part: Option<String>,
    label: Option<String>,
) -> Result<CleanReply, String> {
    let target = PathBuf::from(&path);
    if !shared.found.lock().unwrap().contains(&key(&target)) || !scan::is_cargo_target(&target) {
        return Err("この場所は「探す」で見つけた Rust の作業フォルダではないので消しません".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(why) = busy_reason(&target) {
            return Err(why);
        }
        if mode == "old_14d" {
            let dirs = scan::old_cache_dirs(&target);
            let cutoff = scan::old_cutoff_ms();
            let count = dirs.len();
            let result = run_clean_old(&app, dirs, cutoff, &target);
            history::add(label.as_deref().unwrap_or("14日超の古いビルド記録"), freed_of(&result), count);
            let info = if target.is_dir() { Some(scan::inspect(&target)) } else { None };
            return Ok(CleanReply { result, info });
        }
        let dirs = match mode.as_str() {
            "incremental" => scan::incremental_dirs(&target),
            "cache_only" => scan::old_cache_dirs(&target),
            "part" => {
                let name = part.ok_or("どのフォルダか分かりません")?;
                let p = target.join(&name);
                // 名前に \ や .. を入れて target の外を指すのを防ぐ
                if p.parent() != Some(target.as_path()) || name.contains(['\\', '/']) || name.starts_with('.') || !p.is_dir() {
                    return Err(format!("「{name}」は消せる場所ではありません"));
                }
                vec![p]
            }
            "all" => vec![target.clone()],
            _ => return Err("消し方が分かりません".into()),
        };
        let count = dirs.len();
        let result = run_clean(&app, dirs, &target);
        history::add(label.as_deref().unwrap_or("Rust の作業フォルダ"), freed_of(&result), count);
        let info = if target.is_dir() { Some(scan::inspect(&target)) } else { None };
        Ok(CleanReply { result, info })
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------- 作業フォルダの中身（プロジェクト別・1件ずつ） ----------

#[tauri::command]
async fn target_contents(shared: State<'_, Shared>, path: String) -> Result<contents::Contents, String> {
    let target = PathBuf::from(&path);
    if !shared.found.lock().unwrap().contains(&key(&target)) || !scan::is_cargo_target(&target) {
        return Err("一覧で見つけた Rust の作業フォルダではありません。「測り直す」を押してください".into());
    }
    let gen = shared.contents_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let base = PathBuf::from(load_settings().projects_dir);
    let t = target.clone();
    let c = tauri::async_runtime::spawn_blocking(move || contents::list(&t, &base, gen)).await.map_err(|e| e.to_string())?;
    let mut all = shared.contents.lock().unwrap();
    // 後から測り始めた方を残す
    if all.get(&key(&target)).is_none_or(|(g, _)| *g < gen) {
        all.insert(key(&target), (gen, c.rows.clone()));
    }
    Ok(c)
}

/// 中身の一覧で選んだものだけ消す
#[tauri::command]
async fn clean_contents(
    app: AppHandle,
    shared: State<'_, Shared>,
    path: String,
    gen: u64,
    ids: Vec<usize>,
    label: String,
) -> Result<CleanResult, String> {
    let target = PathBuf::from(&path);
    if !scan::is_cargo_target(&target) {
        return Err("Rust の作業フォルダではないので消しません".into());
    }
    let paths: Vec<PathBuf> = {
        let all = shared.contents.lock().unwrap();
        let rows = match all.get(&key(&target)) {
            Some((g, rows)) if *g == gen => rows,
            _ => return Err("一覧が古くなっています。「測り直す」を押してください".into()),
        };
        let pick: HashSet<usize> = ids.into_iter().collect();
        rows.iter().filter(|r| r.deletable && pick.contains(&r.id)).flat_map(|r| r.paths.iter().cloned()).collect()
    };
    if paths.is_empty() {
        return Err("消すものが選ばれていません".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(why) = building(&target) {
            return Err(why);
        }
        // 選んだものの中で動いているプログラムだけを見る（ほかのプロジェクトが動いていても消せる）
        let procs = procs::list();
        let hit: Vec<&procs::Proc> = procs
            .iter()
            .filter(|p| p.path.as_deref().is_some_and(|x| under(x, &target) && paths.iter().any(|d| key(d) == key(x) || under(x, d))))
            .collect();
        if !hit.is_empty() {
            procs::remember(&hit);
            let names: Vec<String> = hit.iter().map(|p| p.name.clone()).collect();
            return Err(format!("選んだものの中のプログラムが動いています（{}）。閉じてからもう一度押してください", names.join("、")));
        }
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| under(p, &target) && p.exists()).collect();
        let count = paths.len();
        let parents: HashSet<PathBuf> = paths.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
        let result = run_clean(&app, paths, &target);
        // 部品の名前のフォルダが空になったら片づける（中身があれば何も起きない）
        for p in parents.iter().filter(|p| p.parent().and_then(|x| x.file_name()).is_some_and(|n| n == "build")) {
            let _ = fs::remove_dir(p);
        }
        history::add(&label, freed_of(&result), count);
        Ok(result)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_folder(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !p.is_dir() {
        return Err("フォルダが見つかりません".into());
    }
    std::process::Command::new("explorer.exe").arg(&p).spawn().map(|_| ()).map_err(|e| e.to_string())
}

// ---------- 全体のキャッシュ ----------

#[tauri::command]
async fn get_caches() -> Result<Vec<caches::CacheInfo>, String> {
    tauri::async_runtime::spawn_blocking(caches::list).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn clean_cache(app: AppHandle, key: String) -> Result<CleanResult, String> {
    let (def, dir) = caches::find(&key).ok_or("知らない置き場です")?;
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(why) = caches::busy_reason(def, &dir) {
            return Err(why);
        }
        let result = run_clean(&app, vec![dir.clone()], &dir);
        history::add(&format!("{} の {}", def.tool, def.title), freed_of(&result), 1);
        Ok(result)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------- 消した履歴 ----------

#[tauri::command]
fn get_history() -> history::History {
    history::read(100)
}

// ---------- 「見るだけ」のフォルダの中身 ----------

#[derive(Serialize)]
struct Entry {
    name: String,
    path: String,
    bytes: u64,
    is_dir: bool,
    newest: i64,
}

/// フォルダの直下を大きい順に（読むだけ）
fn entries_of(dir: &Path, limit: usize) -> Result<Vec<Entry>, String> {
    use rayon::prelude::*;
    let rd = fs::read_dir(dir).map_err(|e| e.to_string())?;
    let entries: Vec<_> = rd.flatten().collect();
    let mut out: Vec<Entry> = entries
        .par_iter()
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            if ft.is_symlink() {
                return None;
            }
            let p = e.path();
            let (bytes, newest) = if ft.is_dir() {
                let m = fsops::measure(&p);
                (m.bytes, m.newest)
            } else {
                let md = e.metadata().ok()?;
                (md.len(), fsops::mtime_ms(&md))
            };
            Some(Entry {
                name: e.file_name().to_string_lossy().into_owned(),
                path: p.display().to_string(),
                bytes,
                is_dir: ft.is_dir(),
                newest,
            })
        })
        .collect();
    out.ssort_by(|a, b| b.bytes.cmp(&a.bytes));
    out.truncate(limit);
    Ok(out)
}

/// 「見るだけ」のフォルダの中身。置き場の中だけ
#[tauri::command]
async fn top_entries(path: String) -> Result<Vec<Entry>, String> {
    let dir = PathBuf::from(&path);
    let base = PathBuf::from(load_settings().projects_dir);
    if !under(&dir, &base) || !dir.is_dir() {
        return Err("プロジェクトの置き場の中のフォルダではありません".into());
    }
    tauri::async_runtime::spawn_blocking(move || entries_of(&dir, 15)).await.map_err(|e| e.to_string())?
}

// ---------- 大きいフォルダを探す（ドライブ全体・読むだけ） ----------

#[derive(Serialize)]
struct DriveEntries {
    path: String,
    /// このフォルダ全体の大きさ
    bytes: u64,
    entries: Vec<Entry>,
    seconds: f64,
}

#[tauri::command]
async fn drive_entries(path: String) -> Result<DriveEntries, String> {
    let dir = PathBuf::from(&path);
    let on_fixed = fixed_drives().iter().any(|d| key(&dir).starts_with(&key(Path::new(d))));
    if !on_fixed || !dir.is_dir() {
        return Err("PC の中のフォルダではありません".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let started = Instant::now();
        let mut all = entries_of(&dir, usize::MAX)?;
        let bytes = all.iter().map(|e| e.bytes).sum();
        all.truncate(25);
        Ok(DriveEntries { path: dir.display().to_string(), bytes, entries: all, seconds: started.elapsed().as_secs_f64() })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// よく使う場所（ドライブ・ユーザーのフォルダ・ダウンロードなど）
#[derive(Serialize)]
struct Place {
    label: String,
    path: String,
}

#[tauri::command]
fn drive_places() -> Vec<Place> {
    let mut out: Vec<Place> = fixed_drives().into_iter().map(|d| Place { label: format!("{} ドライブ", d.trim_end_matches(['\\', ':'])), path: d }).collect();
    let env = |n: &str| std::env::var_os(n).map(PathBuf::from);
    if let Some(h) = env("USERPROFILE") {
        out.push(Place { label: "ユーザーのフォルダ".into(), path: h.display().to_string() });
        out.push(Place { label: "ダウンロード".into(), path: h.join("Downloads").display().to_string() });
    }
    if let Some(l) = env("LOCALAPPDATA") {
        out.push(Place { label: "アプリの置き場（Local）".into(), path: l.display().to_string() });
    }
    if let Some(r) = env("APPDATA") {
        out.push(Place { label: "アプリの置き場（Roaming）".into(), path: r.display().to_string() });
    }
    out.retain(|p| Path::new(&p.path).is_dir());
    out
}

/// Windows の設定画面・ディスク クリーンアップを開く（決まったものだけ）
#[tauri::command]
fn open_system(page: String) -> Result<(), String> {
    let (exe, arg) = match page.as_str() {
        "cleanmgr" => ("cleanmgr.exe", None),
        "storage" => ("explorer.exe", Some("ms-settings:storagesense")),
        "apps" => ("explorer.exe", Some("ms-settings:appsfeatures")),
        "recycle" => ("explorer.exe", Some("shell:RecycleBinFolder")),
        _ => return Err("知らない画面です".into()),
    };
    let mut c = std::process::Command::new(exe);
    if let Some(a) = arg {
        c.arg(a);
    }
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

// ---------- PC 全体のそうじ ----------

#[tauri::command]
async fn get_pc_items() -> Result<Vec<pcclean::PcItem>, String> {
    tauri::async_runtime::spawn_blocking(pcclean::list).await.map_err(|e| e.to_string())
}

fn total_free() -> Option<u64> {
    let v: Vec<u64> = fixed_drives().iter().filter_map(|d| fsops::free_space(Path::new(d))).collect();
    (!v.is_empty()).then(|| v.iter().sum())
}

#[tauri::command]
async fn clean_pc(app: AppHandle, key: String) -> Result<CleanResult, String> {
    let def = pcclean::find(&key).ok_or("知らない場所です")?;
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(why) = pcclean::busy_reason(def) {
            return Err(why);
        }
        // ごみ箱はドライブをまたぐので、すべてのドライブの空きで測る
        let before = total_free();
        let prog = fsops::Progress::default();
        if def.how == pcclean::How::RecycleBin {
            let (bytes, _) = pcclean::recycle_bin_size();
            pcclean::empty_recycle_bin()?;
            prog.freed.store(bytes, Ordering::Relaxed);
        } else {
            let done = AtomicBool::new(false);
            std::thread::scope(|sc| {
                sc.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        let _ = app.emit("clean-progress", prog.freed.load(Ordering::Relaxed));
                        std::thread::sleep(Duration::from_millis(250));
                    }
                });
                pcclean::clean(def, &prog);
                done.store(true, Ordering::Relaxed);
            });
        }
        let after = total_free();
        let first_error = prog.first_error.lock().unwrap().clone();
        let result = CleanResult {
            freed: prog.freed.load(Ordering::Relaxed),
            disk_freed: before.zip(after).map(|(b, a)| a as i64 - b as i64),
            failed: prog.failed.load(Ordering::Relaxed),
            first_error,
        };
        history::add(&format!("{} の {}", def.group, def.title), freed_of(&result), 1);
        Ok(result)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------- ドライブの空き ----------

#[derive(Serialize)]
struct DriveFree {
    drive: String,
    free: u64,
}

#[tauri::command]
fn drives_free() -> Vec<DriveFree> {
    fixed_drives()
        .into_iter()
        .filter_map(|d| fsops::free_space(Path::new(&d)).map(|free| DriveFree { drive: d, free }))
        .collect()
}

// ---------- 自分のファイルの見直し・同じファイル ----------

/// 見てよい場所（内蔵ドライブの中）
fn on_fixed_drive(dir: &Path) -> bool {
    fixed_drives().iter().any(|d| key(dir).starts_with(&key(Path::new(d))))
}

#[tauri::command]
async fn review_files(path: String) -> Result<userfiles::Review, String> {
    let dir = PathBuf::from(&path);
    if !on_fixed_drive(&dir) || !dir.is_dir() {
        return Err("PC の中のフォルダではありません".into());
    }
    tauri::async_runtime::spawn_blocking(move || userfiles::review(&dir)).await.map_err(|e| e.to_string())?
}

#[derive(Serialize, Clone)]
struct DupProgressMsg {
    seen: u64,
    hashed: u64,
    to_hash: u64,
}

#[tauri::command]
async fn find_duplicates(app: AppHandle, roots: Vec<String>, min_mb: u64) -> Result<userfiles::DupReply, String> {
    let roots: Vec<PathBuf> = roots.iter().map(PathBuf::from).filter(|p| on_fixed_drive(p) && p.is_dir()).collect();
    if roots.is_empty() {
        return Err("探す場所を選んでください".into());
    }
    let roots = outer_roots(&roots.iter().map(|p| p.display().to_string()).collect::<Vec<_>>());
    tauri::async_runtime::spawn_blocking(move || {
        let prog = userfiles::DupProgress { seen: AtomicU64::new(0), hashed: AtomicU64::new(0), to_hash: AtomicU64::new(0) };
        let done = AtomicBool::new(false);
        let mut reply = None;
        std::thread::scope(|sc| {
            sc.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let _ = app.emit(
                        "dup-progress",
                        DupProgressMsg {
                            seen: prog.seen.load(Ordering::Relaxed),
                            hashed: prog.hashed.load(Ordering::Relaxed),
                            to_hash: prog.to_hash.load(Ordering::Relaxed),
                        },
                    );
                    std::thread::sleep(Duration::from_millis(300));
                }
            });
            reply = Some(userfiles::duplicates(&roots, min_mb.max(1) * 1024 * 1024, &prog));
            done.store(true, Ordering::Relaxed);
        });
        Ok(reply.unwrap())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn trash_files(paths: Vec<String>, permanent: bool, label: String) -> Result<userfiles::TrashReply, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let r = userfiles::trash(&paths, permanent);
        if r.count > 0 {
            let freed = match r.disk_freed {
                Some(d) if d > 0 => d as u64,
                _ => r.bytes,
            };
            let what = if permanent { "消した" } else { "ごみ箱へ送った" };
            history::add(&format!("{label}（{what}）"), if permanent { freed } else { 0 }, r.count);
        }
        Ok(r)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------- 入っているアプリ ----------

#[tauri::command]
async fn list_apps() -> Result<Vec<apps::AppInfo>, String> {
    tauri::async_runtime::spawn_blocking(apps::list).await.map_err(|e| e.to_string())
}

#[tauri::command]
fn uninstall_app(id: String) -> Result<(), String> {
    apps::uninstall(&id)
}

// ---------- 消すのを止めたプロセス ----------

#[tauri::command]
fn get_blockers() -> Vec<procs::Blocker> {
    let list = procs::take_blockers();
    procs::mark_shown(&list);
    list
}

#[tauri::command]
async fn close_process(pid: u32, force: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || procs::close(pid, force)).await.map_err(|e| e.to_string())?
}

// ---------- 空きの移り変わり・知らせ・自動そうじ ----------

#[derive(Serialize)]
struct WatchState {
    settings: watch::WatchSettings,
    /// タスク スケジューラーに登録されているか
    check_registered: bool,
    auto_registered: bool,
    exe: String,
}

#[tauri::command]
async fn get_watch() -> Result<WatchState, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (c, a) = watch::registered();
        WatchState {
            settings: watch::load(),
            check_registered: c,
            auto_registered: a,
            exe: std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default(),
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_watch(settings: watch::WatchSettings) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        watch::save(&settings)?;
        watch::apply(&settings)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn free_log() -> Vec<watch::Sample> {
    watch::record(false);
    watch::read_log()
}

#[tauri::command]
fn test_toast() {
    watch::toast("Rust 容量そうじ", "知らせはこのように出ます");
}

// ---------- 作業フォルダを小さくする設定 ----------

const PROFILE_SNIPPET: &str = "# 作業フォルダ（target）を小さくする（Rust 容量そうじが足しました）\n# デバッグ情報を行番号だけにし、部品のデバッグ情報は持たない\n[profile.dev]\ndebug = \"line-tables-only\"\n\n[profile.dev.package.\"*\"]\ndebug = false\n";

#[tauri::command]
fn apply_profile_advice(cargo_toml: String) -> Result<(), String> {
    let p = PathBuf::from(&cargo_toml);
    let base = PathBuf::from(load_settings().projects_dir);
    if !under(&p, &base) || !p.file_name().is_some_and(|n| n == "Cargo.toml") {
        return Err("プロジェクトの置き場の中の Cargo.toml ではありません".into());
    }
    let txt = fs::read_to_string(&p).map_err(|e| e.to_string())?;
    let (has_section, _) = projects::profile_dev_state(&txt);
    if has_section {
        return Err("[profile.dev] がもうあります。手で debug の行を足してください".into());
    }
    let nl = if txt.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = txt.clone();
    if !out.ends_with('\n') {
        out.push_str(nl);
    }
    out.push_str(nl);
    out.push_str(&PROFILE_SNIPPET.replace('\n', nl));
    fs::write(&p, out).map_err(|e| e.to_string())
}

/// ファイルをエクスプローラーで選んだ状態にする
#[tauri::command]
fn reveal_file(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Err("見つかりません".into());
    }
    std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", p.display()))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// config.toml に target-dir を足した中身。もう決めてあれば None、自動で足せない書き方なら Err
fn with_target_dir(cur: &str, dir: &str) -> Result<Option<String>, String> {
    let code = |l: &str| l.split('#').next().unwrap_or("").trim().to_string();
    if cur.lines().any(|l| code(l).contains("target-dir")) {
        return Ok(None);
    }
    // build = { … } や build.jobs = 2 の書き方には、[build] を足すと壊れる
    if cur.lines().any(|l| code(l).strip_prefix("build").is_some_and(|r| r.trim_start().starts_with(['=', '.']))) {
        return Err("config.toml の書き方が特別なので、自動では足せません。build の設定に target-dir を自分で足してください".into());
    }
    let nl = if cur.contains("\r\n") { "\r\n" } else { "\n" };
    let line = format!("target-dir = \"{dir}\"{nl}");
    // [build] がもうあれば、その中に足す（同じ欄が2つあると cargo が読めない）
    let mut out = String::new();
    let mut added = false;
    for l in cur.split_inclusive('\n') {
        out.push_str(l);
        if !added && code(l).replace(' ', "") == "[build]" {
            if !l.ends_with('\n') {
                out.push_str(nl);
            }
            out.push_str(&line);
            added = true;
        }
    }
    if !added {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(nl);
        }
        if !out.is_empty() {
            out.push_str(nl);
        }
        out.push_str(&format!("[build]{nl}{line}"));
    }
    Ok(Some(out))
}

#[tauri::command]
fn setup_shared_target(dir: String) -> Result<String, String> {
    let base = PathBuf::from(&dir);
    if !base.is_dir() {
        return Err("フォルダが見つかりません".into());
    }
    let cargo_dir = base.join(".cargo");
    let cfg = cargo_dir.join("config.toml");
    let shared = base.join("_cargo-target");
    let shared_str = shared.display().to_string().replace('\\', "/");
    if cfg.is_file() {
        let cur = fs::read_to_string(&cfg).map_err(|e| e.to_string())?;
        let Some(out) = with_target_dir(&cur, &shared_str)? else {
            return Ok(format!("すでに共有 target が設定されています（{}）", cfg.display()));
        };
        fs::write(&cfg, out).map_err(|e| e.to_string())?;
        return Ok(format!("共有 target を追記しました（{}）", cfg.display()));
    }
    fs::create_dir_all(&cargo_dir).map_err(|e| e.to_string())?;
    fs::write(&cfg, format!("[build]\ntarget-dir = \"{shared_str}\"\n")).map_err(|e| e.to_string())?;
    Ok(format!("共有 target を設定しました（{} → {}）", cfg.display(), shared_str))
}

/// 全プロジェクトの「安全」を消す（自動そうじ用・画面なし）
fn clean_projects_safe() -> (u64, usize) {
    let dir = PathBuf::from(load_settings().projects_dir);
    let Ok(reply) = projects::list(&dir) else { return (0, 0) };
    let prog = fsops::Progress::default();
    let mut count = 0;
    for it in reply.projects.iter().flat_map(|p| &p.items).filter(|i| i.deletable && i.level == kinds::Level::Safe) {
        for path in &it.paths {
            let p = PathBuf::from(path);
            if kinds::classify(&p) != Some(it.kind) || item_busy_reason(&p, it.kind).is_some() {
                continue;
            }
            fsops::remove_tree(&p, &prog);
            count += 1;
        }
    }
    (prog.freed.load(Ordering::Relaxed), count)
}

#[tauri::command]
async fn consolidate_status() -> Result<consolidate::Status, String> {
    let dir = PathBuf::from(load_settings().projects_dir);
    tauri::async_runtime::spawn_blocking(move || consolidate::status(&dir)).await.map_err(|e| e.to_string())
}

#[tauri::command]
fn consolidate_apply() -> Result<(), String> {
    consolidate::apply(Path::new(&load_settings().projects_dir))
}

fn main() {
    // タスク スケジューラーから（画面を出さない）
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--check") {
        watch::run_check();
        return;
    }
    if args.iter().any(|a| a == "--auto") {
        watch::run_auto();
        return;
    }
    watch::record(false);
    let shared: Shared = Arc::new(App::default());
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(shared)
        .invoke_handler(tauri::generate_handler![
            get_settings,
            add_root,
            remove_root,
            reset_roots,
            pick_projects_dir,
            list_projects,
            consolidate_status,
            consolidate_apply,
            start_scan,
            cancel_scan,
            clean_target,
            target_contents,
            clean_contents,
            open_folder,
            get_caches,
            clean_cache,
            get_history,
            top_entries,
            clean_items,
            drives_free,
            drive_entries,
            drive_places,
            open_system,
            get_pc_items,
            clean_pc,
            review_files,
            find_duplicates,
            trash_files,
            list_apps,
            uninstall_app,
            get_blockers,
            close_process,
            get_watch,
            set_watch,
            free_log,
            test_toast,
            apply_profile_advice,
            reveal_file,
            setup_shared_target,
        ])
        .run(tauri::generate_context!())
        .expect("起動できませんでした");
}

#[cfg(test)]
mod tests {
    use super::with_target_dir;

    #[test]
    fn target_dir_goes_into_the_existing_build_section() {
        let add = |s: &str| with_target_dir(s, "D:/x/_cargo-target").unwrap();
        assert_eq!(add("").as_deref(), Some("[build]\ntarget-dir = \"D:/x/_cargo-target\"\n"));
        assert_eq!(
            add("[build] # 設定\r\njobs = 2\r\n\r\n[net]\r\n").as_deref(),
            Some("[build] # 設定\r\ntarget-dir = \"D:/x/_cargo-target\"\r\njobs = 2\r\n\r\n[net]\r\n")
        );
        assert_eq!(add("[build]").as_deref(), Some("[build]\ntarget-dir = \"D:/x/_cargo-target\"\n"));
        assert_eq!(add("[net]\nretry = 3").as_deref(), Some("[net]\nretry = 3\n\n[build]\ntarget-dir = \"D:/x/_cargo-target\"\n"));
        assert_eq!(add("[build]\ntarget-dir = \"y\"\n"), None);
        assert!(add("# target-dir はまだ\n").is_some());
        assert!(with_target_dir("build.jobs = 2\n", "x").is_err());
        assert!(with_target_dir("build = { jobs = 2 }\n", "x").is_err());
    }
}
