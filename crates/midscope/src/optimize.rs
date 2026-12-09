//! The optimizer. Two parts, both undoable and neither touching the game:
//!
//! - **Match mode** (automatic, no admin): while VALORANT runs, hold a 0.5 ms
//!   system timer and switch to a full-power plan (no core parking, no
//!   downclocking, USB/PCIe power saving off). Back to your plan on exit.
//! - **Boost** (one click, asks for admin once): a short list of Windows
//!   settings. Every old value is saved first; Undo puts each one back.
//!
//! Left out on purpose: "disable fullscreen optimizations" (it would put the
//! game in exclusive fullscreen, where no overlay can show), TCP tweaks
//! (VALORANT is UDP), and anything that opens the game process.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ureq::serde_json::{json, Value};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, ProcessPowerThrottling, QueryFullProcessImageNameW, SetPriorityClass,
    SetProcessInformation, TerminateProcess, IDLE_PRIORITY_CLASS, PROCESS_NAME_WIN32, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_INFORMATION, PROCESS_TERMINATE,
};
use windows::Win32::Foundation::{BOOL, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use midscope_core::config::data_dir;

use crate::{tray, Shared};

const GAME_EXE: &str = "VALORANT-Win64-Shipping.exe";

// ───────────────────────────── registry ─────────────────────────────

#[derive(Clone, PartialEq)]
enum Val {
    Missing,
    Dword(u32),
    Str(String),
}

fn root(admin: bool) -> HKEY {
    if admin { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER }
}

fn read(admin: bool, path: &str, name: &str) -> Val {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root(admin), &HSTRING::from(path), 0, KEY_QUERY_VALUE, &mut key) != ERROR_SUCCESS {
            return Val::Missing;
        }
        let mut kind = REG_VALUE_TYPE(0);
        let mut buf = [0u8; 1024];
        let mut len = buf.len() as u32;
        let got = RegQueryValueExW(key, &HSTRING::from(name), None, Some(&mut kind), Some(buf.as_mut_ptr()), Some(&mut len));
        let _ = RegCloseKey(key);
        if got != ERROR_SUCCESS {
            return Val::Missing;
        }
        if kind == REG_DWORD && len >= 4 {
            Val::Dword(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]))
        } else if kind == REG_SZ {
            let wide: Vec<u16> = buf[..len as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
            Val::Str(String::from_utf16_lossy(&wide))
        } else {
            Val::Missing
        }
    }
}

fn write(admin: bool, path: &str, name: &str, v: &Val) -> bool {
    unsafe {
        let mut key = HKEY::default();
        let opened = RegCreateKeyExW(root(admin), &HSTRING::from(path), 0, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None);
        if opened != ERROR_SUCCESS {
            return false;
        }
        let name = HSTRING::from(name);
        let done = match v {
            Val::Missing => RegDeleteValueW(key, &name),
            Val::Dword(d) => RegSetValueExW(key, &name, 0, REG_DWORD, Some(&d.to_le_bytes())),
            Val::Str(s) => {
                let bytes: Vec<u8> = s.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect();
                RegSetValueExW(key, &name, 0, REG_SZ, Some(&bytes))
            }
        };
        let _ = RegCloseKey(key);
        done == ERROR_SUCCESS || *v == Val::Missing
    }
}

// ─────────────────────────────── boost ───────────────────────────────

const MM: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile";
const ACCESS: &str = r"Control Panel\Accessibility";

