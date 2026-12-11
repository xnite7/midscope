//! Match clips. While a match runs midscope records the screen in 2 second
//! pieces with the graphics card's own video encoder (NVIDIA, AMD or Intel,
//! whichever works; the processor as a last resort). After the match the
//! pieces around your best moments are joined into short clips, ready to post
//! to Discord from the tray menu. Everything else is deleted.
//!
//! ffmpeg does the recording and cutting. It's used if it's already on the
//! PC, otherwise fetched once into the midscope folder.

use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use midscope_core::config::data_dir;

use crate::tray;

const NO_WINDOW: u32 = 0x0800_0000;
const PIECE_SECS: u64 = 2;
/// Pieces older than this are thrown away while recording.
const KEEP_SECS: u64 = 50 * 60;
const FFMPEG_URL: &str = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";

static WANT: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Folder of the recording that just ended, waiting to be cut.
static LAST_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

fn cmd(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.creation_flags(NO_WINDOW).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c
}

fn works(ffmpeg: &Path) -> bool {
    cmd(ffmpeg).arg("-version").status().is_ok_and(|s| s.success())
}

/// ffmpeg from the midscope folder, from the PATH, or freshly downloaded.
fn ensure_ffmpeg() -> Option<PathBuf> {
    let local = data_dir().join("ffmpeg").join("ffmpeg.exe");
    if local.exists() && works(&local) {
        return Some(local);
    }
    let system = PathBuf::from("ffmpeg");
    if works(&system) {
        return Some(system);
    }
    tray::log("clips: fetching ffmpeg (one time)");
    let dir = data_dir();
    let zip = dir.join("ffmpeg.zip");
    let part = dir.join("ffmpeg.zip.part");
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(20)).timeout_read(Duration::from_secs(60)).build();
    let resp = agent.get(FFMPEG_URL).call().ok()?;
    let mut out = std::fs::File::create(&part).ok()?;
    std::io::copy(&mut resp.into_reader(), &mut out).ok()?;
    drop(out);
    std::fs::rename(&part, &zip).ok()?;
    let tmp = dir.join("ffmpeg-unpack");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).ok()?;
    // Windows ships a tar that reads zip files.
    let ok = cmd(Path::new("tar")).arg("-xf").arg(&zip).arg("-C").arg(&tmp).status().is_ok_and(|s| s.success());
    let _ = std::fs::remove_file(&zip);
    if !ok {
        tray::log("clips: couldn't unpack ffmpeg");
        return None;
    }
    let exe = std::fs::read_dir(&tmp).ok()?.flatten().map(|e| e.path().join("bin").join("ffmpeg.exe")).find(|p| p.exists())?;
    std::fs::create_dir_all(local.parent()?).ok()?;
    std::fs::copy(&exe, &local).ok()?;
    let _ = std::fs::remove_dir_all(&tmp);
    works(&local).then_some(local)
}

/// The first video encoder that really works on this PC, with its settings.
fn pick_encoder(ffmpeg: &Path) -> (&'static str, Vec<&'static str>) {
    let tries: [(&str, Vec<&str>); 4] = [
        ("h264_nvenc", vec!["-preset", "p1", "-tune", "ll", "-b:v", "3M", "-maxrate", "4M", "-bufsize", "6M", "-forced-idr", "1"]),
        ("h264_amf", vec!["-quality", "speed", "-b:v", "3M", "-maxrate", "4M"]),
        ("h264_qsv", vec!["-preset", "veryfast", "-b:v", "3M", "-maxrate", "4M"]),
        ("libx264", vec!["-preset", "ultrafast", "-b:v", "3M", "-maxrate", "4M", "-bufsize", "6M"]),
    ];
    for (name, args) in tries {
        let ok = cmd(ffmpeg)
            .args(["-hide_banner", "-f", "lavfi", "-i", "color=black:s=1280x720:r=30:d=0.5", "-pix_fmt", "yuv420p", "-c:v", name])
            .args(["-f", "null", "-"])
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return (name, args);
        }
    }
    ("libx264", vec!["-preset", "ultrafast", "-b:v", "3M"])
}

/// Start recording (a match began). Does the slow set-up on its own thread.
pub fn start() {
    WANT.store(true, Ordering::Release);
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new().name("clips".into()).stack_size(512 * 1024).spawn(|| {
        record();
        RUNNING.store(false, Ordering::Release);
    });
}

