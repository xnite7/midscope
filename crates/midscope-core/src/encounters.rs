//! "Played with before": who you've shared a match with. Kept only on this PC
//! (%APPDATA%\midscope\encounters.json), one line per player id.

use std::collections::HashMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::config::data_dir;
use crate::game::{Phase, Snapshot};

#[derive(Serialize, Deserialize, Clone, Default)]
struct Entry {
    /// Different matches shared so far.
    n: u32,
    /// The latest of them (so reading the same match twice counts once).
    last: String,
    /// Unix seconds of the latest.
    at: u64,
}

static STORE: Mutex<Option<HashMap<String, Entry>>> = Mutex::new(None);
const KEEP: usize = 4000;

fn path() -> std::path::PathBuf {
    data_dir().join("encounters.json")
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Fills `met` on everyone (matches shared *before* this one) and, once the
/// match is under way, records this one. Cheap; safe to call every poll.
pub fn mark(snap: &mut Snapshot) {
    if snap.players.is_empty() || snap.match_id.is_empty() {
        return;
    }
    let mut g = STORE.lock().unwrap();
    let map = g.get_or_insert_with(|| std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default());
    let live = snap.phase == Phase::Ingame;
    let mut dirty = false;
    for p in snap.players.iter_mut().filter(|p| !p.is_self && !p.puuid.is_empty()) {
        let e = map.entry(p.puuid.clone()).or_default();
        let this = e.last == snap.match_id;
        // Matches before this one.
        p.met = if this { e.n.saturating_sub(1) } else { e.n };
        if live && !this {
            e.n += 1;
            e.last = snap.match_id.clone();
            e.at = now();
            dirty = true;
        }
    }
    // Entries created only to look (never recorded) are not kept.
    map.retain(|_, e| e.n > 0);
    if map.len() > KEEP {
        let mut ages: Vec<u64> = map.values().map(|e| e.at).collect();
        ages.sort_unstable();
        let cut = ages[map.len() - KEEP];
        map.retain(|_, e| e.at >= cut);
        dirty = true;
    }
    if dirty {
        if let Ok(t) = serde_json::to_string(&*map) {
            let _ = std::fs::write(path(), t);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::Player;

    fn snap(mid: &str, phase: Phase, ids: &[&str]) -> Snapshot {
        let mut s = Snapshot::empty(phase);
        s.match_id = mid.into();
        s.players = ids.iter().map(|i| Player { puuid: (*i).into(), ..Default::default() }).collect();
        s
    }

    #[test]
    fn counts_each_match_once() {
        *STORE.lock().unwrap() = Some(HashMap::new());
        let mut a = snap("m1", Phase::Ingame, &["x"]);
        mark(&mut a);
        mark(&mut a);
        assert_eq!(a.players[0].met, 0);
        let mut b = snap("m2", Phase::Ingame, &["x"]);
        mark(&mut b);
        assert_eq!(b.players[0].met, 1);
        mark(&mut b);
        assert_eq!(b.players[0].met, 1);
    }
}