/// (needs admin, key, value, what to set)
fn tweaks() -> Vec<(bool, String, &'static str, Val)> {
    let d = Val::Dword;
    let s = |v: &str| Val::Str(v.to_owned());
    vec![
        // Background recording off, Game Mode on.
        (false, r"System\GameConfigStore".into(), "GameDVR_Enabled", d(0)),
        (false, r"Software\Microsoft\Windows\CurrentVersion\GameDVR".into(), "AppCaptureEnabled", d(0)),
        (false, r"Software\Microsoft\GameBar".into(), "AutoGameModeEnabled", d(1)),
        (false, r"Software\Microsoft\GameBar".into(), "AllowAutoGameMode", d(1)),
        // Shift x5 no longer pops Sticky Keys mid-round.
        (false, format!(r"{ACCESS}\StickyKeys"), "Flags", s("506")),
        (false, format!(r"{ACCESS}\Keyboard Response"), "Flags", s("122")),
        (false, format!(r"{ACCESS}\ToggleKeys"), "Flags", s("58")),
        // Games first in line for CPU and GPU time; less held back for background work.
        (true, MM.into(), "SystemResponsiveness", d(10)),
        (true, MM.into(), "NetworkThrottlingIndex", d(0xFFFF_FFFF)),
        (true, format!(r"{MM}\Tasks\Games"), "GPU Priority", d(8)),
        (true, format!(r"{MM}\Tasks\Games"), "Priority", d(6)),
        (true, format!(r"{MM}\Tasks\Games"), "Scheduling Category", s("High")),
        (true, format!(r"{MM}\Tasks\Games"), "SFIO Priority", s("High")),
        // Windows 11: lets the match-mode timer apply to the whole system.
        (true, r"SYSTEM\CurrentControlSet\Control\Session Manager\kernel".into(), "GlobalTimerResolutionRequests", d(1)),
        // Windows starts the game at high priority itself (no process handle needed).
        (true, format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\{GAME_EXE}\PerfOptions"), "CpuPriorityClass", d(3)),
    ]
}

fn state_file(admin: bool) -> PathBuf {
    data_dir().join(if admin { "boost-admin.json" } else { "boost-user.json" })
}

fn val_json(v: &Val) -> Value {
    match v {
        Val::Missing => Value::Null,
        Val::Dword(d) => json!(d),
        Val::Str(s) => json!(s),
    }
}

/// Applies one half of the list, saving each old value before changing it.
fn apply(admin: bool, file: &PathBuf) {
    // Keep what's already saved: a second Boost must not record our own values as "old".
    let mut saved: Vec<Value> = std::fs::read_to_string(file).ok().and_then(|t| ureq::serde_json::from_str(&t).ok()).unwrap_or_default();
    for (needs_admin, path, name, want) in tweaks() {
        if needs_admin != admin {
            continue;
        }
        let old = read(admin, &path, name);
        if old == want {
            continue;
        }
        let known = saved.iter().any(|e| e["path"] == path.as_str() && e["name"] == name);
        if write(admin, &path, name, &want) && !known {
            saved.push(json!({ "path": path, "name": name, "old": val_json(&old) }));
        }
    }
    let _ = std::fs::write(file, Value::Array(saved).to_string());
}

/// Puts every saved value back (newest first) and forgets them.
fn undo(admin: bool, file: &PathBuf) {
    let Some(saved) = std::fs::read_to_string(file).ok().and_then(|t| ureq::serde_json::from_str::<Vec<Value>>(&t).ok()) else { return };
    for e in saved.iter().rev() {
        let (Some(path), Some(name)) = (e["path"].as_str(), e["name"].as_str()) else { continue };
        let old = match &e["old"] {
            Value::Number(n) => Val::Dword(n.as_u64().unwrap_or(0) as u32),
            Value::String(s) => Val::Str(s.clone()),
            _ => Val::Missing,
        };
        write(admin, path, name, &old);
    }
    let _ = std::fs::remove_file(file);
}

/// Runs this exe again as administrator for the machine-wide half.
fn elevated(arg: &str) {
    let Ok(exe) = std::env::current_exe() else { return };
    let params = format!("{arg} \"{}\"", state_file(true).display());
    unsafe {
        ShellExecuteW(HWND::default(), w!("runas"), &HSTRING::from(exe.as_os_str()), &HSTRING::from(params), PCWSTR::null(), SW_HIDE);
    }
}

/// `--boost-admin <file>` / `--unboost-admin <file>`: the elevated helper.
pub fn helper(args: &[String]) -> bool {
    let file = args.get(2).map(PathBuf::from);
    match (args.get(1).map(String::as_str), file) {
        // From the uninstaller: everything back the way it was.
        (Some("--unboost"), _) => {
            leave();
            unboost();
        }
        (Some("--boost-admin"), Some(f)) => apply(true, &f),
        (Some("--unboost-admin"), Some(f)) => undo(true, &f),
        _ => return false,
    }
    true
}

/// Present once the user has pressed Undo: boost then stays off until asked for.
fn off_file() -> PathBuf {
    data_dir().join("boost-off")
}

pub fn boost() {
    let _ = std::fs::remove_file(off_file());
    apply(false, &state_file(false));
    elevated("--boost-admin");
    tray::log("optimizer: boost applied");
}

pub fn unboost() {
    let _ = std::fs::write(off_file(), "");
    undo(false, &state_file(false));
    if state_file(true).exists() {
        elevated("--unboost-admin");
    }
    // Our power plan goes too.
    if let Ok(guid) = std::fs::read_to_string(plan_file()) {
        let _ = powercfg(&["/delete", guid.trim()]);
        let _ = std::fs::remove_file(plan_file());
    }
    tray::log("optimizer: boost undone");
}

/// One line for the settings page.
pub fn status() -> String {
    static CACHE: Mutex<Option<(Instant, String)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap();
    if let Some((t, s)) = c.as_ref() {
        if t.elapsed() < Duration::from_millis(700) {
            return s.clone();
        }
    }
    let count = |admin: bool| {
        std::fs::read_to_string(state_file(admin)).ok().and_then(|t| ureq::serde_json::from_str::<Vec<Value>>(&t).ok()).map(|v| v.len())
    };
    let s = match (count(false), count(true)) {
        (None, None) => "not applied yet. every old value is saved first, so undo puts it all back.".to_owned(),
        (u, Some(a)) => format!("on. {} settings changed and saved. undo puts every one back.", u.unwrap_or(0) + a),
        (Some(u), None) => format!("half on: {u} settings changed. the rest needs the admin prompt: press boost again and say yes."),
    };
    let live = if IN_MATCH.load(Ordering::Relaxed) { "  ·  match mode is live." } else { "" };
    let s = format!("{s}{live}");
    *c = Some((Instant::now(), s.clone()));
    s
}

// ───────────────────────────── match mode ─────────────────────────────

static IN_MATCH: AtomicBool = AtomicBool::new(false);

#[link(name = "ntdll")]
extern "system" {
    fn NtSetTimerResolution(desired: u32, set: u8, current: *mut u32) -> i32;
}

/// 0.5 ms in 100 ns units.
const TIMER: u32 = 5_000;

fn hold_timer(on: bool) {
    unsafe {
        if on {
            // Windows 11 drops timer requests from windows it thinks are hidden.
            let state = PROCESS_POWER_THROTTLING_STATE { Version: 1, ControlMask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, StateMask: 0 };
            let _ = SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(), std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32);
        }
        let mut cur = 0u32;
        NtSetTimerResolution(TIMER, on as u8, &mut cur);
    }
}