/// Stop recording (the match is over). The pieces stay for `cut`.
pub fn stop() {
    WANT.store(false, Ordering::Release);
}

fn record() {
    let Some(ffmpeg) = ensure_ffmpeg() else {
        tray::log("clips: no ffmpeg, not recording");
        return;
    };
    if !WANT.load(Ordering::Acquire) {
        return;
    }
    let (enc, enc_args) = pick_encoder(&ffmpeg);
    let root = data_dir().join("rec");
    // Leftovers of earlier runs.
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join(format!("{}", SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)));
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let pattern = dir.join("p%05d.ts");
    // The screen as it comes (GPU copy), brought down to 1280 wide: sharp
    // enough for a clip, light enough to run beside the game.
    let mut c = cmd(&ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("ddagrab=framerate=30:output_idx=0:draw_mouse=0")
        .args(["-vf", "hwdownload,format=bgra,scale=1280:-2:flags=fast_bilinear,format=yuv420p"])
        .args(["-c:v", enc])
        .args(&enc_args)
        .args(["-g", "60", "-keyint_min", "60", "-an", "-f", "segment", "-segment_time"])
        .arg(PIECE_SECS.to_string())
        .args(["-segment_format", "mpegts", "-reset_timestamps", "1"])
        .arg(&pattern)
        .stdin(Stdio::piped());
    let mut child: Child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            tray::log(&format!("clips: ffmpeg wouldn't start: {e}"));
            return;
        }
    };
    tray::log(&format!("clips: recording with {enc}"));
    let mut last_prune = SystemTime::now();
    loop {
        std::thread::sleep(Duration::from_millis(500));
        if !WANT.load(Ordering::Acquire) {
            // Let the match end settle (the last seconds matter), then close.
            std::thread::sleep(Duration::from_secs(4));
            if WANT.load(Ordering::Acquire) {
                continue; // another match began meanwhile
            }
            break;
        }
        if child.try_wait().ok().flatten().is_some() {
            tray::log("clips: ffmpeg stopped by itself (capture not available?)");
            break;
        }
        if last_prune.elapsed().is_ok_and(|e| e > Duration::from_secs(30)) {
            last_prune = SystemTime::now();
            prune(&dir);
        }
    }
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"q");
    }
    for _ in 0..40 {
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    *LAST_DIR.lock().unwrap() = Some(dir);
}

fn pieces(dir: &Path) -> Vec<(PathBuf, SystemTime)> {
    let mut v: Vec<(PathBuf, SystemTime)> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "ts")).filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?))).collect())
        .unwrap_or_default();
    v.sort_by_key(|(_, t)| *t);
    v
}

