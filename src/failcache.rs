//! Failure cache, **tier 0 only** (directive §3, `docs/failure-cache-design.md`).
//!
//! Tier 0 answers exactly one question: *have I tried this exact call before and
//! had it fail?* Exact `args_fingerprint` match, O(1), no embedding model, no
//! vector store, no extra RAM on a Pi.
//!
//! Tiers 1 (`step_id`+`tool`+`code`) and 2 (vector similarity) are deliberately
//! **not built**. The design doc predicts most of the value is here, because an
//! agent that is looping is usually re-emitting the *same* call rather than a
//! semantically adjacent one. Building the expensive tiers before a measurement
//! says tier 0 is insufficient would be building ahead of evidence — and tier 2
//! costs an embedding model in the RAM budget of a 4 GB device.
//!
//! # The cache is an index over the event log, never a second source of truth
//!
//! Every method here is derivable from the event stream. [`FailureCache::from_events`]
//! rebuilds the whole thing by replay, so a corrupt or stale index is always
//! recoverable: drop it, replay, reindex. Nothing in this module holds state
//! that the log does not already contain. The incremental methods
//! ([`record_error`], [`note_success`]) exist only so the agent loop does not
//! re-scan the log every turn — they must stay equivalent to a rebuild, which is
//! what `incremental_matches_rebuild` asserts.
//!
//! # Supersession
//!
//! A cached failure is suppressed once the same fingerprint appears in a
//! successful `ActionExecuted`. Without this, the first thing the cache does is
//! warn the agent away from the action that now works — strictly worse than
//! having no cache at all. "Read your own garbage back" has to mean the garbage
//! that is *still* garbage.

use crate::action::{fingerprint, Action};
use crate::event::{Event, EventKind, ErrorRecord};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMode {
    /// No retrieval at all. The control arm of the on/off measurement §3
    /// requires — not a debug switch.
    Off,
    /// Exact `args_fingerprint` match.
    Tier0,
}

impl CacheMode {
    pub fn parse(s: &str) -> Option<CacheMode> {
        match s {
            "off" => Some(CacheMode::Off),
            "tier0" => Some(CacheMode::Tier0),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            CacheMode::Off => "off",
            CacheMode::Tier0 => "tier0",
        }
    }
}

/// One retrievable past failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedFailure {
    pub fingerprint: String,
    pub step_id: String,
    pub tool: Option<String>,
    pub code: String,
    /// Replayed verbatim into the prompt. Already written for the model and
    /// already names the mechanism, so there is nothing to regenerate.
    pub repair_hint: String,
    /// Event sequence number, for recency ordering.
    pub seq: u64,
}

