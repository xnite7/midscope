//! After a match: your best moments, from Riot's own match record.
//! Written to %APPDATA%\midscope\highlights\<match>.txt and announced once.

use std::time::Duration;

use midscope_core::api::Riot;
use midscope_core::config::data_dir;
use midscope_core::highlights::{analyze, Highlight};

use crate::{tray, Shared};

/// Looks the finished match up (Riot takes a minute or two to publish it)
/// on its own thread, so the poll loop never waits.
pub fn spawn(shared: std::sync::Arc<Shared>, mut riot: Riot, match_id: String) {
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
            if let Some(best) = found.iter().max_by_key(|h| score(h)) {
                let more = if found.len() > 1 { format!(" +{} more", found.len() - 1) } else { String::new() };
                *shared.toast.lock().unwrap() = Some((
                    "nice match".to_owned(),
                    format!("{} on round {} at {}{more}. times are in your midscope folder, highlights.", best.kind.to_lowercase(), best.round, best.clock()),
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
