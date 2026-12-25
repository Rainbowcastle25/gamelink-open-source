//! What happened to the games a host shares: who asked to join, who was let in
//! or removed, and when they played. The running host is the only writer. It
//! compares each valid configuration with the last one it saw, so changes from
//! the command line, the admin API, a text editor or a time when the host was
//! not running are all recorded the same way.
use crate::{
    requests::{Scope, Store},
    storage,
};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    path::Path,
    time::{Duration, Instant},
};

pub const FILE: &str = "activity.json";

/// Newest entries kept of each group. Strangers can only cause requests and
/// make the host dismiss them, so these share a group and can never push out
/// who was approved, removed or playing.
const GROUPS: usize = 3;
const GROUP_LIMIT: usize = 200;

/// When a device last played changes with every session. On its own that is
/// not worth a write to the disk each time.
const TIMES_INTERVAL: Duration = Duration::from_secs(60);

/// A device that starts another session this soon is still on the same visit.
const SAME_VISIT: TimeDelta = TimeDelta::minutes(5);

/// When each approved device last started to play, by game and public key.
pub type Sessions = BTreeMap<String, BTreeMap<String, DateTime<Utc>>>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Added,
    Removed,
    Rotated,
    Requested,
    Dismissed,
    Approved,
    Renamed,
    Revoked,
    Connected,
}