impl CachedFailure {
    /// The reminder text injected into the scratchpad (design doc §4). Capped
    /// by the caller, not here.
    pub fn reminder(&self) -> String {
        match &self.tool {
            Some(t) => format!(
                "Avoid repeating: this exact {} call was already tried at this step and failed — {}",
                t, self.repair_hint
            ),
            None => format!("Avoid repeating: this was already tried and failed — {}", self.repair_hint),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FailureCache {
    mode_off: bool,
    /// fingerprint -> failures, oldest first.
    by_fp: HashMap<String, Vec<CachedFailure>>,
    /// Fingerprints that have since succeeded.
    superseded: HashSet<String>,
    /// Per-step row cap (design doc §5). A Pi cannot host unbounded history.
    per_step_cap: usize,
    step_counts: HashMap<String, usize>,
}

pub const DEFAULT_PER_STEP_CAP: usize = 64;

impl FailureCache {
    pub fn new(mode: CacheMode) -> FailureCache {
        FailureCache {
            mode_off: mode == CacheMode::Off,
            by_fp: HashMap::new(),
            superseded: HashSet::new(),
            per_step_cap: DEFAULT_PER_STEP_CAP,
            step_counts: HashMap::new(),
        }
    }

    pub fn with_cap(mut self, cap: usize) -> Self {
        self.per_step_cap = cap;
        self
    }

    pub fn mode(&self) -> CacheMode {
        if self.mode_off {
            CacheMode::Off
        } else {
            CacheMode::Tier0
        }
    }

    /// Rebuild the index from the event log. This is the definition of the
    /// cache's contents; every other mutator must agree with it.
    pub fn from_events(events: &[Event], mode: CacheMode) -> FailureCache {
        let mut c = FailureCache::new(mode);
        for ev in events {
            match &ev.kind {
                EventKind::Error(rec) => c.record_error_at(rec, ev.seq),
                EventKind::ActionExecuted { action, .. } => c.note_success(action),
                _ => {}
            }
        }
        c
    }

    pub fn record_error(&mut self, rec: &ErrorRecord, seq: u64) {
        self.record_error_at(rec, seq)
    }

    fn record_error_at(&mut self, rec: &ErrorRecord, seq: u64) {
        // An error with no fingerprint is one where the emission never parsed
        // into an Action at all (a malformed response). Tier 0 keys on the
        // fingerprint, so there is nothing to retrieve on — tier 1 would be the
        // place for those, and tier 1 is not built.
        let Some(fp) = rec.args_fingerprint.clone() else {
            return;
        };

        let count = self.step_counts.entry(rec.step_id.clone()).or_insert(0);
        if *count >= self.per_step_cap {
            return;
        }
        *count += 1;

        self.by_fp.entry(fp.clone()).or_default().push(CachedFailure {
            fingerprint: fp,
            step_id: rec.step_id.clone(),
            tool: rec.tool.clone(),
            code: rec.code.clone(),
            repair_hint: rec.repair_hint.clone(),
            seq,
        });
    }

    /// Mark an action as having since succeeded, suppressing its cached failures.
    pub fn note_success(&mut self, action: &Action) {
        self.superseded.insert(fingerprint(action));
    }

    /// The retrieval tier 0 exists for: the most recent non-superseded failure
    /// with this action's exact fingerprint.
    pub fn lookup(&self, action: &Action) -> Option<&CachedFailure> {
        if self.mode_off {
            return None;
        }
        let fp = fingerprint(action);
        if self.superseded.contains(&fp) {
            return None;
        }
        self.by_fp.get(&fp)?.last()
    }

    /// How many distinct failures are indexed. For the measurement rig.
    pub fn len(&self) -> usize {
        self.by_fp.values().map(|v| v.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Repeated-error rate: the fraction of `Error` events whose
/// `(step_id, args_fingerprint)` pair had already appeared in an earlier `Error`
/// event.
///
/// This is the primary metric of the on/off comparison (design doc §6). It is
/// computed from the event log alone, so it can be recomputed after the fact
/// from any recorded run and does not depend on the cache being enabled — which
/// is what makes an honest control arm possible.
///
/// Returns `None` when there are no error events at all, because 0/0 is not a
/// rate and reporting it as 0.0 would make a run that never failed look like a
/// run where the cache worked perfectly.
pub fn repeated_error_rate(events: &[Event]) -> Option<f64> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut total = 0usize;
    let mut repeats = 0usize;
    for ev in events {
        if let EventKind::Error(rec) = &ev.kind {
            let Some(fp) = &rec.args_fingerprint else {
                continue;
            };
            total += 1;
            let key = (rec.step_id.clone(), fp.clone());
            if !seen.insert(key) {
                repeats += 1;
            }
        }
    }
    if total == 0 {
        None
    } else {
        Some(repeats as f64 / total as f64)
    }
}

/// Max bytes of normalized emission that feed the parse-error hash (P0-16).
/// A model stuck in a loop often differs only in a long tail; hashing a bounded
/// prefix keeps the key cheap and makes "same start, runaway tail" count as the
/// same loop. Documented trade-off: two emissions identical for the first 512
/// bytes are treated as the same malformed text.
pub const PARSE_HASH_CAP: usize = 512;

/// Normalize a raw emission for loop detection: strip a trailing end-of-text
/// marker, trim, collapse every whitespace run to one space, cap the length.
pub fn normalize_emission(raw: &str) -> String {
    let t = raw.trim();
    let t = t.strip_suffix("[end of text]").unwrap_or(t);
    let mut out = String::new();
    for w in t.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
        if out.len() >= PARSE_HASH_CAP {
            break;
        }
    }
    if out.len() > PARSE_HASH_CAP {
        let mut cut = PARSE_HASH_CAP;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    out
}

/// Stable 64-bit FNV-1a of the normalized emission (std's hasher is not
/// guaranteed stable across releases; this key may be persisted in logs later).
pub fn emission_hash(raw: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in normalize_emission(raw).bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Repeated-parse-error rate (P0-16): over `ActionProposed` events whose
/// emission did not parse (`action == None`), the fraction whose
/// `(step_id, emission_hash)` was already seen. `repeated_error_rate` cannot
/// see these because an unparseable response has no args fingerprint.
/// `None` when no emission failed to parse.
pub fn repeated_parse_error_rate(events: &[Event]) -> Option<f64> {
    let mut seen: HashSet<(String, u64)> = HashSet::new();
    let mut total = 0usize;
    let mut repeats = 0usize;
    for ev in events {
        if let EventKind::ActionProposed { step_id, raw, action: None } = &ev.kind {
            total += 1;
            if !seen.insert((step_id.clone(), emission_hash(raw))) {
                repeats += 1;
            }
        }
    }
    if total == 0 {
        None
    } else {
        Some(repeats as f64 / total as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::parse_action;
    use crate::event::{Durability, EventLog};
    use crate::runbook::example_service_restart;
    use crate::validate::validate;

    fn act(s: &str) -> Action {
        parse_action(s).unwrap()
    }

    /// Produce a real ErrorRecord by actually failing validation, rather than
    /// hand-constructing one — so the test breaks if the validator stops
    /// populating the fields the cache retrieves on.
    fn real_error(step_idx: usize, raw: &str) -> (Action, ErrorRecord) {
        let rb = example_service_restart();
        let step = rb.step(step_idx).unwrap();
        let a = act(raw);
        let rej = validate(&rb, step_idx, &a).expect_err("fixture must fail validation");
        (
            a.clone(),
            ErrorRecord::from_reject(&step.id, &step.intent, Some(&a), &rej),
        )
    }

    #[test]
    fn tier0_retrieves_identical_fingerprint() {
        let (action, rec) = real_error(
            0,
            r#"{"tool":"file_read","args":{"path":"/etc/mpodol/../../etc/passwd"}}"#,
        );
        let mut c = FailureCache::new(CacheMode::Tier0);
        c.record_error(&rec, 1);

        let hit = c.lookup(&action).expect("identical action must retrieve");
        assert_eq!(hit.code, "path_outside_root");
        assert_eq!(hit.step_id, "read-config");
        assert!(hit.reminder().contains(".."), "reminder: {}", hit.reminder());
    }

    #[test]
    fn tier0_ignores_different_fingerprint() {
        let (_, rec) = real_error(
            0,
            r#"{"tool":"file_read","args":{"path":"/etc/mpodol/../../etc/passwd"}}"#,
        );
        let mut c = FailureCache::new(CacheMode::Tier0);
        c.record_error(&rec, 1);

        let different = act(r#"{"tool":"file_read","args":{"path":"/etc/mpodol/telemetry.conf"}}"#);
        assert!(
            c.lookup(&different).is_none(),
            "a different call must not retrieve another call's failure"
        );
    }

    #[test]
    fn tier0_supersession_suppresses_fixed_action() {
        // The failure mode this rule exists to prevent: warning the agent away
        // from the action that now works.
        let (action, rec) = real_error(
            1,
            r#"{"tool":"shell_exec","args":{"cmd":"systemctl restart x","timeout_ms":9999}}"#,
        );
        let mut c = FailureCache::new(CacheMode::Tier0);
        c.record_error(&rec, 1);
        assert!(c.lookup(&action).is_some());

        c.note_success(&action);
        assert!(
            c.lookup(&action).is_none(),
            "a fingerprint that later succeeded must not be retrieved"
        );
    }

    #[test]
    fn cache_off_retrieves_nothing() {
        let (action, rec) = real_error(
            0,
            r#"{"tool":"file_read","args":{"path":"/etc/mpodol/../../etc/passwd"}}"#,
        );
        let mut c = FailureCache::new(CacheMode::Off);
        c.record_error(&rec, 1);
        assert!(c.lookup(&action).is_none(), "off must mean off");
        // Still indexed, so flipping the flag does not need a rebuild — but
        // retrieval is suppressed, which is what the control arm requires.
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn incremental_matches_rebuild() {
        // The index-over-the-log property: replaying the log must produce the
        // same answers as having updated incrementally.
        let dir = std::env::temp_dir().join(format!("mpodol-fc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let _ = std::fs::remove_file(&path);

        let (bad, rec) = real_error(
            0,
            r#"{"tool":"file_read","args":{"path":"/etc/mpodol/../../etc/passwd"}}"#,
        );
        let good = act(r#"{"tool":"file_read","args":{"path":"/etc/mpodol/telemetry.conf"}}"#);

        let mut log = EventLog::open(&path, Durability::Sync).unwrap().0;
        let ev = log.append(EventKind::Error(rec.clone())).unwrap();
        log.append(EventKind::ActionExecuted {
            step_id: "read-config".into(),
            action: good.clone(),
        })
        .unwrap();

        let mut incremental = FailureCache::new(CacheMode::Tier0);
        incremental.record_error(&rec, ev.seq);
        incremental.note_success(&good);

        let replayed = EventLog::replay(&path).unwrap();
        let rebuilt = FailureCache::from_events(&replayed.events, CacheMode::Tier0);

        assert_eq!(incremental.len(), rebuilt.len());
        assert_eq!(
            incremental.lookup(&bad).map(|f| f.code.clone()),
            rebuilt.lookup(&bad).map(|f| f.code.clone())
        );
        assert!(rebuilt.lookup(&good).is_none());
    }

    #[test]
    fn errors_without_fingerprints_are_not_indexed() {
        // A response that never parsed into an Action has nothing tier 0 can key
        // on. Indexing it under a placeholder would make unrelated malformed
        // responses collide.
        let rec = ErrorRecord {
            step_id: "read-config".into(),
            step_intent: "x".into(),
            tool: None,
            code: "parse_error".into(),
            args_fingerprint: None,
            reason: "not valid JSON".into(),
            repair_hint: "Emit one JSON object.".into(),
        };
        let mut c = FailureCache::new(CacheMode::Tier0);
        c.record_error(&rec, 1);
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn per_step_cap_bounds_growth() {
        let mut c = FailureCache::new(CacheMode::Tier0).with_cap(3);
        for i in 0..10 {
            let rec = ErrorRecord {
                step_id: "s".into(),
                step_intent: "x".into(),
                tool: Some("file_read".into()),
                code: "path_outside_root".into(),
                args_fingerprint: Some(format!("{:016x}", i)),
                reason: "r".into(),
                repair_hint: "h".into(),
            };
            c.record_error(&rec, i);
        }
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn repeated_error_rate_counts_repeats_not_failures() {
        let dir = std::env::temp_dir().join(format!("mpodol-rer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let _ = std::fs::remove_file(&path);

        let (_, rec) = real_error(
            0,
            r#"{"tool":"file_read","args":{"path":"/etc/mpodol/../../etc/passwd"}}"#,
        );
        let (_, other) = real_error(
            0,
            r#"{"tool":"file_read","args":{"path":"/etc/shadow"}}"#,
        );

        let mut log = EventLog::open(&path, Durability::Sync).unwrap().0;
        log.append(EventKind::Error(rec.clone())).unwrap();
        log.append(EventKind::Error(other)).unwrap();
        log.append(EventKind::Error(rec)).unwrap(); // the repeat

        let events = EventLog::replay(&path).unwrap().events;
        let rate = repeated_error_rate(&events).unwrap();
        assert!((rate - 1.0 / 3.0).abs() < 1e-9, "rate was {}", rate);

        // 0/0 is not a rate.
        assert_eq!(repeated_error_rate(&[]), None);
    }

    #[test]
    fn normalization_collapses_whitespace_and_eot_marker() {
        assert_eq!(normalize_emission("  a \n b\t c [end of text]"), "a b c");
        assert_eq!(emission_hash("x  y"), emission_hash("x\ny [end of text]"));
        assert_ne!(emission_hash("x y"), emission_hash("x z"));
        let long = "a ".repeat(1000);
        assert!(normalize_emission(&long).len() <= PARSE_HASH_CAP);
    }
}
