//! Order of the folder apps: most used first, apps of the same brand kept together.
//!
//! Usage = launches from the folder + minutes the app was the foreground app, with older usage
//! fading (half-life of a week). Saved in `~/.desktop-box/usage.json`, keyed by the item file
//! name (stable while it stays in the vault).

use std::{
    cmp::Ordering,
    collections::HashMap,
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::store_dir;
use crate::{error::ResultLogExt, utils::lock_free::TracedMutex};

const HALF_LIFE_SECS: f64 = 7.0 * 24.0 * 3600.0;
/// Points of a launch from the folder, and of one minute in the foreground.
pub const LAUNCH_POINTS: f64 = 5.0;
pub const MINUTE_POINTS: f64 = 1.0;

static STORE: LazyLock<TracedMutex<HashMap<String, Usage>>> =
    LazyLock::new(|| TracedMutex::new(load()));

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    score: f64,
    /// Unix seconds of the last change of `score`.
    updated: i64,
}

impl Usage {
    /// Score faded to `now`.
    fn at(&self, now: i64) -> f64 {
        let elapsed = (now - self.updated).max(0) as f64;
        self.score * 0.5f64.powf(elapsed / HALF_LIFE_SECS)
    }

    fn add(&mut self, now: i64, points: f64) {
        self.score = self.at(now) + points;
        self.updated = now;
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

fn load() -> HashMap<String, Usage> {
    std::fs::read_to_string(store_dir().join("usage.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Adds usage points to an item (by file name) and saves.
pub fn record(item: &str, points: f64) {
    let mut store = STORE.lock();
    store.entry(item.to_owned()).or_default().add(now(), points);
    if let Ok(json) = serde_json::to_string(&*store) {
        std::fs::write(store_dir().join("usage.json"), json).log_error();
    }
}

/// Current (faded) score of every known item.
pub fn scores() -> HashMap<String, f64> {
    let now = now();
    STORE
        .lock()
        .iter()
        .map(|(name, usage)| (name.clone(), usage.at(now)))
        .collect()
}

/// Brand of an app: the first word of its maker ("Adobe Inc." -> "adobe"), or of its name
/// when the maker is unknown ("Adobe Photoshop 2027" -> "adobe").
pub fn brand_key(company: Option<&str>, display_name: &str) -> String {
    let first_word = |text: &str| {
        text.split(|c: char| c.is_whitespace() || c == ',' || c == '.')
            .find(|w| !w.is_empty())
            .map(|w| w.to_lowercase())
    };
    company
        .and_then(first_word)
        .or_else(|| first_word(display_name))
        .unwrap_or_default()
}

/// What the ordering needs to know of an item.
pub struct Rankable<'a> {
    pub name: &'a str,
    pub brand: &'a str,
    pub score: f64,
}

/// Indices of `items` in display order: brands by their best score (then by name), and inside
/// a brand, apps by score (then by name). Without any usage this is alphabetical by brand.
pub fn ranked(items: &[Rankable]) -> Vec<usize> {
    let by_score = |a: f64, b: f64| b.partial_cmp(&a).unwrap_or(Ordering::Equal);

    let mut brands: HashMap<&str, f64> = HashMap::new();
    for item in items {
        let best = brands.entry(item.brand).or_insert(f64::MIN);
        *best = best.max(item.score);
    }

    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| {
        let (a, b) = (&items[a], &items[b]);
        by_score(brands[a.brand], brands[b.brand])
            .then_with(|| a.brand.cmp(b.brand))
            .then_with(|| by_score(a.score, b.score))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank(items: &[(&str, &str, f64)]) -> Vec<String> {
        let rankable: Vec<Rankable> = items
            .iter()
            .map(|(name, brand, score)| Rankable {
                name,
                brand,
                score: *score,
            })
            .collect();
        ranked(&rankable)
            .into_iter()
            .map(|i| items[i].0.to_owned())
            .collect()
    }

    #[test]
    fn brand_from_maker_or_name() {
        assert_eq!(brand_key(Some("Adobe Inc."), "Photoshop"), "adobe");
        assert_eq!(brand_key(Some("Adobe Systems Incorporated"), "x"), "adobe");
        assert_eq!(brand_key(None, "Adobe Premiere Pro 2027"), "adobe");
        assert_eq!(brand_key(Some("  "), "Notion"), "notion");
        assert_eq!(brand_key(None, "한PDF 2024"), "한pdf");
    }

    #[test]
    fn same_brand_stays_together_ordered_by_its_best_app() {
        let order = rank(&[
            ("Photoshop", "adobe", 1.0),
            ("Notion", "notion", 5.0),
            ("Illustrator", "adobe", 8.0),
            ("Figma", "figma", 3.0),
            ("Premiere", "adobe", 0.0),
        ]);
        assert_eq!(
            order,
            ["Illustrator", "Photoshop", "Premiere", "Notion", "Figma"]
        );
    }

    #[test]
    fn without_usage_it_is_alphabetical_by_brand_then_name() {
        let order = rank(&[
            ("Vrew", "vrew", 0.0),
            ("Photoshop", "adobe", 0.0),
            ("After Effects", "adobe", 0.0),
            ("Discord", "discord", 0.0),
        ]);
        assert_eq!(order, ["After Effects", "Photoshop", "Discord", "Vrew"]);
    }

    #[test]
    fn usage_fades_by_half_every_week() {
        let mut usage = Usage::default();
        usage.add(0, 10.0);
        let week = HALF_LIFE_SECS as i64;
        assert!((usage.at(week) - 5.0).abs() < 1e-9);
        usage.add(week, 1.0);
        assert!((usage.at(week) - 6.0).abs() < 1e-9);
    }
}