impl Kind {
    fn group(self) -> usize {
        match self {
            Kind::Requested | Kind::Dismissed => 0,
            Kind::Connected => 1,
            _ => 2,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub time: DateTime<Utc>,
    pub kind: Kind,
    pub game: String,
    pub game_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub public_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// The name before a rename.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub previous_label: String,
}

impl Entry {
    /// One sentence for the owner of the games.
    pub fn message(&self) -> String {
        let name = |label: &str, unnamed: &str| {
            if label.is_empty() {
                let key = self.public_key.trim_start_matches("nodekey:");
                format!("{unnamed} {}…", key.chars().take(12).collect::<String>())
            } else {
                label.to_owned()
            }
        };
        let (device, game) = (name(&self.label, "device"), &self.game_name);
        match self.kind {
            Kind::Added => format!("Started hosting {game}"),
            Kind::Removed => format!("Stopped hosting {game}"),
            Kind::Rotated => format!("Replaced the invitation for {game}"),
            Kind::Requested => format!("New request to join {game} from {device}"),
            Kind::Dismissed => format!("Dismissed the request to join {game} from {device}"),
            Kind::Approved => format!("Approved {device} for {game}"),
            Kind::Renamed => {
                let previous = name(&self.previous_label, "device");
                format!("Renamed {previous} to {device} on {game}")
            }
            Kind::Revoked => format!("Removed {device} from {game}"),
            Kind::Connected => {
                format!("{} started playing {game}", name(&self.label, "Device"))
            }
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_connected: Option<DateTime<Utc>>,
}

/// A game as it was when it was last compared.
#[derive(Clone, Default, Deserialize, Serialize)]
struct Game {
    name: String,
    /// One-way identifier of the invitation's identity. Empty until its keys
    /// could be read.
    identity: String,
    devices: BTreeMap<String, Device>,
    requested: BTreeMap<String, DateTime<Utc>>,
    dismissed: BTreeSet<String>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct History {
    /// Missing until the first comparison, which records nothing: what is
    /// already there did not just happen.
    games: Option<BTreeMap<String, Game>>,
    #[serde(deserialize_with = "known_entries")]
    entries: Vec<Entry>,
    #[serde(skip)]
    unsaved: bool,
    /// Only the time of a session changed.
    #[serde(skip)]
    unsaved_times: bool,
    #[serde(skip)]
    saved: Option<Instant>,
}

/// A later version may record kinds that this one does not know. They are left
/// out instead of losing the rest.
fn known_entries<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Vec<Entry>, D::Error> {
    let entries = Vec::<Value>::deserialize(decoder)?;
    let known = entries.into_iter().map(serde_json::from_value);
    Ok(known.filter_map(Result::ok).collect())
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or_default()
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

impl History {
    /// A damaged file is an empty history. A file that cannot be read right now
    /// is an error, because saving would replace it.
    pub fn load(path: &Path) -> Result<Self, String> {
        Self::read(path).map(Option::unwrap_or_default)
    }

    /// Like `load`, for the host that will save the file again. It keeps a copy
    /// of a damaged one.
    pub fn open(path: &Path) -> Result<Self, String> {
        let history = Self::read(path)?;
        if history.is_none() && path.is_file() {
            let _ = std::fs::rename(path, path.with_extension("damaged.json"));
        }
        Ok(history.unwrap_or_default())
    }

    fn read(path: &Path) -> Result<Option<Self>, String> {
        match storage::read_bounded(path) {
            Ok(data) => Ok(serde_json::from_slice(&data).ok()),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => Ok(None),
            Err(e) => Err(format!("read activity history: {e}")),
        }
    }

    /// Writes the file if there is a new entry, and at most once a minute if
    /// only the time of a session changed.
    pub fn save(&mut self, path: &Path) -> Result<(), String> {
        let due = |saved: Instant| saved.elapsed() >= TIMES_INTERVAL;
        if self.unsaved || (self.unsaved_times && self.saved.is_none_or(due)) {
            self.flush(path)
        } else {
            Ok(())
        }
    }

    /// Writes the file if anything changed, for a host that is about to stop.
    pub fn flush(&mut self, path: &Path) -> Result<(), String> {
        if self.unsaved || self.unsaved_times {
            let data = serde_json::to_vec(self).map_err(|_| "cannot encode activity history")?;
            storage::write_atomic(path, &data)?;
            self.unsaved = false;
            self.unsaved_times = false;
            self.saved = Some(Instant::now());
        }
        Ok(())
    }

    /// Records what changed since the last call. `games` must come from a valid
    /// configuration, because a missing game or device counts as removed.
    /// `scopes` holds the games that can currently receive join requests.
    pub fn observe(
        &mut self,
        games: &[Value],
        scopes: &BTreeMap<String, Scope>,
        requests: &Store,
        sessions: &Sessions,
        now: DateTime<Utc>,
    ) {
        let first = self.games.is_none();
        let mut known = self.games.take().unwrap_or_default();
        let mut new = Vec::new();

        known.retain(|id, game| {
            let kept = games.iter().any(|g| text(g, "id") == id);
            if !kept {
                connected(game, id, sessions.get(id), now, &mut new);
                new.push(entry(now, Kind::Removed, id, &game.name));
            }
            kept
        });

        let pending = requests.list(scopes, now);
        for config in games {
            let id = text(config, "id");
            let name = text(config, "name");
            let game = known.entry(id.to_owned()).or_insert_with(|| {
                new.push(entry(now, Kind::Added, id, name));
                self.unsaved = true;
                Game::default()
            });
            if game.name != name {
                game.name = name.to_owned();
                self.unsaved = true;
            }
            if let Some(scope) = scopes.get(id) {
                if game.identity != scope.identity {
                    if !game.identity.is_empty() {
                        new.push(entry(now, Kind::Rotated, id, name));
                    }
                    game.identity.clone_from(&scope.identity);
                    // Both belong to the invitation that was replaced.
                    game.requested.clear();
                    game.dismissed.clear();
                    self.unsaved = true;
                }
                self.unsaved |= requested(game, id, &pending, &mut new);
                let turned_away = requests.dismissed(id, &scope.identity);
                self.unsaved |= dismissed(game, id, turned_away, &mut new);
            }
            let sessions = sessions.get(id);
            // A device that was removed since the last call may have played
            // before that, and a new one only after it was approved.
            self.unsaved_times |= connected(game, id, sessions, now, &mut new);
            self.unsaved |= devices(game, config, now, &mut new);
            self.unsaved_times |= connected(game, id, sessions, now, &mut new);
        }

        self.games = Some(known);
        if !first {
            self.add(new);
        }
    }

    /// Records only who played, for a host whose configuration is unusable at
    /// the moment. That says nothing about who has access.
    pub fn observe_sessions(&mut self, sessions: &Sessions, now: DateTime<Utc>) {
        let mut new = Vec::new();
        for (id, game) in self.games.iter_mut().flatten() {
            self.unsaved_times |= connected(game, id, sessions.get(id), now, &mut new);
        }
        self.add(new);
    }

    fn add(&mut self, mut new: Vec<Entry>) {
        if new.is_empty() {
            return;
        }
        self.unsaved = true;
        self.entries.append(&mut new);
        let mut kept = [0; GROUPS];
        let mut keep: Vec<bool> = self
            .entries
            .iter()
            .rev()
            .map(|entry| {
                let count = &mut kept[entry.kind.group()];
                *count += 1;
                *count <= GROUP_LIMIT
            })
            .collect();
        self.entries.retain(|_| keep.pop().unwrap_or(true));
    }

    /// The newest entries of the chosen games, newest first. Each group is sure
    /// of a third of them, so that many requests cannot hide the others.
    pub fn newest(&self, limit: usize, include: impl Fn(&str) -> bool) -> Vec<&Entry> {
        let mut entries: Vec<_> = self
            .entries
            .iter()
            .rev()
            .filter(|entry| include(&entry.game))
            .collect();
        // Entries that were found late carry the time when they happened.
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.time));
        let mut seen = [0; GROUPS];
        let sure: Vec<bool> = entries
            .iter()
            .map(|entry| {
                let count = &mut seen[entry.kind.group()];
                *count += 1;
                *count <= limit / GROUPS
            })
            .collect();
        let mut others = limit - sure.iter().filter(|sure| **sure).count().min(limit);
        let mut sure = sure.into_iter();
        entries.retain(|_| {
            sure.next() == Some(true) || {
                let fits = others > 0;
                others -= usize::from(fits);
                fits
            }
        });
        entries
    }

    /// Leaves out a time that was recorded while the clock was ahead.
    pub fn last_connected(
        &self,
        game: &str,
        public_key: &str,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let devices = &self.games.as_ref()?.get(game)?.devices;
        let device = devices.get(&public_key.to_ascii_lowercase())?;
        device.last_connected.filter(|time| *time <= now)
    }
}

fn entry(time: DateTime<Utc>, kind: Kind, game: &str, game_name: &str) -> Entry {
    Entry {
        time,
        kind,
        game: game.to_owned(),
        game_name: game_name.to_owned(),
        public_key: String::new(),
        label: String::new(),
        previous_label: String::new(),
    }
}

fn device_entry(time: DateTime<Utc>, kind: Kind, id: &str, game: &Game, key: &str) -> Entry {
    Entry {
        public_key: key.to_owned(),
        label: game
            .devices
            .get(key)
            .map(|device| device.label.clone())
            .unwrap_or_default(),
        ..entry(time, kind, id, &game.name)
    }
}

fn requested(game: &mut Game, id: &str, pending: &[Value], new: &mut Vec<Entry>) -> bool {
    let current: BTreeMap<_, _> = pending
        .iter()
        .filter(|request| request["game"] == id)
        .filter_map(|request| {
            let time = text(request, "firstSeen").parse::<DateTime<Utc>>().ok()?;
            Some((text(request, "publicKey").to_owned(), time))
        })
        .collect();
    if current == game.requested {
        return false;
    }
    for (key, time) in &current {
        if game.requested.get(key) != Some(time) {
            new.push(device_entry(*time, Kind::Requested, id, game, key));
        }
    }
    game.requested = current;
    true
}

fn dismissed(
    game: &mut Game,
    id: &str,
    current: Option<&BTreeMap<String, DateTime<Utc>>>,
    new: &mut Vec<Entry>,
) -> bool {
    let mut changed = false;
    for (key, time) in current.into_iter().flatten() {
        if game.dismissed.insert(key.clone()) {
            new.push(device_entry(*time, Kind::Dismissed, id, game, key));
            changed = true;
        }
    }
    let known = game.dismissed.len();
    game.dismissed
        .retain(|key| current.is_some_and(|current| current.contains_key(key)));
    changed || game.dismissed.len() != known
}

fn devices(game: &mut Game, config: &Value, now: DateTime<Utc>, new: &mut Vec<Entry>) -> bool {
    let id = text(config, "id");
    let current: BTreeMap<_, _> = rows(&config["devices"])
        .iter()
        .map(|device| (text(device, "publicKey").to_ascii_lowercase(), device))
        .collect();
    let mut changed = false;
    let removed: Vec<_> = game
        .devices
        .keys()
        .filter(|key| !current.contains_key(*key))
        .cloned()
        .collect();
    for key in removed {
        new.push(device_entry(now, Kind::Revoked, id, game, &key));
        game.devices.remove(&key);
        changed = true;
    }
    for (key, device) in current {
        let label = text(device, "label");
        match game.devices.get_mut(&key) {
            Some(known) if known.label == label => {}
            Some(known) => {
                let previous_label = std::mem::replace(&mut known.label, label.to_owned());
                new.push(Entry {
                    previous_label,
                    ..device_entry(now, Kind::Renamed, id, game, &key)
                });
                changed = true;
            }
            None => {
                let known = Device {
                    label: label.to_owned(),
                    last_connected: None,
                };
                game.devices.insert(key.clone(), known);
                // It may have been approved while this host was not running.
                let approved = text(device, "approvedAt")
                    .parse::<DateTime<Utc>>()
                    .ok()
                    .filter(|time| *time <= now)
                    .unwrap_or(now);
                new.push(device_entry(approved, Kind::Approved, id, game, &key));
                changed = true;
            }
        }
    }
    changed
}

fn connected(
    game: &mut Game,
    id: &str,
    sessions: Option<&BTreeMap<String, DateTime<Utc>>>,
    now: DateTime<Utc>,
    new: &mut Vec<Entry>,
) -> bool {
    let mut changed = false;
    for (key, &time) in sessions.into_iter().flatten() {
        let Some(device) = game.devices.get_mut(key) else {
            continue; // not approved yet, or not any more
        };
        if time > now {
            continue; // the clock was set back during this session
        }
        // A time from when the clock was ahead must not hide new sessions.
        let last = device.last_connected.filter(|last| *last <= now);
        if last.is_some_and(|last| time <= last) {
            continue;
        }
        device.last_connected = Some(time);
        changed = true;
        if last.is_none_or(|last| time - last > SAME_VISIT) {
            new.push(device_entry(time, Kind::Connected, id, game, key));
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requests::Knock;
    use serde_json::json;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + seconds, 0).unwrap()
    }

    fn key(letter: &str) -> String {
        format!("nodekey:{}", letter.repeat(64))
    }

    fn game(id: &str, devices: &[(&str, &str)]) -> Value {
        let devices: Vec<_> = devices
            .iter()
            .map(|(letter, label)| {
                json!({"publicKey":key(letter),"label":label,"approvedAt":at(0).to_rfc3339()})
            })
            .collect();
        json!({"id":id,"name":format!("{id} name"),"devices":devices})
    }

    #[derive(Default)]
    struct Host {
        history: History,
        requests: Store,
        sessions: Sessions,
        identity: String,
    }

    impl Host {
        fn see(&mut self, games: &[Value], seconds: i64) {
            let scopes = self.scopes(games);
            // Every host tidies its requests before it compares.
            let (running, batches) = Default::default();
            self.requests
                .merge(&scopes, &running, batches, at(seconds))
                .unwrap();
            self.history
                .observe(games, &scopes, &self.requests, &self.sessions, at(seconds));
        }

        fn scopes(&self, games: &[Value]) -> BTreeMap<String, Scope> {
            let keys = json!({"privateKey":self.identity});
            games
                .iter()
                .map(|g| (text(g, "id").to_owned(), Scope::new(g, keys.clone())))
                .collect()
        }

        fn knock(&mut self, games: &[Value], letter: &str, seconds: i64) {
            let scopes = self.scopes(games);
            let running = scopes
                .iter()
                .map(|(id, scope)| (id.clone(), scope.identity.clone()))
                .collect();
            let knock: Knock = serde_json::from_value(json!({
                "publicKey":key(letter),"firstSeen":at(seconds),"lastSeen":at(seconds),"attempts":1
            }))
            .unwrap();
            let batches = BTreeMap::from([(text(&games[0], "id").to_owned(), vec![knock])]);
            self.requests
                .merge(&scopes, &running, batches, at(seconds))
                .unwrap();
        }

        fn play(&mut self, id: &str, letter: &str, seconds: i64) {
            let game = self.sessions.entry(id.to_owned()).or_default();
            game.insert(key(letter), at(seconds));
        }

        fn last(&self, id: &str, letter: &str, seconds: i64) -> Option<DateTime<Utc>> {
            self.history.last_connected(id, &key(letter), at(seconds))
        }

        /// Oldest first, as "kind label".
        fn log(&self) -> Vec<String> {
            let newest = self.history.newest(usize::MAX, |_| true);
            let line = |e: &&Entry| {
                format!("{} {}", json!(e.kind).as_str().unwrap(), e.label)
                    .trim_end()
                    .to_owned()
            };
            newest.iter().rev().map(line).collect()
        }
    }

    #[test]
    fn existing_games_and_devices_are_not_reported_as_new() {
        let mut host = Host::default();
        host.play("one", "a", -50);
        host.see(&[game("one", &[("a", "Sam")])], 1);
        assert!(host.log().is_empty());
        assert_eq!(host.last("one", "a", 1), Some(at(-50)));
        host.see(&[game("one", &[("a", "Sam")])], 2);
        assert!(host.log().is_empty());
    }

    #[test]
    fn every_way_to_change_access_is_recorded_once() {
        let mut host = Host::default();
        host.see(&[], 0);
        let empty = [game("one", &[])];
        host.see(&empty, 1);
        host.knock(&empty, "a", 2);
        host.see(&empty, 3);
        let approved = [game("one", &[("a", "Sam")])];
        host.see(&approved, 4);
        host.play("one", "a", 5);
        host.see(&approved, 6);
        let renamed = [game("one", &[("a", "Sam's PC")])];
        host.see(&renamed, 7);
        host.see(&empty, 8);
        host.see(&[], 9);
        for seconds in 10..13 {
            host.see(&[], seconds);
        }
        assert_eq!(
            host.log(),
            [
                // Approved while nobody watched, so it carries its own time.
                "approved Sam",
                "added",
                "requested",
                "connected Sam",
                "renamed Sam's PC",
                "revoked Sam's PC",
                "removed"
            ]
        );
        let entries = host.history.newest(usize::MAX, |_| true);
        assert_eq!(entries[2].previous_label, "Sam");
        assert_eq!(entries[1].public_key, key("a"));
        assert_eq!(entries[0].message(), "Stopped hosting one name");
        let mut played = entries[3].clone();
        assert_eq!(played.message(), "Sam started playing one name");
        played.label.clear();
        assert_eq!(
            played.message(),
            "Device aaaaaaaaaaaa… started playing one name"
        );
        assert_eq!(entries[2].message(), "Renamed Sam to Sam's PC on one name");
        assert_eq!(
            entries[4].message(),
            "New request to join one name from device aaaaaaaaaaaa…"
        );
        assert!(host.history.newest(9, |id| id != "one").is_empty());
        assert_eq!(host.history.newest(2, |_| true).len(), 2);
    }

    #[test]
    fn a_dismissed_or_repeated_request_is_recorded_once_until_rotation() {
        let mut host = Host::default();
        let games = [game("one", &[])];
        host.see(&games, 0);
        host.knock(&games, "b", 1);
        host.see(&games, 1);
        host.knock(&games, "b", 2);
        host.see(&games, 2);
        host.requests.dismiss("one", 1, at(3));
        host.see(&games, 3);
        host.see(&games, 4);
        assert_eq!(host.log(), ["requested", "dismissed"]);

        host.identity = "replaced".into();
        host.knock(&games, "b", 6);
        host.see(&games, 6);
        host.see(&games, 7);
        assert_eq!(
            host.log(),
            ["requested", "dismissed", "rotated", "requested"]
        );
    }

    #[test]
    fn a_paused_game_does_not_repeat_its_requests() {
        let mut host = Host::default();
        let games = [game("one", &[])];
        host.see(&games, 0);
        host.knock(&games, "b", 1);
        host.see(&games, 1);
        // Paused or expired games have no scope.
        let none = BTreeMap::new();
        host.history
            .observe(&games, &none, &host.requests, &host.sessions, at(2));
        host.see(&games, 3);
        assert_eq!(host.log(), ["requested"]);
    }

    #[test]
    fn reconnecting_continues_a_visit() {
        let mut host = Host::default();
        let games = [game("one", &[("a", "Sam")])];
        host.see(&games, 0);
        for seconds in [10, 200, 400, 600, 2000] {
            host.play("one", "a", seconds);
            host.see(&games, seconds);
            host.see(&games, seconds + 1);
        }
        host.play("one", "c", 2001); // not approved any more
        host.see(&games, 2002);
        let times: Vec<_> = host
            .history
            .newest(9, |_| true)
            .iter()
            .map(|entry| entry.time)
            .collect();
        assert_eq!(times, [at(2000), at(10)]);
        let upper = key("a").to_ascii_uppercase();
        let last = host.history.last_connected("one", &upper, at(2002));
        assert_eq!(last, Some(at(2000)));
    }

    #[test]
    fn strangers_cannot_hide_or_push_out_other_entries() {
        let mut host = Host::default();
        host.see(&[], 0);
        let games: Vec<_> = ["one", "two", "three", "four"]
            .map(|id| game(id, &[("a", "Sam")]))
            .into();
        host.see(&games, 1);
        // Strangers ask with ever new keys and the host turns each one away.
        for n in 0..300 {
            let stranger = format!("nodekey:{n:064x}");
            let one = &host.history.games.as_ref().unwrap()["one"];
            let at = at(10 + n);
            let asked = device_entry(at, Kind::Requested, "one", one, &stranger);
            let turned_away = device_entry(at, Kind::Dismissed, "one", one, &stranger);
            host.history.entries.extend([asked, turned_away]);
        }
        host.see(&[game("one", &[]), games[1].clone()], 1000);
        let kinds = |limit| {
            let mut count = BTreeMap::new();
            for entry in host.history.newest(limit, |_| true) {
                *count.entry(entry.kind.group()).or_insert(0) += 1;
            }
            count
        };
        // Four games and approvals, a removal and two games that are gone.
        assert_eq!(kinds(usize::MAX), [(0, GROUP_LIMIT), (2, 11)].into());
        // What the command line, the app and the admin API show.
        for limit in [50, 100] {
            assert_eq!(kinds(limit), [(0, limit - 11), (2, 11)].into());
        }
        assert_eq!(kinds(1).len(), 1);
        assert!(kinds(0).is_empty());
        let shown = host.history.newest(50, |_| true);
        assert!(shown.is_sorted_by(|a, b| a.time >= b.time));
    }

    #[test]
    fn a_clock_that_was_ahead_does_not_hide_later_sessions() {
        let mut host = Host::default();
        let games = [game("one", &[("a", "Sam")])];
        host.see(&games, 0);
        let year = 365 * 86_400;
        host.play("one", "a", year);
        host.see(&games, year);
        assert_eq!(host.log().len(), 1);
        // Corrected while the same session is still reported.
        host.history.unsaved_times = false;
        host.see(&games, 10);
        assert!(!host.history.unsaved_times);
        assert_eq!(host.last("one", "a", 10), None);
        host.play("one", "a", 20);
        host.see(&games, 21);
        assert_eq!(host.log().len(), 2);
        assert_eq!(host.last("one", "a", 21), Some(at(20)));
    }

    #[test]
    fn a_visit_that_ended_with_a_revocation_is_recorded() {
        let mut host = Host::default();
        let games = [game("one", &[("a", "Sam")])];
        host.see(&games, 0);
        host.play("one", "a", 1);
        host.see(&[game("one", &[])], 3);
        assert_eq!(host.log(), ["connected Sam", "revoked Sam"]);
    }

    #[test]
    fn a_visit_is_recorded_when_the_game_is_removed_or_the_configuration_breaks() {
        let mut host = Host::default();
        let games = [game("one", &[("a", "Sam")]), game("two", &[("a", "Sam")])];
        host.see(&games, 0);
        host.play("one", "a", 1);
        host.see(&games[1..], 2);
        assert_eq!(host.log(), ["connected Sam", "removed"]);

        host.play("two", "a", 3);
        host.play("two", "c", 3); // never approved
        host.history.observe_sessions(&host.sessions, at(4));
        host.history.observe_sessions(&host.sessions, at(5));
        assert_eq!(host.log(), ["connected Sam", "removed", "connected Sam"]);
        host.see(&games[1..], 6);
        assert_eq!(host.log().len(), 3);
    }

    /// The host could not save its requests while the invitation was replaced.
    #[test]
    fn dismissals_of_a_replaced_invitation_are_not_repeated() {
        let mut host = Host::default();
        let games = [game("one", &[])];
        host.see(&games, 0);
        host.knock(&games, "b", 1);
        host.requests.dismiss("one", 1, at(2));
        host.see(&games, 2);
        host.identity = "replaced".into();
        let scopes = host.scopes(&games);
        host.history
            .observe(&games, &scopes, &host.requests, &host.sessions, at(3));
        assert_eq!(host.log(), ["dismissed", "rotated"]);
    }

    #[test]
    fn session_times_alone_are_saved_at_most_once_a_minute() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let mut host = Host::default();
        let games = [game("one", &[("a", "Sam")])];
        host.see(&games, 0);
        host.play("one", "a", 1);
        host.see(&games, 1);
        host.history.save(&path).unwrap();
        let saved = |host: &Host| {
            let file = History::load(&path).unwrap();
            file.last_connected("one", &key("a"), at(99)) == host.last("one", "a", 99)
        };
        assert!(saved(&host), "a new entry is saved at once");
        host.play("one", "a", 30);
        host.see(&games, 30);
        host.history.save(&path).unwrap();
        assert!(!saved(&host), "a session that continues a visit can wait");
        host.history.saved = Some(Instant::now() - TIMES_INTERVAL);
        host.history.save(&path).unwrap();
        assert!(saved(&host));
        host.play("one", "a", 60);
        host.see(&games, 60);
        host.history.flush(&path).unwrap();
        assert!(saved(&host), "a host that stops saves everything");
    }

    #[test]
    fn entries_of_a_later_version_do_not_cost_the_others() {
        let mut host = Host::default();
        host.see(&[], 0);
        host.see(&[game("one", &[("a", "Sam")])], 1);
        let mut file = json!(host.history);
        file["entries"][0]["kind"] = json!("invented-later");
        let host = Host {
            history: serde_json::from_value(file).unwrap(),
            ..Host::default()
        };
        assert_eq!(host.log(), ["approved Sam"]);
        assert!(host.history.games.is_some());
    }

    #[test]
    fn history_survives_a_restart_and_a_damaged_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let mut host = Host {
            history: History::load(&path).unwrap(),
            ..Host::default()
        };
        // Someone who never hosts gets no file.
        host.see(&[], 0);
        host.history.save(&path).unwrap();
        assert!(!path.exists());

        host.see(&[game("one", &[("a", "Sam")])], 1);
        host.history.save(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let saved = std::fs::read(&path).unwrap();
        host.see(&[game("one", &[("a", "Sam")])], 2);
        assert!(!host.history.unsaved, "an idle host must not write");

        // Removed while the host was not running.
        host.history = History::load(&path).unwrap();
        host.see(&[game("one", &[])], 3);
        assert_eq!(host.log(), ["approved Sam", "added", "revoked Sam"]);

        std::fs::write(&path, &saved[..saved.len() / 2]).unwrap();
        assert!(History::load(&path).unwrap().entries.is_empty());
        assert!(path.exists(), "reading leaves a damaged file alone");
        host.history = History::open(&path).unwrap();
        host.see(&[game("one", &[])], 4);
        assert!(host.log().is_empty());
        host.history.save(&path).unwrap();
        let copy = std::fs::read(dir.path().join("activity.damaged.json")).unwrap();
        assert_eq!(copy, saved[..saved.len() / 2]);
        assert!(History::load(dir.path()).is_err());
    }
}
