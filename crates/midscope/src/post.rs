//! After a match: your best moments, from Riot's own match record.
//! Written to %APPDATA%\midscope\highlights\<match>.txt and announced once.

use std::time::{Duration, SystemTime};

use midscope_core::api::Riot;
use midscope_core::config::data_dir;
use midscope_core::highlights::{analyze, Highlight};

use crate::{clip, tray, Shared};

/// Looks the finished match up (Riot takes a minute or two to publish it)
/// on its own thread, so the poll loop never waits.
pub fn spawn(shared: std::sync::Arc<Shared>, mut riot: Riot, match_id: String, ended: SystemTime) {
    let _ = std::thread::Builder::new().name("highlights".into()).stack_size(512 * 1024).spawn(move || {
        let me = riot.session.puuid.clone();
        for attempt in 0..10 {
            std::thread::sleep(Duration::from_secs(if attempt == 0 { 20 } else { 25 }));
            let Ok(details) = riot.pd_get(&format!("/match-details/v1/matches/{match_id}")) else { continue };
            let found = analyze(&details, &me);
            let dir = data_dir().join("highlights");
            let _ = std::fs::create_dir_all(&dir);
            let lines: Vec<String> = found.iter().map(Highlight::line).collect();
            let body = if lines.is_empty() { "nothing big this match.".to_owned() } else { lines.join("\n") };
            let _ = std::fs::write(dir.join(format!("{match_id}.txt")), format!("match times are from the start of the match.\n\n{body}\n"));
            tray::log(&format!("highlights: {} moments in {match_id}", found.len()));
            let cfg = shared.config();
            let mut clip_note = String::new();
            if cfg.record_clips {
                let game_len = details["matchInfo"]["gameLengthMillis"].as_u64().unwrap_or(0) as f64 / 1000.0;
                let wall = |t: f64| ended.checked_sub(Duration::from_secs_f64((game_len - t).max(0.0))).unwrap_or(ended);
                let cap = cfg.clip_secs.clamp(8, 40) as f64;
                let mut ranked: Vec<&Highlight> = found.iter().collect();
                ranked.sort_by_key(|h| std::cmp::Reverse(score(h)));
                ranked.truncate(3);
                let moments: Vec<clip::Moment> = ranked
                    .iter()
                    .map(|h| {
                        // The clock isn't exact (the match end is noticed a moment late), so pad.
                        let end = wall((h.at_secs + h.span_secs) as f64) + Duration::from_secs(5);
                        let mut start = wall(h.at_secs as f64).checked_sub(Duration::from_secs(8)).unwrap_or(ended);
                        if end.duration_since(start).map(|d| d.as_secs_f64() > cap).unwrap_or(false) {
                            start = end.checked_sub(Duration::from_secs_f64(cap)).unwrap_or(start);
                        }
                        let kind: String = h.kind.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
                        clip::Moment { name: format!("{}-r{}-{kind}", &match_id[..8.min(match_id.len())], h.round), start, end }
                    })
                    .collect();
                let made = clip::cut(&moments);
                tray::log(&format!("clips: cut {} of {}", made.len(), moments.len()));
                if let Some(first) = made.first() {
                    clip::remember_last(first);
                    clip::tidy_clips(30);
                    clip_note = " clip ready: right-click the tray icon > post best clip to discord.".into();
                }
            }
            if let Some(best) = found.iter().max_by_key(|h| score(h)) {
                let more = if found.len() > 1 { format!(" +{} more", found.len() - 1) } else { String::new() };
                *shared.toast.lock().unwrap() = Some((
                    "nice match".to_owned(),
                    format!("{} on round {}{more}.{clip_note}", best.kind.to_lowercase(), best.round),
                ));
            }
            return;
        }
        tray::log(&format!("highlights: match {match_id} never showed up"));
    });
}

fn score(h: &Highlight) -> u32 {
    match h.kind.as_str() {
        "ACE" => 100,
        "4K" => 60,
        k if k.contains("CLUTCH") => 50 + k.chars().nth(3).and_then(|c| c.to_digit(10)).unwrap_or(0) * 5,
        _ => 30,
    }
}
