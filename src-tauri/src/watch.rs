//! 空きの記録（移り変わり）・空きが少ないときの知らせ・決まった時刻の自動そうじ
//! 知らせと自動そうじは、タスク スケジューラーから「rust-cleaner.exe --check / --auto」で動く（画面は出さない）
use crate::fsops;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------- 設定 ----------

#[derive(Serialize, Deserialize, Clone)]
pub struct WatchSettings {
    /// 空きが少ないときに知らせる
    pub notify: bool,
    /// どのドライブでも、空きがこれ（GB）を切ったら知らせる
    pub threshold_gb: u64,
    /// 週1回の自動そうじ
    pub auto_clean: bool,
    /// 0=日曜 … 6=土曜
    pub day: u8,
    pub hour: u8,
    /// 自動そうじで消すもの
    pub auto_pc: bool,
    pub auto_projects: bool,
    pub auto_caches: bool,
}

impl Default for WatchSettings {
    fn default() -> Self {
        WatchSettings {
            notify: false,
            threshold_gb: 50,
            auto_clean: false,
            day: 0,
            hour: 12,
            auto_pc: true,
            auto_projects: false,
            auto_caches: false,
        }
    }
}

fn settings_path() -> PathBuf {
    crate::data_dir().join("watch.json")
}

pub fn load() -> WatchSettings {
    fs::read_to_string(settings_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save(s: &WatchSettings) -> Result<(), String> {
    fs::create_dir_all(crate::data_dir()).map_err(|e| e.to_string())?;
    fs::write(settings_path(), serde_json::to_string_pretty(s).unwrap()).map_err(|e| e.to_string())
}

// ---------- 空きの記録 ----------

#[derive(Serialize, Deserialize, Clone)]
pub struct DriveSample {
    pub drive: String,
    pub free: u64,
    pub total: u64,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Sample {
    pub time: i64,
    pub drives: Vec<DriveSample>,
}

fn log_path() -> PathBuf {
    crate::data_dir().join("free.jsonl")
}

pub fn read_log() -> Vec<Sample> {
    fs::read_to_string(log_path())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

pub fn now_sample() -> Sample {
    Sample {
        time: now_ms(),
        drives: crate::fixed_drives()
            .into_iter()
            .filter_map(|d| {
                let (free, total) = fsops::free_and_total(Path::new(&d))?;
                Some(DriveSample { drive: d, free, total })
            })
            .collect(),
    }
}

/// 今の空きを記録する。force でなければ、前の記録から30分たっていないときは書かない
pub fn record(force: bool) -> Sample {
    let s = now_sample();
    let last = read_log().last().map(|x| x.time).unwrap_or(0);
    if force || s.time - last >= 30 * 60_000 {
        let _ = fs::create_dir_all(crate::data_dir());
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(log_path()) {
            let _ = writeln!(f, "{}", serde_json::to_string(&s).unwrap());
        }
    }
    s
}

// ---------- 知らせ ----------

#[cfg(windows)]
pub fn toast(title: &str, text: &str) {
    use tauri_winrt_notification::Toast;
    let _ = Toast::new(Toast::POWERSHELL_APP_ID).title(title).text1(text).show();
}

#[cfg(not(windows))]
pub fn toast(_title: &str, _text: &str) {}

fn gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / 1024f64.powi(3))
}

/// 前に知らせた時刻（ドライブごと）。同じドライブは1日1回まで
fn notified_path() -> PathBuf {
    crate::data_dir().join("notified.json")
}

/// --check: 空きを記録し、少なければ知らせる
pub fn run_check() {
    let ws = load();
    let s = record(false);
    if !ws.notify {
        return;
    }
    let mut last: std::collections::HashMap<String, i64> =
        fs::read_to_string(notified_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let limit = ws.threshold_gb * 1024 * 1024 * 1024;
    for d in &s.drives {
        if d.free >= limit {
            continue;
        }
        if s.time - last.get(&d.drive).copied().unwrap_or(0) < 24 * 3_600_000 {
            continue;
        }
        toast(
            &format!("{} ドライブの空きが {} です", d.drive.trim_end_matches('\\'), gb(d.free)),
            &format!("決めた量（{} GB）を切りました。Rust 容量そうじで片づけられます", ws.threshold_gb),
        );
        last.insert(d.drive.clone(), s.time);
    }
    let _ = fs::write(notified_path(), serde_json::to_string(&last).unwrap());
}

/// --auto: 決めた「安全」なものを消して、知らせる
pub fn run_auto() {
    let ws = load();
    // 設定で切ってあれば何もしない（古いタスクが残っていたときの守り）
    if !ws.auto_clean {
        return;
    }
    let before: u64 = now_sample().drives.iter().map(|d| d.free).sum();
    let mut done: Vec<String> = Vec::new();
    if ws.auto_pc {
        for def in crate::pcclean::safe_defs() {
            if crate::pcclean::busy_reason(def).is_some() {
                continue;
            }
            let prog = fsops::Progress::default();
            crate::pcclean::clean(def, &prog);
            let freed = prog.freed.load(std::sync::atomic::Ordering::Relaxed);
            if freed > 0 {
                crate::history::add(&format!("自動そうじ：{} の {}", def.group, def.title), freed, 1);
                done.push(def.title.to_string());
            }
        }
    }
    if ws.auto_caches {
        for (def, dir) in crate::caches::safe_defs() {
            if !dir.is_dir() || crate::caches::busy_reason(def, &dir).is_some() {
                continue;
            }
            let prog = fsops::Progress::default();
            fsops::remove_tree(&dir, &prog);
            let freed = prog.freed.load(std::sync::atomic::Ordering::Relaxed);
            if freed > 0 {
                crate::history::add(&format!("自動そうじ：{} の {}", def.tool, def.title), freed, 1);
                done.push(def.title.to_string());
            }
        }
    }
    if ws.auto_projects {
        let (freed, count) = crate::clean_projects_safe();
        if freed > 0 {
            crate::history::add("自動そうじ：全プロジェクトの「安全」", freed, count);
            done.push("プロジェクトの「安全」".into());
        }
    }
    let after = record(true).drives.iter().map(|d| d.free).sum::<u64>();
    let freed = after.saturating_sub(before);
    if !done.is_empty() {
        toast(&format!("自動そうじで {} 空けました", gb(freed)), &done.join("・"));
    }
}

// ---------- タスク スケジューラー ----------

const TASK_CHECK: &str = "RustCleaner\\FreeSpaceCheck";
const TASK_AUTO: &str = "RustCleaner\\WeeklyClean";

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn task_xml(trigger: &str, exe: &Path, arg: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Rust 容量そうじ</Description></RegistrationInfo>
  <Triggers>{trigger}</Triggers>
  <Principals><Principal id="Author"><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <ExecutionTimeLimit>PT1H</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{}</Command><Arguments>{arg}</Arguments></Exec></Actions>
</Task>"#,
        xml_escape(&exe.display().to_string())
    )
}

fn schtasks(args: &[&str]) -> Result<(), String> {
    let mut c = std::process::Command::new("schtasks");
    c.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let out = c.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("タスク スケジューラーに登録できませんでした（{}）", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn register(name: &str, xml: &str) -> Result<(), String> {
    let p = std::env::temp_dir().join(format!("rust-cleaner-task-{}.xml", std::process::id()));
    // schtasks の XML は UTF-16（BOM つき）
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(xml.encode_utf16().flat_map(|u| u.to_le_bytes()));
    fs::write(&p, bytes).map_err(|e| e.to_string())?;
    let r = schtasks(&["/Create", "/F", "/TN", name, "/XML", &p.display().to_string()]);
    let _ = fs::remove_file(&p);
    r
}

fn unregister(name: &str) {
    let _ = schtasks(&["/Delete", "/F", "/TN", name]);
}

/// 設定に合わせてタスクを登録・削除する
pub fn apply(ws: &WatchSettings) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // 始まりは未来にする（過去にすると、登録した直後に「逃した分」として動いてしまう）
    let start = local_time_after_ms(5 * 60_000, None);
    if ws.notify {
        let trig = format!(
            "<TimeTrigger><StartBoundary>{start}</StartBoundary><Enabled>true</Enabled><Repetition><Interval>PT1H</Interval><StopAtDurationEnd>false</StopAtDurationEnd></Repetition></TimeTrigger><LogonTrigger><Enabled>true</Enabled></LogonTrigger>"
        );
        register(TASK_CHECK, &task_xml(&trig, &exe, "--check"))?;
    } else {
        unregister(TASK_CHECK);
    }
    if ws.auto_clean {
        let days = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        let day = days[(ws.day as usize).min(6)];
        let trig = format!(
            "<CalendarTrigger><StartBoundary>{}</StartBoundary><Enabled>true</Enabled><ScheduleByWeek><DaysOfWeek><{day} /></DaysOfWeek><WeeksInterval>1</WeeksInterval></ScheduleByWeek></CalendarTrigger>",
            local_time_after_ms(86_400_000, Some(ws.hour.min(23)))
        );
        register(TASK_AUTO, &task_xml(&trig, &exe, "--auto"))?;
    } else {
        unregister(TASK_AUTO);
    }
    Ok(())
}

/// タスクが登録されているか（画面に出す）
pub fn registered() -> (bool, bool) {
    let q = |n: &str| schtasks(&["/Query", "/TN", n]).is_ok();
    (q(TASK_CHECK), q(TASK_AUTO))
}

/// 今から ms 後の、この PC の時刻（"2026-12-11T12:00:00"）。hour を渡すと、その日の hour 時ちょうど
#[cfg(windows)]
fn local_time_after_ms(ms: u64, hour: Option<u8>) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::SystemInformation::GetLocalTime;
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime};
    unsafe {
        let now = GetLocalTime();
        let mut ft = FILETIME::default();
        let _ = SystemTimeToFileTime(&now, &mut ft);
        let v = ((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64) + ms * 10_000;
        let ft2 = FILETIME { dwLowDateTime: v as u32, dwHighDateTime: (v >> 32) as u32 };
        let mut t = SYSTEMTIME::default();
        let _ = FileTimeToSystemTime(&ft2, &mut t);
        let (h, m, sec) = match hour {
            Some(h) => (h as u16, 0, 0),
            None => (t.wHour, t.wMinute, t.wSecond),
        };
        format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, h, m, sec)
    }
}

#[cfg(not(windows))]
fn local_time_after_ms(_ms: u64, _hour: Option<u8>) -> String {
    "2030-01-01T00:00:00".into()
}