fn game_running() -> bool {
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case(GAME_EXE) {
                found = true;
                break;
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

fn powercfg(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("powercfg").args(args).creation_flags(0x0800_0000).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The first GUID in a line of powercfg output.
fn guid_in(text: &str) -> Option<String> {
    text.split(|c: char| !(c.is_ascii_hexdigit() || c == '-')).find(|t| t.len() == 36 && t.matches('-').count() == 4).map(str::to_owned)
}

fn plan_file() -> PathBuf {
    data_dir().join("power-plan.txt")
}

fn prior_file() -> PathBuf {
    data_dir().join("power-prior.txt")
}

/// Our plan: a copy of High performance (or Balanced) that never parks cores,
/// never downclocks, and keeps USB and PCIe links awake. Made once.
fn ensure_plan() -> Option<String> {
    if let Ok(g) = std::fs::read_to_string(plan_file()) {
        if powercfg(&["/query", g.trim()]).is_some() {
            return Some(g.trim().to_owned());
        }
    }
    let made = powercfg(&["/duplicatescheme", "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c"]).or_else(|| powercfg(&["/duplicatescheme", "381b4222-f694-41f0-9685-ff5bb260df2e"]))?;
    let guid = guid_in(&made)?;
    let _ = powercfg(&["/changename", &guid, "midscope match mode", "full power while VALORANT runs. made by midscope."]);
    for (sub, setting, value) in [
        ("SUB_PROCESSOR", "CPMINCORES", "100"),
        ("SUB_PROCESSOR", "PROCTHROTTLEMIN", "100"),
        ("SUB_PCIEXPRESS", "ASPM", "0"),
        ("2a737441-1930-4402-8d77-b2bebba308a3", "48e6b7a6-50f5-4782-a5d4-53bb8f07e226", "0"),
    ] {
        let _ = powercfg(&["/setacvalueindex", &guid, sub, setting, value]);
        let _ = powercfg(&["/setdcvalueindex", &guid, sub, setting, value]);
    }
    let _ = std::fs::write(plan_file(), &guid);
    Some(guid)
}

fn enter() {
    hold_timer(true);
    if let (Some(plan), Some(prior)) = (ensure_plan(), powercfg(&["/getactivescheme"]).and_then(|t| guid_in(&t))) {
        if prior != plan && powercfg(&["/setactive", &plan]).is_some() {
            // Written down so a crash can't leave the PC on the match plan.
            let _ = std::fs::write(prior_file(), &prior);
        }
    }
    IN_MATCH.store(true, Ordering::Relaxed);
    tray::log("optimizer: match mode on");
    if midscope_core::config::Config::load().close_hogs {
        quiet_down();
    }
}

/// Back to the user's own plan and timer. Safe to call any time.
pub fn leave() {
    if let Ok(prior) = std::fs::read_to_string(prior_file()) {
        let _ = powercfg(&["/setactive", prior.trim()]);
        let _ = std::fs::remove_file(prior_file());
    }
    reopen();
    if IN_MATCH.swap(false, Ordering::Relaxed) {
        hold_timer(false);
        tray::log("optimizer: match mode off");
    }
}

pub fn spawn(shared: Arc<Shared>) {
    let _ = std::thread::Builder::new().name("optimizer".into()).stack_size(256 * 1024).spawn(move || {
        // A plan left on by a crash last time goes back first.
        leave();
        // Boost is on from the first run (one admin prompt), unless it was undone.
        if !off_file().exists() && !state_file(false).exists() {
            boost();
        }
        loop {
            apply_pending();
            let want = shared.config().match_mode && game_running();
            match (want, IN_MATCH.load(Ordering::Relaxed)) {
                (true, false) => enter(),
                (false, true) => leave(),
                _ => {}
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    });
}

// ───────────────────────── background hog closer ─────────────────────────
//
// At match start: apps that only run in the background (cloud sync, launchers,
// chat clients, updaters) are closed, then reopened when the match ends.
// Browsers and anything else are never closed: they just get idle priority and
// Windows' efficiency mode while the game runs. Riot, your voice chat,
// recorders and Windows itself are never touched.

/// Closed at match start and reopened after.
const CLOSE: &[&str] = &[
    "onedrive.exe", "dropbox.exe", "googledrivefs.exe", "epicgameslauncher.exe", "battle.net.exe", "ubisoftconnect.exe",
    "upc.exe", "eadesktop.exe", "origin.exe", "galaxyclient.exe", "teams.exe", "ms-teams.exe", "skype.exe", "ccxprocess.exe",
    "creative cloud.exe", "adobedesktopservice.exe", "icloudservices.exe", "phoneexperiencehost.exe", "widgets.exe",
    "razer synapse 3.exe", "lghub.exe",
];

/// Slowed (idle priority + efficiency mode), never closed.
const SLOW: &[&str] = &["chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "steam.exe", "steamwebhelper.exe", "spotify.exe"];

fn closed_file() -> PathBuf {
    data_dir().join("closed-apps.txt")
}

struct Proc {
    pid: u32,
    name: String,
}

fn processes() -> Vec<Proc> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            out.push(Proc { pid: e.th32ProcessID, name: String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase() });
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn image_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let got = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        got.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Politely asks every window of these processes to close.
fn ask_to_close(pids: &[u32]) {
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        let pids = &*(lp.0 as *const Vec<u32>);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pids.contains(&pid) {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        BOOL(1)
    }
    let list = pids.to_vec();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&list as *const Vec<u32> as isize));
    }
}

fn kill(pid: u32) {
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(h, 0);
            let _ = CloseHandle(h);
        }
    }
}

fn slow(pid: u32) {
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SET_INFORMATION, false, pid) {
            let _ = SetPriorityClass(h, IDLE_PRIORITY_CLASS);
            let state = PROCESS_POWER_THROTTLING_STATE { Version: 1, ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED, StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED };
            let _ = SetProcessInformation(h, ProcessPowerThrottling, (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(), std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32);
            let _ = CloseHandle(h);
        }
    }
}

