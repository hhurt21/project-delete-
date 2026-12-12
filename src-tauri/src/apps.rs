//! 入っているアプリの一覧（大きさ・入れた日・最後に使った日）とアンインストール
#[allow(unused_imports)]
use crate::ssort::SSort;
use crate::fsops::measure;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Serialize)]
pub struct AppInfo {
    id: String,
    name: String,
    publisher: String,
    version: String,
    location: String,
    bytes: u64,
    /// 入れた日（ミリ秒・不明は 0）
    installed: i64,
    /// 最後に使った日（エクスプローラーやスタートから起動した記録・不明は 0）
    last_used: i64,
    can_uninstall: bool,
    /// ほかのアプリと同じ場所に入っているとき、そのアプリの名前（大きさはそちらで数える）
    shared_with: Option<String>,
}

/// id → アンインストールのコマンド（一覧に出したものだけ動かす）
static UNINSTALL: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

#[cfg(windows)]
mod reg {
    use super::*;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};
    use winreg::RegKey;

    pub struct Raw {
        pub id: String,
        pub name: String,
        pub publisher: String,
        pub version: String,
        pub location: String,
        pub icon: String,
        pub estimated_kb: u64,
        pub install_date: String,
        pub uninstall: String,
    }

    pub fn uninstall_entries() -> Vec<Raw> {
        const UN: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall";
        const UN32: &str = "SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall";
        let roots = [
            ("HKLM", RegKey::predef(HKEY_LOCAL_MACHINE), UN),
            ("HKLM32", RegKey::predef(HKEY_LOCAL_MACHINE), UN32),
            ("HKCU", RegKey::predef(HKEY_CURRENT_USER), UN),
        ];
        let mut out = Vec::new();
        for (tag, hive, path) in roots {
            let Ok(k) = hive.open_subkey_with_flags(path, KEY_READ | KEY_WOW64_64KEY) else { continue };
            for sub in k.enum_keys().flatten() {
                let Ok(e) = k.open_subkey_with_flags(&sub, KEY_READ | KEY_WOW64_64KEY) else { continue };
                let s = |n: &str| e.get_value::<String, _>(n).unwrap_or_default();
                let d = |n: &str| e.get_value::<u32, _>(n).unwrap_or(0);
                let name = s("DisplayName");
                // 部品・更新プログラムは出さない
                if name.trim().is_empty() || d("SystemComponent") == 1 || !s("ParentKeyName").is_empty() {
                    continue;
                }
                let rt = s("ReleaseType").to_lowercase();
                if rt.contains("update") || rt.contains("hotfix") {
                    continue;
                }
                out.push(Raw {
                    id: format!("{tag}\\{sub}"),
                    name: name.trim().to_string(),
                    publisher: s("Publisher"),
                    version: s("DisplayVersion"),
                    location: s("InstallLocation").trim().trim_matches('"').to_string(),
                    icon: s("DisplayIcon"),
                    estimated_kb: d("EstimatedSize") as u64,
                    install_date: s("InstallDate"),
                    uninstall: s("UninstallString"),
                });
            }
        }
        out
    }

    fn rot13(s: &str) -> String {
        s.chars()
            .map(|c| match c {
                'a'..='z' => (((c as u8 - b'a') + 13) % 26 + b'a') as char,
                'A'..='Z' => (((c as u8 - b'A') + 13) % 26 + b'A') as char,
                _ => c,
            })
            .collect()
    }

    /// UserAssist（エクスプローラー・スタートから起動したプログラムの記録）: exe の場所（小文字）→ 最後に使った時刻
    pub fn user_assist() -> HashMap<String, i64> {
        let mut out = HashMap::new();
        let Ok(ua) = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\UserAssist")
        else {
            return out;
        };
        let env = |n: &str| std::env::var(n).unwrap_or_default();
        let folders = [
            ("{6D809377-6AF0-444B-8957-A3773F02200E}", env("ProgramW6432")),
            ("{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}", env("ProgramFiles(x86)")),
            ("{F38BF404-1D43-42F2-9305-67DE0B28FC23}", env("SystemRoot")),
            ("{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}", format!("{}\\System32", env("SystemRoot"))),
        ];
        for g in ua.enum_keys().flatten() {
            let Ok(count) = ua.open_subkey(format!("{g}\\Count")) else { continue };
            for (name, val) in count.enum_values().flatten() {
                let mut path = rot13(&name);
                for (guid, dir) in &folders {
                    if let Some(rest) = path.strip_prefix(guid) {
                        path = format!("{dir}{rest}");
                    }
                }
                if !path.to_lowercase().ends_with(".exe") || val.bytes.len() < 68 {
                    continue;
                }
                let ft = u64::from_le_bytes(val.bytes[60..68].try_into().unwrap());
                if ft == 0 {
                    continue;
                }
                // FILETIME（1601年から100ナノ秒）→ ミリ秒
                let ms = (ft / 10_000) as i64 - 11_644_473_600_000;
                let e = out.entry(path.to_lowercase()).or_insert(0);
                *e = (*e).max(ms);
            }
        }
        out
    }
}

/// "20251124" → ミリ秒
fn parse_date(s: &str) -> i64 {
    let s = s.trim();
    if s.len() != 8 || !s.chars().all(|c| c.is_ascii_digit()) {
        return 0;
    }
    let (y, m, d) = (s[0..4].parse::<i64>().unwrap(), s[4..6].parse::<i64>().unwrap(), s[6..8].parse::<i64>().unwrap());
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return 0;
    }
    // 1970-01-01 からの日数（グレゴリオ暦）
    let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) * 86_400_000
}

