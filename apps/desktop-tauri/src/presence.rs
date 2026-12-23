//! In-memory observations and rate limits for opt-in desktop notifications.
use std::{
    collections::{BTreeMap, VecDeque},
    hash::{BuildHasher, RandomState},
    time::{Duration, Instant},
};

const SERVER_COOLDOWN: Duration = Duration::from_secs(600);
const NOTICE_SPACING: Duration = Duration::from_secs(15);
const PROBE_SPACING: Duration = Duration::from_secs(2);
/// Anyone who knows a game's address can ask to join with any number of keys.
const REQUEST_SPACING: Duration = Duration::from_secs(600);

/// Decides when to tell the host about devices that ask to join.
#[derive(Default)]
pub struct RequestNotices {
    enabled: bool,
    seen: u64,
    last: Option<Instant>,
}

impl RequestNotices {
    /// `newest` is the latest request the host can already see in the app.
    pub fn set_enabled(&mut self, enabled: bool, newest: u64) {
        if enabled && !self.enabled {
            self.seen = newest;
        }
        self.enabled = enabled;
    }

    /// Whether to notify now. A request that comes too soon after the last
    /// notification is announced later, if it is still waiting then.
    pub fn take(&mut self, now: Instant, newest: u64) -> bool {
        let due = self
            .last
            .is_none_or(|last| now.duration_since(last) >= REQUEST_SPACING);
        if !self.enabled || newest <= self.seen || !due {
            return false;
        }
        self.seen = newest;
        self.last = Some(now);
        true
    }
}

#[derive(Default)]
struct Observation {
    online: Option<bool>,
    last_notice: Option<Instant>,
}

/// One pass over the saved servers.
#[derive(Default)]
struct Round {
    failed: Vec<String>,
    /// Something answered, so this PC was online.
    answered: bool,
    network_down: bool,
}

#[derive(Default)]
pub struct Presence {
    round: Round,
    /// Nothing answered in the previous round, which was not believed.
    doubted: bool,
    next_round: Option<Instant>,
    next_probe: Option<Instant>,
    pending: VecDeque<String>,
    observed: BTreeMap<String, Observation>,
    notices: VecDeque<String>,
    last_notice: Option<Instant>,
    pub active: Option<(String, u64)>,
}

impl Presence {
    pub fn set_enabled(&mut self, enabled: bool, now: Instant) -> Option<(String, u64)> {
        if !enabled {
            let active = self.active.take();
            *self = Self::default();
            return active;
        }
        self.next_round.get_or_insert_with(|| now + interval());
        None
    }

    /// Records one result of the current round. `online` is None if the check
    /// says nothing about the server. If nothing answered it is unclear whether
    /// the server or this PC is offline, until another server answers.
    pub fn probed(&mut self, id: &str, online: Option<bool>, answered: bool, now: Instant) {
        self.round.answered |= answered;
        match online {
            Some(false) if !self.round.answered => self.round.failed.push(id.into()),
            Some(online) => self.observe(id, online, now),
            None if !answered => self.round.network_down = true,
            None => {}
        }
        if self.round.answered {
            for id in std::mem::take(&mut self.round.failed) {
                self.observe(&id, false, now);
            }
        }
        if self.pending.is_empty() {
            self.finish_round(now);
        }
    }

    /// Several servers that vanish at once usually mean that this PC was
    /// offline. Believe it when it happens twice in a row.
    fn finish_round(&mut self, now: Instant) {
        let round = std::mem::take(&mut self.round);
        if round.network_down || (round.failed.is_empty() && !round.answered) {
            return;
        }
        let doubt = round.failed.len() > 1 && !self.doubted;
        self.doubted = doubt;
        if !doubt {
            for id in round.failed {
                self.observe(&id, false, now);
            }
        }
    }

    pub fn schedule<'a>(&mut self, now: Instant, ids: impl Iterator<Item = &'a str>) {
        if self.next_round.is_some_and(|due| now >= due) && self.pending.is_empty() {
            self.finish_round(now);
            self.next_round = Some(now + interval());
            self.pending.extend(ids.map(str::to_owned));
        }
    }

    pub fn next_probe(&mut self, now: Instant) -> Option<String> {
        if self.next_probe.is_some_and(|due| now < due) {
            return None;
        }
        let id = self.pending.pop_front()?;
        self.next_probe = Some(now + PROBE_SPACING);
        Some(id)
    }

    /// Skips the pause between two probes.
    #[cfg(test)]
    pub fn hurry(&mut self) {
        self.next_probe = None;
    }

    pub fn observe(&mut self, id: &str, online: bool, now: Instant) {
        if self.next_round.is_none() {
            return;
        }
        let observed = self.observed.entry(id.into()).or_default();
        if online
            && observed.online == Some(false)
            && observed
                .last_notice
                .is_none_or(|last| now.duration_since(last) >= SERVER_COOLDOWN)
        {
            self.notices.push_back(id.into());
        } else if !online {
            self.notices.retain(|queued| queued != id);
        }
        observed.online = Some(online);
    }

    pub fn take_notice(&mut self, now: Instant) -> Option<String> {
        if self
            .last_notice
            .is_some_and(|last| now.duration_since(last) < NOTICE_SPACING)
        {
            return None;
        }
        let id = self.notices.pop_front()?;
        self.last_notice = Some(now);
        self.observed.get_mut(&id).unwrap().last_notice = Some(now);
        Some(id)
    }

    pub fn remove(&mut self, id: &str) {
        self.pending.retain(|queued| queued != id);
        self.notices.retain(|queued| queued != id);
        self.round.failed.retain(|queued| queued != id);
        self.observed.remove(id);
    }
}