fn prune(dir: &Path) {
    let now = SystemTime::now();
    for (p, t) in pieces(dir) {
        if now.duration_since(t).is_ok_and(|d| d > Duration::from_secs(KEEP_SECS)) {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// One moment to cut, in wall-clock time.
pub struct Moment {
    pub name: String,
    pub start: SystemTime,
    pub end: SystemTime,
}

/// Waits for the recording to finish, cuts each moment into a clip and
/// returns the clips written. Then clears the recording.
pub fn cut(moments: &[Moment]) -> Vec<PathBuf> {
    // The recorder closes a few seconds after the match ends.
    for _ in 0..40 {
        if LAST_DIR.lock().unwrap().is_some() || !RUNNING.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let Some(dir) = LAST_DIR.lock().unwrap().take() else { return Vec::new() };
    let Some(ffmpeg) = ensure_ffmpeg() else { return Vec::new() };
    let all = pieces(&dir);
    let out_dir = data_dir().join("clips");
    let _ = std::fs::create_dir_all(&out_dir);
    let mut made = Vec::new();
    for m in moments {
        let piece = Duration::from_secs(PIECE_SECS);
        // A piece's file is last written when it ends, so it covers [t - 2s, t].
        let picked: Vec<&(PathBuf, SystemTime)> = all.iter().filter(|(_, t)| *t >= m.start && t.checked_sub(piece).unwrap_or(*t) <= m.end).collect();
        let Some(first) = picked.first() else { continue };
        let first_start = first.1.checked_sub(piece).unwrap_or(first.1);
        let skip = m.start.duration_since(first_start).unwrap_or_default().as_secs_f32();
        let length = m.end.duration_since(m.start).unwrap_or_default().as_secs_f32();
        let list = dir.join("list.txt");
        let body: String = picked.iter().map(|(p, _)| format!("file '{}'\n", p.to_string_lossy().replace('\\', "/").replace('\'', "'\\''"))).collect();
        if std::fs::write(&list, body).is_err() {
            continue;
        }
        let out = out_dir.join(format!("{}.mp4", m.name));
        // Re-encoded for an exact start and end; plain copy (snaps to 2 s) if that fails.
        let mut ok = false;
        for exact in [true, false] {
            let mut c = cmd(&ffmpeg);
            c.args(["-y", "-loglevel", "error", "-f", "concat", "-safe", "0", "-i"])
                .arg(&list)
                .args(["-ss", &format!("{skip:.2}"), "-t", &format!("{length:.2}")]);
            if exact {
                c.args(["-c:v", "libx264", "-preset", "veryfast", "-b:v", "3M", "-maxrate", "4M", "-bufsize", "6M", "-pix_fmt", "yuv420p"]);
            } else {
                c.args(["-c", "copy"]);
            }
            ok = c.args(["-movflags", "+faststart"]).arg(&out).status().is_ok_and(|s| s.success());
            if ok {
                break;
            }
        }
        if ok && out.exists() {
            made.push(out);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    made
}

/// Keeps only the newest few clips so the folder doesn't grow forever.
pub fn tidy_clips(keep: usize) {
    let dir = data_dir().join("clips");
    let mut v: Vec<(PathBuf, SystemTime)> = std::fs::read_dir(&dir)
        .map(|rd| rd.flatten().filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?))).collect())
        .unwrap_or_default();
    v.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
    for (p, _) in v.into_iter().skip(keep) {
        let _ = std::fs::remove_file(p);
    }
}

// ───────────────────────────── Discord ─────────────────────────────

fn last_clip_file() -> PathBuf {
    data_dir().join("last_clip.txt")
}

pub fn remember_last(p: &Path) {
    let _ = std::fs::write(last_clip_file(), p.to_string_lossy().as_bytes());
}

pub fn last_clip() -> Option<PathBuf> {
    let s = std::fs::read_to_string(last_clip_file()).ok()?;
    let p = PathBuf::from(s.trim());
    p.exists().then_some(p)
}

/// Makes sure a clip fits Discord's upload limit (about 10 MB), shrinking it if not.
fn fit_for_discord(clip: &Path) -> PathBuf {
    const LIMIT: u64 = 9_500_000;
    if std::fs::metadata(clip).map(|m| m.len()).unwrap_or(0) <= LIMIT {
        return clip.to_owned();
    }
    let Some(ffmpeg) = ensure_ffmpeg() else { return clip.to_owned() };
    let small = clip.with_extension("small.mp4");
    // Length from the file size and bitrate it was written at (about 3 Mbit/s).
    let secs = (std::fs::metadata(clip).map(|m| m.len()).unwrap_or(0) as f64 * 8.0 / 3.0e6).max(1.0);
    let kbps = ((8.5e6 * 8.0 / secs) / 1000.0 - 32.0).max(300.0) as u32;
    let ok = cmd(&ffmpeg)
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(clip)
        .args(["-c:v", "libx264", "-preset", "veryfast", "-b:v", &format!("{kbps}k"), "-movflags", "+faststart"])
        .arg(&small)
        .status()
        .is_ok_and(|s| s.success());
    if ok && small.exists() {
        small
    } else {
        clip.to_owned()
    }
}

/// Sends a clip to the Discord channel behind `webhook`.
pub fn post_to_discord(webhook: &str, clip: &Path, caption: &str) -> Result<(), String> {
    let path = fit_for_discord(clip);
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    let boundary = "midscopeclip7f3a9c";
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "clip.mp4".into());
    let json = format!("{{\"content\":{}}}", serde_json_string(caption));
    let mut body: Vec<u8> = Vec::with_capacity(bytes.len() + 512);
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n{json}\r\n").as_bytes());
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"files[0]\"; filename=\"{name}\"\r\nContent-Type: video/mp4\r\n\r\n").as_bytes());
    body.extend_from_slice(&bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let agent = ureq::AgentBuilder::new().timeout_write(Duration::from_secs(120)).timeout_read(Duration::from_secs(60)).build();
    match agent.post(webhook).set("Content-Type", &format!("multipart/form-data; boundary={boundary}")).send_bytes(&body) {
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(code, _)) => Err(format!("discord said {code}")),
        Err(e) => Err(e.to_string()),
    }
}

fn serde_json_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
