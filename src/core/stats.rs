//! Lifetime counts: what the history cannot keep.
//!
//! The history is a list of the last 200 dictations, so it cannot say how many
//! words someone has dictated in all, which days they used Wispr, or where the
//! words went. This file (`stats.json`, `0600`) is small running totals,
//! updated as each dictation lands, and seeded from the history the first time
//! it is read so nothing already dictated is lost to the new screen.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::core::history::HistoryRow;
use crate::core::restrict_file;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Day {
    pub dictations: u32,
    pub words: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    #[serde(default)]
    pub words: u64,
    /// Words the model corrected: spelling, mis-hearings, typos, names.
    #[serde(default)]
    pub fixes: u64,
    #[serde(default)]
    pub dictations: u64,
    /// "YYYY-MM-DD" -> that day's totals.
    #[serde(default)]
    pub days: BTreeMap<String, Day>,
    /// App name -> dictations pasted into it.
    #[serde(default)]
    pub apps: BTreeMap<String, u32>,
}

fn path(store: &Path) -> std::path::PathBuf {
    store.join("stats.json")
}

impl Stats {
    /// Reads the totals; on first use, builds them from [history].
    pub fn load(store: &Path, history: &[HistoryRow]) -> Self {
        if let Some(stats) = std::fs::read_to_string(path(store))
            .ok()
            .and_then(|raw| serde_json::from_str::<Stats>(&raw).ok())
        {
            return stats;
        }
        let mut stats = Stats::default();
        for row in history.iter().rev() {
            let words = if row.raw_words > 0 {
                u64::from(row.raw_words)
            } else {
                row.text.split_whitespace().count() as u64
            };
            let date = row.at.split(' ').next().unwrap_or("");
            stats.add(date, &row.app, words, 0);
        }
        stats.save(store);
        stats
    }

    fn add(&mut self, date: &str, app: &str, words: u64, fixes: u64) {
        self.words += words;
        self.fixes += fixes;
        self.dictations += 1;
        if !date.is_empty() {
            let day = self.days.entry(date.to_string()).or_default();
            day.dictations += 1;
            day.words += words;
        }
        let app = app.trim();
        if !app.is_empty() {
            *self.apps.entry(app.to_string()).or_default() += 1;
        }
    }

    /// Counts one dictation that has just been pasted.
    pub fn record(store: &Path, history: &[HistoryRow], date: &str, app: &str, words: u64, fixes: u64) {
        let mut stats = Self::load(store, history);
        stats.add(date, app, words, fixes);
        stats.save(store);
    }

    fn save(&self, store: &Path) {
        if let Ok(raw) = serde_json::to_string(self) {
            let target = path(store);
            let _ = std::fs::write(&target, raw);
            restrict_file(&target);
        }
    }

    /// Consecutive days with a dictation, ending today — or yesterday, so a
    /// streak is not lost before the day's first dictation.
    pub fn streak(&self, today: chrono::NaiveDate) -> u32 {
        let used = |date: chrono::NaiveDate| self.days.contains_key(&date.format("%Y-%m-%d").to_string());
        let mut day = if used(today) { today } else { today - chrono::Duration::days(1) };
        let mut count = 0;
        while used(day) {
            count += 1;
            day -= chrono::Duration::days(1);
        }
        count
    }

    pub fn longest_streak(&self) -> u32 {
        let mut best = 0;
        let mut run = 0;
        let mut previous: Option<chrono::NaiveDate> = None;
        for date in self.days.keys() {
            let Ok(date) = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d") else {
                continue;
            };
            run = match previous {
                Some(before) if date - before == chrono::Duration::days(1) => run + 1,
                _ => 1,
            };
            best = best.max(run);
            previous = Some(date);
        }
        best
    }
}

/// How the page draws it: the heat map's days and the apps' bars.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StatsView {
    pub words: u64,
    pub fixes: u64,
    pub dictations: u64,
    pub streak: u32,
    pub longest_streak: u32,
    /// The last [HEAT_DAYS] days, oldest first.
    pub days: Vec<HeatDay>,
    /// Most used first, at most [TOP_APPS].
    pub apps: Vec<AppUse>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HeatDay {
    pub date: String,
    pub dictations: u32,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AppUse {
    pub name: String,
    pub count: u32,
}

pub const HEAT_DAYS: i64 = 7 * 18;
const TOP_APPS: usize = 8;

pub fn view(stats: &Stats, today: chrono::NaiveDate) -> StatsView {
    let days = (0..HEAT_DAYS)
        .rev()
        .map(|back| {
            let date = (today - chrono::Duration::days(back)).format("%Y-%m-%d").to_string();
            let dictations = stats.days.get(&date).map(|day| day.dictations).unwrap_or(0);
            HeatDay { date, dictations }
        })
        .collect();
    let mut apps: Vec<AppUse> = stats
        .apps
        .iter()
        .map(|(name, count)| AppUse {
            name: name.clone(),
            count: *count,
        })
        .collect();
    apps.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    apps.truncate(TOP_APPS);
    StatsView {
        words: stats.words,
        fixes: stats.fixes,
        dictations: stats.dictations,
        streak: stats.streak(today),
        longest_streak: stats.longest_streak(),
        days,
        apps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn date(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn totals_days_and_apps_add_up() {
        let mut stats = Stats::default();
        stats.add("2026-12-02", "Claude", 40, 2);
        stats.add("2026-12-02", "Claude", 10, 0);
        stats.add("2026-12-03", "Mail", 5, 1);
        assert_eq!((stats.words, stats.fixes, stats.dictations), (55, 3, 3));
        assert_eq!(stats.days["2026-12-02"], Day { dictations: 2, words: 50 });
        let shown = view(&stats, date("2026-12-03"));
        assert_eq!(shown.apps[0], AppUse { name: "Claude".into(), count: 2 });
        assert_eq!(shown.days.len() as i64, HEAT_DAYS);
        assert_eq!(shown.days.last().unwrap().dictations, 1);
    }

    #[test]
    fn a_streak_survives_until_the_day_is_over() {
        let mut stats = Stats::default();
        for day in ["2026-11-30", "2026-12-01", "2026-12-02"] {
            stats.add(day, "Notes", 1, 0);
        }
        assert_eq!(stats.streak(date("2026-12-02")), 3);
        assert_eq!(stats.streak(date("2026-12-03")), 3, "yesterday still counts");
        assert_eq!(stats.streak(date("2026-12-05")), 0);
        stats.add("2026-11-20", "Notes", 1, 0);
        assert_eq!(stats.longest_streak(), 3);
    }

    #[test]
    fn the_first_read_is_seeded_from_the_history_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let rows = vec![HistoryRow {
            text: "one two three".into(),
            app: "Claude".into(),
            at: "2026-12-02 10:00".into(),
            raw_words: 0,
            seconds: 0.0,
            raw: String::new(),
            fallback: false,
            engine: String::new(),
        }];
        let first = Stats::load(dir.path(), &rows);
        assert_eq!(first.words, 3);
        // Once saved, the history is not counted again.
        Stats::record(dir.path(), &rows, "2026-12-03", "Claude", 2, 1);
        let again = Stats::load(dir.path(), &rows);
        assert_eq!((again.words, again.fixes, again.dictations), (5, 1, 2));
    }
}