/// 測ってよい場所か（ドライブの直下や Program Files そのものは測らない）
fn measurable(dir: &Path) -> bool {
    let k = dir.display().to_string().to_lowercase();
    let k = k.trim_end_matches('\\');
    let deny = ["program files", "program files (x86)", "programdata", "users", "program files\\common files", "program files (x86)\\common files"];
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()).to_lowercase();
    // Windows のフォルダの中（System32 など）は、アプリの場所として測らない
    let in_windows = k == sysroot || k.starts_with(&format!("{sysroot}\\"));
    dir.is_dir() && k.len() > 3 && !in_windows && !deny.iter().any(|d| k.ends_with(&format!(":\\{d}")))
}

/// DisplayIcon（"C:\x\app.exe,0" など）から exe の場所
fn icon_exe(icon: &str) -> Option<PathBuf> {
    let s = icon.trim().trim_matches('"');
    let s = s.split(',').next()?.trim().trim_matches('"');
    s.to_lowercase().ends_with(".exe").then(|| PathBuf::from(s))
}

#[cfg(windows)]
pub fn list() -> Vec<AppInfo> {
    let raw = reg::uninstall_entries();
    let ua = reg::user_assist();
    let mut map = HashMap::new();
    let mut apps: Vec<AppInfo> = raw
        .into_par_iter()
        .map(|r| {
            let mut loc = PathBuf::from(&r.location);
            if !measurable(&loc) {
                // 場所が書かれていなければ、アイコンの exe のフォルダ
                if let Some(dir) = icon_exe(&r.icon).and_then(|e| e.parent().map(Path::to_path_buf)) {
                    loc = dir;
                }
            }
            let (bytes, location) = if measurable(&loc) {
                (measure(&loc).bytes, loc.display().to_string())
            } else {
                (r.estimated_kb * 1024, r.location.clone())
            };
            let lk = location.to_lowercase();
            let lk = lk.trim_end_matches('\\');
            let mut last_used = 0;
            if !lk.is_empty() && measurable(Path::new(lk)) {
                for (p, t) in &ua {
                    if p.starts_with(&format!("{lk}\\")) {
                        last_used = last_used.max(*t);
                    }
                }
            }
            if let Some(exe) = icon_exe(&r.icon) {
                if let Some(t) = ua.get(&exe.display().to_string().to_lowercase()) {
                    last_used = last_used.max(*t);
                }
            }
            AppInfo {
                can_uninstall: !r.uninstall.trim().is_empty(),
                id: r.id,
                name: r.name,
                publisher: r.publisher,
                version: r.version,
                location,
                bytes,
                installed: parse_date(&r.install_date),
                last_used,
                shared_with: None,
            }
            .with_cmd(r.uninstall)
        })
        .collect::<Vec<(AppInfo, String)>>()
        .into_iter()
        .map(|(a, cmd)| {
            map.insert(a.id.clone(), cmd);
            a
        })
        .collect();
    // 同じ名前が 64bit と 32bit の両方に出ることがあるので1つに
    apps.ssort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(b.bytes.cmp(&a.bytes)));
    apps.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name) && a.version == b.version);
    // 同じ場所に入っているもの（追加パックなど）は、名前の短い1つだけで数える
    apps.ssort_by(|a, b| a.name.chars().count().cmp(&b.name.chars().count()).then(a.name.cmp(&b.name)));
    let mut owner: HashMap<String, String> = HashMap::new();
    for a in apps.iter_mut() {
        let k = a.location.to_lowercase().trim_end_matches('\\').to_string();
        if k.is_empty() || !measurable(Path::new(&a.location)) {
            continue;
        }
        match owner.get(&k) {
            Some(first) => {
                a.shared_with = Some(first.clone());
                a.bytes = 0;
            }
            None => {
                owner.insert(k, a.name.clone());
            }
        }
    }
    apps.ssort_by(|a, b| b.bytes.cmp(&a.bytes));
    *UNINSTALL.lock().unwrap() = Some(map);
    apps
}

impl AppInfo {
    fn with_cmd(self, cmd: String) -> (AppInfo, String) {
        (self, cmd)
    }
}

#[cfg(not(windows))]
pub fn list() -> Vec<AppInfo> {
    Vec::new()
}

/// コマンドの文字を「exe」と「残り」に分ける
fn split_command(cmd: &str) -> Option<(String, String)> {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some((rest[..end].to_string(), rest[end + 1..].trim().to_string()));
    }
    let lower = cmd.to_lowercase();
    let end = lower.find(".exe").map(|i| i + 4).unwrap_or(cmd.len());
    Some((cmd[..end].to_string(), cmd[end..].trim().to_string()))
}

/// アプリ自身のアンインストーラーを起動する（中で確認が出る。管理者が要るものは Windows が尋ねる）
#[cfg(windows)]
pub fn uninstall(id: &str) -> Result<(), String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let cmd = UNINSTALL
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|m| m.get(id).cloned())
        .ok_or("一覧に出したアプリではありません。「測り直す」を押してください")?;
    let (exe, mut args) = split_command(&cmd).ok_or("アンインストールのコマンドが読めません")?;
    // msiexec の /I（入れる・直す）は /X（消す）に
    if exe.to_lowercase().ends_with("msiexec.exe") || exe.eq_ignore_ascii_case("msiexec") {
        args = args.replacen("/I", "/X", 1).replacen("/i", "/X", 1);
    }
    let (f, a) = (HSTRING::from(exe.as_str()), HSTRING::from(args.as_str()));
    let r = unsafe { ShellExecuteW(HWND::default(), &HSTRING::from("open"), &f, &a, PCWSTR::null(), SW_SHOWNORMAL) };
    if (r.0 as isize) <= 32 {
        return Err(format!("アンインストーラーを起動できませんでした（{exe}）"));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn uninstall(_id: &str) -> Result<(), String> {
    Err("Windows だけです".into())
}
