//! 置き場の中のプロジェクトのビルド先を1つにまとめる（<置き場>\.cargo\config.toml の target-dir）
use crate::{fsops, scan};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::Mutex;

#[derive(Serialize)]
pub struct OldTarget {
    pub path: String,
    pub bytes: u64,
}

#[derive(Serialize)]
pub struct Status {
    pub config_path: String,
    /// 今の設定（無ければ None）
    pub current: Option<String>,
    /// ボタンを押すとこの場所になる
    pub wanted: String,
    pub done: bool,
    /// 個別の設定で別の場所を指しているファイル
    pub overrides: Vec<String>,
    /// まとめる前の作業フォルダ（残っているもの）
    pub old_targets: Vec<OldTarget>,
    /// 環境変数 CARGO_TARGET_DIR（設定より優先される）
    pub env: Option<String>,
}

fn config_path(dir: &Path) -> PathBuf {
    dir.join(".cargo").join("config.toml")
}

fn wanted(dir: &Path) -> String {
    format!("{}/_cargo-target", dir.display().to_string().replace('\\', "/").trim_end_matches('/'))
}

/// [build] の target-dir の行番号と値
fn target_line(txt: &str) -> Option<(usize, String)> {
    let mut in_build = false;
    for (i, line) in txt.lines().enumerate() {
        let t = line.trim();
        if t.starts_with('[') {
            in_build = t == "[build]";
        } else if in_build {
            if let Some(v) = t.strip_prefix("target-dir").and_then(|r| r.trim_start().strip_prefix('=')) {
                return Some((i, v.trim().trim_matches(|c| c == '"' || c == '\'').to_string()));
            }
        }
    }
    None
}

fn same(a: &str, b: &str) -> bool {
    let n = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_lowercase();
    n(a) == n(b)
}

pub fn status(dir: &Path) -> Status {
    let current = fs::read_to_string(config_path(dir)).ok().and_then(|t| target_line(&t)).map(|x| x.1);
    let want = wanted(dir);

    let found = Mutex::new(Vec::new());
    let cancel = AtomicBool::new(false);
    let seen = AtomicU64::new(0);
    scan::walk(dir, &scan::Walk { cancel: &cancel, seen_dirs: &seen }, &|p: PathBuf| found.lock().unwrap().push(p));
    let mut old_targets: Vec<OldTarget> = found
        .into_inner()
        .unwrap()
        .into_iter()
        .filter(|p| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("_cargo")))
        .map(|p| OldTarget { bytes: fsops::measure(&p).bytes, path: p.display().to_string() })
        .collect();
    old_targets.sort_by(|a, b| b.bytes.cmp(&a.bytes));

    let mut overrides = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        for f in [".cargo/config.toml", "src-tauri/.cargo/config.toml"] {
            let p = e.path().join(f);
            if fs::read_to_string(&p).is_ok_and(|t| target_line(&t).is_some()) {
                overrides.push(p.display().to_string());
            }
        }
    }

    Status {
        config_path: config_path(dir).display().to_string(),
        done: current.as_deref().is_some_and(|c| same(c, &want)),
        current,
        wanted: want,
        overrides,
        old_targets,
        env: std::env::var("CARGO_TARGET_DIR").ok(),
    }
}

/// 置き場の設定だけを書く（各プロジェクトのファイルには触らない）
pub fn apply(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err("プロジェクトの置き場が見つかりません".into());
    }
    let path = config_path(dir);
    let txt = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{} を読めません: {e}", path.display())),
    };
    let line = format!("target-dir = \"{}\"", wanted(dir));
    let nl = if txt.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = txt.lines().map(str::to_string).collect();
    if let Some((i, _)) = target_line(&txt) {
        lines[i] = line;
    } else if let Some(i) = lines.iter().position(|l| l.trim() == "[build]") {
        lines.insert(i + 1, line);
    } else {
        lines.extend(["[build]".to_string(), line]);
    }
    fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    if !txt.is_empty() {
        fs::write(path.with_extension("toml.bak"), &txt).map_err(|e| e.to_string())?;
    }
    fs::write(&path, lines.join(nl) + nl).map_err(|e| format!("{} に書けません: {e}", path.display()))
}