fn interval() -> Duration {
    Duration::from_secs(105 + RandomState::new().hash_one(0) % 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baselines_transitions_and_both_rate_limits() {
        let start = Instant::now();
        let mut presence = Presence::default();
        presence.observe("a", false, start);
        presence.set_enabled(true, start);
        presence.observe("a", true, start);
        assert_eq!(presence.take_notice(start), None);
        for id in ["a", "b"] {
            presence.observe(id, false, start);
            presence.observe(id, true, start);
            presence.observe(id, true, start);
        }
        assert_eq!(presence.take_notice(start).as_deref(), Some("a"));
        assert_eq!(presence.take_notice(start), None);
        let later = start + NOTICE_SPACING;
        assert_eq!(presence.take_notice(later).as_deref(), Some("b"));
        presence.observe("a", false, later);
        presence.observe("a", true, later);
        assert_eq!(presence.take_notice(start + SERVER_COOLDOWN), None);
        let later = start + SERVER_COOLDOWN;
        presence.observe("a", false, later);
        presence.observe("a", true, later);
        assert_eq!(presence.take_notice(later).as_deref(), Some("a"));
    }

    /// Runs rounds of (server, online) results and returns the notices.
    fn rounds(rounds: &[&[(&str, Option<bool>)]]) -> Vec<String> {
        let mut now = Instant::now();
        let mut presence = Presence::default();
        presence.set_enabled(true, now);
        let mut notices = vec![];
        for round in rounds {
            now += Duration::from_secs(135);
            presence.schedule(now, round.iter().map(|(id, _)| *id));
            for &(id, online) in *round {
                presence.pending.pop_front();
                presence.probed(id, online, online == Some(true), now);
            }
            while let Some(id) = presence.take_notice(now) {
                notices.push(id);
                now += NOTICE_SPACING;
            }
        }
        notices
    }

    #[test]
    fn an_outage_of_this_pc_is_not_news_about_the_servers() {
        const UP: Option<bool> = Some(true);
        const DOWN: Option<bool> = Some(false);
        let (up, down) = ([("a", UP), ("b", UP)], [("a", DOWN), ("b", DOWN)]);
        assert!(rounds(&[&up, &down, &up]).is_empty());
        assert!(rounds(&[&down, &up]).is_empty());
        // No relay could be looked up, or that happened halfway through.
        assert!(rounds(&[&[("a", UP)], &[("a", None)], &[("a", UP)]]).is_empty());
        assert!(rounds(&[&up, &[("a", DOWN), ("b", None)], &up]).is_empty());
        // Real changes, also when every server is really off for a while.
        assert_eq!(rounds(&[&[("a", DOWN)], &[("a", UP)]]), ["a"]);
        assert_eq!(rounds(&[&up, &[("a", DOWN), ("b", UP)], &up]), ["a"]);
        assert_eq!(rounds(&[&up, &[("b", UP), ("a", DOWN)], &up]), ["a"]);
        assert_eq!(rounds(&[&down, &down, &up]), ["a", "b"]);
    }

    #[test]
    fn join_requests_are_announced_once_and_never_flood_the_host() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut notices = RequestNotices::default();
        assert!(!notices.take(start, 1), "off by default");
        notices.set_enabled(true, 1);
        assert!(!notices.take(start, 1), "already visible when turned on");
        assert!(!notices.take(start, 0), "nobody is waiting");
        assert!(notices.take(start, 2));
        assert!(!notices.take(at(1), 2));
        let shown = (1..3600).filter(|&s| notices.take(at(s), 2 + s)).count();
        assert_eq!(shown, 5, "a stranger with a new key every second");
        // A friend who asked in between is announced when that is due.
        assert!(!notices.take(at(3500), 9000));
        assert!(notices.take(at(3600), 9000));
        assert!(!notices.take(at(9000), 9000));
        notices.set_enabled(false, 9000);
        assert!(!notices.take(at(9000), 9001));
    }

    #[test]
    fn disabling_forgets_pending_work_and_returns_owned_probe() {
        let start = Instant::now();
        let mut presence = Presence::default();
        presence.set_enabled(true, start);
        presence.schedule(start, ["a", "b"].into_iter());
        assert_eq!(presence.next_probe(start), None);
        let due = start + Duration::from_secs(135);
        presence.schedule(due, ["a", "b"].into_iter());
        assert_eq!(presence.next_probe(due).as_deref(), Some("a"));
        assert_eq!(presence.next_probe(due), None);
        presence.active = Some(("a".into(), 42));
        assert_eq!(presence.set_enabled(false, due), Some(("a".into(), 42)));
        assert_eq!(presence.next_probe(due + PROBE_SPACING), None);
    }
}
