//! 消した履歴（%APPDATA%\rust-cleaner\history.jsonl に1行ずつ足す）
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone)]
pub struct Entry {
    /// ミリ秒
    pub time: i64,
    /// 何を消したか（例:「beast-tools の Rust の途中の記録」）
    pub label: String,
    pub freed: u64,
    /// 消した場所の数
    pub count: usize,
}

fn path() -> PathBuf {
    crate::data_dir().join("history.jsonl")
}

pub fn add(label: &str, freed: u64, count: usize) {
    if freed == 0 {
        return;
    }
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let e = Entry { time, label: label.to_string(), freed, count };
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{}", serde_json::to_string(&e).unwrap());
    }
}

#[derive(Serialize)]
pub struct History {
    /// 新しい順
    pub entries: Vec<Entry>,
    /// これまでに空けた合計
    pub total: u64,
    pub times: usize,
}

pub fn read(limit: usize) -> History {
    let all: Vec<Entry> = fs::read_to_string(path())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let total = all.iter().map(|e| e.freed).sum();
    let times = all.len();
    let entries = all.into_iter().rev().take(limit).collect();
    History { entries, total, times }
}