/// Closes the background apps and slows the heavy ones. What was closed is
/// written down so it can be reopened, even after a crash.
fn quiet_down() {
    let me = unsafe { GetCurrentProcessId() };
    let all = processes();
    let mut reopen: Vec<String> = Vec::new();
    let mut closing: Vec<u32> = Vec::new();
    for p in all.iter().filter(|p| p.pid != me) {
        if CLOSE.contains(&p.name.as_str()) {
            if let Some(path) = image_path(p.pid) {
                if !reopen.contains(&path) {
                    reopen.push(path);
                }
                closing.push(p.pid);
            }
        } else if SLOW.contains(&p.name.as_str()) {
            slow(p.pid);
        }
    }
    if closing.is_empty() {
        return;
    }
    let _ = std::fs::write(closed_file(), reopen.join("\n"));
    ask_to_close(&closing);
    // Whatever ignored the polite ask (tray apps with no window) is ended after a moment.
    std::thread::sleep(Duration::from_secs(3));
    let still: Vec<u32> = processes().into_iter().filter(|p| closing.contains(&p.pid)).map(|p| p.pid).collect();
    for pid in &still {
        kill(*pid);
    }
    tray::log(&format!("optimizer: closed {} background apps", reopen.len()));
}

/// Opens again what was closed.
fn reopen() {
    let Ok(list) = std::fs::read_to_string(closed_file()) else { return };
    let _ = std::fs::remove_file(closed_file());
    for path in list.lines().filter(|l| !l.is_empty()) {
        let _ = std::process::Command::new(path).creation_flags(0x0000_0008).spawn(); // detached
    }
}

