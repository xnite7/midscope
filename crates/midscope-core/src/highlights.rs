//! Finds your best moments in a finished match from Riot's own match record
//! (kills with times, who won each round). Nothing is read from the screen,
//! so it is exact, and the times line up with a recording of the match.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct Highlight {
    /// 1-based round number.
    pub round: u32,
    /// "ACE", "4K", "3K", "1v3 CLUTCH", ...
    pub kind: String,
    /// Match time of the first kill involved, in seconds.
    pub at_secs: u32,
    /// Seconds the moment spans (first kill to last).
    pub span_secs: u32,
}

impl Highlight {
    pub fn clock(&self) -> String {
        format!("{}:{:02}", self.at_secs / 60, self.at_secs % 60)
    }
    pub fn line(&self) -> String {
        format!("round {:>2}  {:<12} at {}  ({}s)", self.round, self.kind, self.clock(), self.span_secs.max(1))
    }
}

struct Kill<'a> {
    round: u64,
    ms: u64,
    killer: &'a str,
    victim: &'a str,
}

fn kills_of(v: &Value) -> Vec<Kill<'_>> {
    let mut out: Vec<Kill> = v["kills"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|k| {
                    Some(Kill {
                        round: k["round"].as_u64()?,
                        ms: k["gameTime"].as_u64()?,
                        killer: k["killer"].as_str()?,
                        victim: k["victim"].as_str()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|k| k.ms);
    out
}

/// Aces, 3K/4K and clutches for `me`, best first within a round, rounds in order.
pub fn analyze(details: &Value, me: &str) -> Vec<Highlight> {
    let players = details["players"].as_array().cloned().unwrap_or_default();
    let team_of = |id: &str| players.iter().find(|p| p["subject"] == id).and_then(|p| p["teamId"].as_str()).map(str::to_owned);
    let Some(my_team) = team_of(me) else { return Vec::new() };
    // Only 5v5 has clutches worth counting.
    let mates: Vec<&str> = players.iter().filter(|p| p["teamId"] == my_team.as_str()).filter_map(|p| p["subject"].as_str()).filter(|s| *s != me).collect();
    let foes: Vec<&str> = players.iter().filter(|p| p["teamId"] != my_team.as_str()).filter_map(|p| p["subject"].as_str()).collect();
    let five = mates.len() == 4 && foes.len() == 5;
    let kills = kills_of(details);
    let won = |round: u64| {
        details["roundResults"]
            .as_array()
            .and_then(|r| r.iter().find(|x| x["roundNum"].as_u64() == Some(round)))
            .is_some_and(|r| r["winningTeam"] == my_team.as_str())
    };
    let rounds: std::collections::BTreeSet<u64> = kills.iter().map(|k| k.round).collect();
    let mut out = Vec::new();
    for round in rounds {
        let this: Vec<&Kill> = kills.iter().filter(|k| k.round == round).collect();
        let mine: Vec<&Kill> = this.iter().copied().filter(|k| k.killer == me && k.victim != me && foes.contains(&k.victim)).collect();
        let n = mine.len();
        if n >= 3 {
            let kind = match n {
                3 => "3K".to_owned(),
                4 => "4K".to_owned(),
                _ => "ACE".to_owned(),
            };
            let (a, b) = (mine[0].ms, mine[n - 1].ms);
            out.push(Highlight { round: round as u32 + 1, kind, at_secs: (a / 1000) as u32, span_secs: ((b - a) / 1000) as u32 });
        }
        // Clutch: the last of your team alive, against 2+, and the round was won.
        if five && won(round) {
            let my_death = this.iter().find(|k| k.victim == me).map(|k| k.ms);
            let mate_deaths: Vec<u64> = this.iter().filter(|k| mates.contains(&k.victim)).map(|k| k.ms).collect();
            if mate_deaths.len() == 4 {
                let t0 = *mate_deaths.iter().max().unwrap();
                if my_death.is_none_or(|d| d > t0) {
                    let alive = 5 - this.iter().filter(|k| foes.contains(&k.victim) && k.ms <= t0).count();
                    if alive >= 2 {
                        let after: Vec<&&Kill> = mine.iter().filter(|k| k.ms >= t0).collect();
                        let last = after.last().map_or(t0, |k| k.ms);
                        out.push(Highlight { round: round as u32 + 1, kind: format!("1v{alive} CLUTCH"), at_secs: (t0 / 1000) as u32, span_secs: ((last - t0) / 1000) as u32 });
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn players() -> Value {
        let mut p = vec![json!({"subject":"me","teamId":"Blue"})];
        for i in 1..5 {
            p.push(json!({"subject": format!("a{i}"), "teamId":"Blue"}));
        }
        for i in 1..=5 {
            p.push(json!({"subject": format!("e{i}"), "teamId":"Red"}));
        }
        json!(p)
    }

    #[test]
    fn finds_ace_and_clutch() {
        let k = |round, ms, killer: &str, victim: &str| json!({"round":round,"gameTime":ms,"killer":killer,"victim":victim});
        let v = json!({
            "players": players(),
            "roundResults": [{"roundNum":0,"winningTeam":"Blue"},{"roundNum":1,"winningTeam":"Blue"}],
            "kills": [
                // round 0: ace
                k(0,10_000,"me","e1"),k(0,12_000,"me","e2"),k(0,14_000,"me","e3"),k(0,16_000,"me","e4"),k(0,19_000,"me","e5"),
                // round 1: teammates all die with 4 enemies left, I get 3 of them
                k(1,100_000,"a1","e1"),k(1,101_000,"e2","a1"),k(1,102_000,"e3","a2"),k(1,103_000,"e4","a3"),k(1,104_000,"e5","a4"),
                k(1,110_000,"me","e2"),k(1,112_000,"me","e3"),k(1,115_000,"me","e4"),
            ]
        });
        let h = analyze(&v, "me");
        assert_eq!(h[0].kind, "ACE");
        assert_eq!((h[0].round, h[0].at_secs, h[0].span_secs), (1, 10, 9));
        assert!(h.iter().any(|x| x.round == 2 && x.kind == "1v4 CLUTCH" && x.at_secs == 104));
        assert!(h.iter().any(|x| x.round == 2 && x.kind == "3K"));
    }

    #[test]
    fn quiet_match_has_nothing() {
        let v = json!({"players": players(), "roundResults": [], "kills": [{"round":0,"gameTime":1,"killer":"me","victim":"e1"}]});
        assert!(analyze(&v, "me").is_empty());
    }
}