// ───────────────────────── valorant settings preset ─────────────────────────
//
// Edits the game's own settings file, only while the game is closed (it
// rewrites the file when it exits). Only settings already in your file are
// changed, the original is kept as a backup, and Undo puts it back.

fn config_dirs() -> Vec<PathBuf> {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else { return Vec::new() };
    let root = PathBuf::from(base).join("VALORANT").join("Saved").join("Config");
    std::fs::read_dir(root)
        .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.join("WindowsClient").join("GameUserSettings.ini").exists()).collect())
        .unwrap_or_default()
}

/// (setting name ends with, value). Matched case-insensitively against the
/// keys that are actually in the file.
const PRESET: &[(&str, &str)] = &[
    ("bUseVSync", "False"),
    ("bUseDynamicResolution", "False"),
    ("MaterialQuality", "0"),
    ("DetailQuality", "0"),
    ("UIQuality", "0"),
    ("ShadowQuality", "0"),
    ("FoliageQuality", "0"),
    ("PostProcessQuality", "0"),
];

fn preset_file() -> PathBuf {
    data_dir().join("settings-pending")
}

/// Rewrites one settings file. Returns how many lines changed.
fn tune(path: &PathBuf) -> usize {
    let Ok(text) = std::fs::read_to_string(path) else { return 0 };
    let backup = path.with_extension("ini.midscope-backup");
    let mut changed = 0;
    let out: Vec<String> = text
        .lines()
        .map(|line| {
            if let Some((k, v)) = line.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                for (name, want) in PRESET {
                    if key == name.to_ascii_lowercase() || key.ends_with(&format!(".{}", name.to_ascii_lowercase())) {
                        let same = v.trim().parse::<f64>().ok().zip(want.parse::<f64>().ok()).is_some_and(|(a, b)| a == b) || v.trim().eq_ignore_ascii_case(want);
                        if !same {
                            changed += 1;
                            return format!("{}={}", k.trim_end(), want);
                        }
                    }
                }
            }
            line.to_owned()
        })
        .collect();
    if changed > 0 {
        if !backup.exists() {
            let _ = std::fs::copy(path, &backup);
        }
        let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let _ = std::fs::write(path, out.join(nl) + nl);
    }
    changed
}

/// Applies the preset now if the game is closed; otherwise it waits for that.
pub fn tune_settings() {
    let _ = std::fs::write(preset_file(), "");
    apply_pending();
}

fn apply_pending() {
    if !preset_file().exists() || game_running() {
        return;
    }
    let mut total = 0;
    for dir in config_dirs() {
        total += tune(&dir.join("WindowsClient").join("GameUserSettings.ini"));
    }
    let _ = std::fs::remove_file(preset_file());
    tray::log(&format!("optimizer: valorant settings preset changed {total} settings"));
}

pub fn restore_settings() {
    let _ = std::fs::remove_file(preset_file());
    if game_running() {
        return;
    }
    for dir in config_dirs() {
        let ini = dir.join("WindowsClient").join("GameUserSettings.ini");
        let backup = ini.with_extension("ini.midscope-backup");
        if backup.exists() && std::fs::copy(&backup, &ini).is_ok() {
            let _ = std::fs::remove_file(&backup);
        }
    }
}

pub fn settings_status() -> String {
    let pending = preset_file().exists();
    let backed_up = config_dirs().iter().any(|d| d.join("WindowsClient").join("GameUserSettings.ini.midscope-backup").exists());
    match (backed_up, pending) {
        (_, true) => "waiting for valorant to close, then it applies. the game rewrites its file on exit.".into(),
        (true, _) => "applied. your old settings are saved; undo puts them back.".into(),
        _ => "not applied. changes vsync, effects and quality to the fast option, only for settings already in your file.".into(),
    }
}
