//! Desktop adapter for the shared host config and supervisor.
use crate::bridge;
use gamelink_core::{
    config,
    history::{self, Entry, History, Sessions},
    pure,
    requests::{Scope, Store},
    storage,
    supervisor::{self, Effect, Event, State},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, String>;
type Connections = BTreeMap<String, BTreeMap<String, String>>;
type Scopes = BTreeMap<String, Scope>;
const LAN_ORIGIN: &str = "desktop-minecraft-lan";
const REQUESTS_FILE: &str = "requests.json";
const CONNECTIONS_INTERVAL: Duration = Duration::from_secs(60);
/// How long running games survive a configuration file that has not changed but
/// cannot be read, for example while a virus scanner or backup holds it open.
const READ_GRACE: Duration = Duration::from_secs(10);
const INVALID: &str = "Desktop hosting stopped because its configuration is invalid";
const NOT_STARTED: &str = "The game is saved, but its tunnel did not start, so friends cannot join yet. GameLink keeps trying.";
const EXPIRED: &str = "The game is saved, but its invitation has expired. Replace it in People so that friends can join.";
const UNREADABLE: &str = "Hosting stopped because GameLink could not read agent.json in its hosting folder. Another program may be using the file. GameLink keeps trying.";

#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct LanWorld {
    name: String,
    port: u16,
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or_default()
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn destination(port: u16) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)
}

fn is_lan(game: &Value) -> bool {
    game["origin"] == LAN_ORIGIN
}

fn desktop_game_type(game: &str) -> Result<()> {
    if matches!(
        game,
        "minecraft-java" | "minecraft-bedrock" | "factorio" | "custom"
    ) {
        Ok(())
    } else {
        Err("Choose a supported game".into())
    }
}

/// Identifies one saved version of a file. Every save replaces the file, so
/// the same stamp means the same content.
type Stamp = (SystemTime, u64, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let file_id = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let file_id = 0;
    Some((meta.modified().ok()?, meta.len(), file_id))
}

struct Loaded {
    games: Value,
    /// The file could not be read. These are the games from its last read:
    /// enough to keep what is running, never to start or allow anything.
    stale: bool,
}

struct LastRead {
    stamp: Stamp,
    games: Value,
    failing_since: Option<Instant>,
}

struct GameKeys {
    stamp: Stamp,
    keys: Value,
    fingerprint: Option<String>,
}

struct Observed {
    event: Event,
    games: Value,
    lan_live: BTreeSet<String>,
    stale: bool,
    /// Why nothing may run.
    failure: Option<&'static str>,
}

/// Devices that wait for approval on any game.
#[derive(Default)]
pub struct JoinRequests {
    pub count: usize,
    /// The highest request ID. Later requests have higher ones.
    pub newest: u64,
    /// The game's name, if they are all for the same one.
    pub game: Option<String>,
}

pub struct Hosting {
    dir: PathBuf,
    state: State,
    games: Value,
    statuses: BTreeMap<String, Value>,
    clock: Instant,
    next_poll: Instant,
    lan_deadline: Option<Instant>,
    lan_open: bool,
    // Host-confirmed LAN shares and the IDs that were live at reconciliation.
    lan_ports: BTreeMap<String, u16>,
    lan_live: BTreeSet<String>,
    connections: Connections,
    connections_dirty: bool,
    connections_saved: Option<Instant>,
    last_read: Option<LastRead>,
    game_keys: BTreeMap<String, GameKeys>,
    requests: Store,
    scopes: Scopes,
    running_identities: BTreeMap<String, String>,
    /// When a friend last arrived at a game that did not answer.
    dial_failures: BTreeMap<String, String>,
    history: Option<History>,
    issue: Option<String>,
}

impl Hosting {
    pub fn new(dir: PathBuf) -> Self {
        let clock = Instant::now();
        let connections = storage::read_bounded(&dir.join("connections.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default();
        // Pending requests stay in memory; dismissals last until rotation.
        let requests = storage::read_bounded(&dir.join(REQUESTS_FILE))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default();
        Self {
            dir,
            state: State::default(),
            games: json!([]),
            statuses: BTreeMap::new(),
            clock,
            next_poll: clock,
            lan_deadline: None,
            lan_open: false,
            lan_ports: BTreeMap::new(),
            lan_live: BTreeSet::new(),
            connections,
            connections_dirty: false,
            connections_saved: None,
            last_read: None,
            game_keys: BTreeMap::new(),
            requests,
            scopes: Scopes::new(),
            running_identities: BTreeMap::new(),
            dial_failures: BTreeMap::new(),
            history: None,
            issue: None,
        }
    }

    /// Whether an approved friend can be playing on a game hosted here.
    pub fn serving(&self) -> bool {
        self.statuses.values().any(|s| s["state"] == "serving")
    }

    pub fn join_requests(&self) -> JoinRequests {
        let waiting = self.requests.list(&self.scopes, chrono::Utc::now());
        let first = waiting.first().map(|request| text(request, "game"));
        let one_game = waiting.iter().all(|r| Some(text(r, "game")) == first);
        JoinRequests {
            count: waiting.len(),
            newest: waiting
                .iter()
                .filter_map(|r| r["id"].as_u64())
                .max()
                .unwrap_or(0),
            game: first
                .filter(|_| one_game)
                .and_then(|id| self.game(id).ok())
                .map(|game| text(game, "name").to_owned()),
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.join("agent.json")
    }

    fn now_ns(&self) -> i64 {
        self.clock.elapsed().as_nanos().min(i64::MAX as u128) as i64
    }

    pub fn pump(&mut self) {
        let now = Instant::now();
        if self.lan_deadline.is_some_and(|deadline| deadline <= now) {
            self.lan_deadline = None;
            self.close_idle_lan();
        }
        if now >= self.next_poll {
            self.refresh();
        }
    }

    #[cfg(test)]
    pub fn poll_now(&mut self) {
        self.next_poll = Instant::now();
    }

    fn refresh(&mut self) {
        self.next_poll = Instant::now() + Duration::from_secs(1);
        self.issue = self.reconcile().err();
    }

    fn keys_path(&self, id: &str) -> PathBuf {
        self.dir.join("keys").join(format!("{id}.json"))
    }

    fn keys(&mut self, id: &str) -> Result<Value> {
        let path = self.keys_path(id);
        let before = stamp(&path);
        if let Some(cached) = self.game_keys.get(id) {
            if before == Some(cached.stamp) {
                return Ok(cached.keys.clone());
            }
            self.game_keys.remove(id);
        }
        let value = config::dispatch(
            "config.keys_load",
            json!({"path":path,"id":id,"sealed":true}),
        )?;
        if value["missing"] == true {
            return Err("game keys are missing".into());
        }
        let keys = value["keys"].clone();
        if let Some(stamp) = before.filter(|_| before == stamp(&path)) {
            let cached = GameKeys {
                stamp,
                keys: keys.clone(),
                fingerprint: None,
            };
            self.game_keys.insert(id.to_owned(), cached);
        }
        Ok(keys)
    }

    fn fingerprint(&mut self, id: &str) -> Option<String> {
        let keys = self.keys(id).ok()?;
        let cached = self.game_keys.get_mut(id);
        if let Some(known) = cached.as_ref().and_then(|c| c.fingerprint.clone()) {
            return Some(known);
        }
        let key = bridge::call(json!({"method":"host_public_key","keys":keys})).ok()?;
        let fingerprint = key
            .as_str()
            .map(gamelink_core::requests::server_fingerprint);
        if let Some(cached) = cached {
            cached.fingerprint.clone_from(&fingerprint);
        }
        fingerprint
    }

    fn load_games(&mut self) -> std::result::Result<Loaded, &'static str> {
        let path = self.path();
        let before = stamp(&path);
        let error = match storage::read_bounded(&path) {
            Ok(data) => {
                self.last_read = None;
                let games = config::dispatch(
                    "config.agent_decode",
                    json!({"path":path,"data":String::from_utf8_lossy(&data)}),
                )
                .map_err(|_| INVALID)?["games"]
                    .clone();
                if let Some(stamp) = before.filter(|_| before == stamp(&path)) {
                    self.last_read = Some(LastRead {
                        stamp,
                        games: games.clone(),
                        failing_since: None,
                    });
                }
                return Ok(Loaded {
                    games,
                    stale: false,
                });
            }
            Err(error) => error,
        };
        let failure = match error.kind() {
            ErrorKind::NotFound => {
                self.last_read = None;
                return Ok(Loaded {
                    games: json!([]),
                    stale: false,
                });
            }
            ErrorKind::InvalidData => INVALID,
            _ => UNREADABLE,
        };
        // Only a file that is certainly unchanged gets a grace period: a new
        // version could contain a revocation.
        self.last_read = self
            .last_read
            .take()
            .filter(|last| failure == UNREADABLE && before == Some(last.stamp));
        if let Some(last) = &mut self.last_read {
            if last
                .failing_since
                .get_or_insert_with(Instant::now)
                .elapsed()
                < READ_GRACE
            {
                return Ok(Loaded {
                    games: last.games.clone(),
                    stale: true,
                });
            }
        }
        Err(failure)
    }

    fn observe(&mut self, games: &Value, lan_live: &BTreeSet<String>) -> Result<(Event, Scopes)> {
        if rows(games).len() > 32 {
            return Err("Too many hosted games".into());
        }
        let mut ids = BTreeSet::new();
        let mut observed = Vec::new();
        let mut scopes = Scopes::new();
        for game in rows(games) {
            let id = text(game, "id");
            pure::dispatch("security.slug", json!({"text":id}))?;
            desktop_game_type(text(game, "type"))?;
            pure::dispatch(
                "games.check",
                json!({"game":game["type"],"proto":game["protocol"]}),
            )?;
            if !ids.insert(id) {
                return Err("duplicate hosted game ID".into());
            }
            let dest: SocketAddrV4 = text(game, "dest")
                .parse()
                .map_err(|_| "invalid hosted destination")?;
            if *dest.ip() != Ipv4Addr::LOCALHOST
                || dest.port() == 0
                || !game["consoleBridge"].is_null()
                || !game["bedrock"].is_null()
            {
                return Err("desktop games require a single 127.0.0.1 destination".into());
            }
            let mt = stamp(&self.keys_path(id))
                .and_then(|(modified, ..)| modified.duration_since(UNIX_EPOCH).ok())
                .map(|t| t.as_nanos().min(i64::MAX as u128) as i64)
                .unwrap_or(0);
            let mut approved_error = None;
            if rows(&game["devices"]).len() > 256 {
                return Err("Too many devices for a hosted game".into());
            }
            for device in rows(&game["devices"]) {
                if pure::dispatch("identity.public_key", json!({"text":device["publicKey"]}))
                    .is_err()
                {
                    approved_error = Some("A device has an invalid public key");
                    break;
                }
            }
            let mut observed_game = game.clone();
            if is_lan(game) && !lan_live.contains(id) {
                observed_game["disabled"] = json!(true);
            }
            let enabled = observed_game["disabled"] != true && approved_error.is_none();
            let mut observation = json!({
                "game":observed_game,"keyMtimeNs":mt,"approvedError":approved_error,"knockEnabled":true
            });
            if enabled {
                match self.keys(id) {
                    Ok(keys) => {
                        let expired = pure::check_invite_expiry(&keys["expiresAt"]).is_err();
                        let scope = Scope::new(game, keys);
                        observation["expired"] = json!(expired);
                        let mut fingerprint =
                            format!("{}|{}", scope.identity, text(&scope.keys, "expiresAt"));
                        // The running tunnel's dial guard also depends on the LAN name.
                        if is_lan(game) {
                            fingerprint.push_str("|lan=");
                            fingerprint.push_str(text(game, "name"));
                        }
                        observation["keyIdentity"] = json!(fingerprint);
                        if !expired {
                            scopes.insert(id.to_owned(), scope);
                        }
                    }
                    Err(_) => {
                        observation["approvedError"] = json!("Could not unlock this game's keys")
                    }
                }
            }
            observed.push(observation);
        }
        self.game_keys.retain(|id, _| ids.contains(id.as_str()));
        let event = serde_json::from_value(
            json!({"type":"observe","games":observed,"nowNs":self.now_ns()}),
        )
        .map_err(|_| "invalid desktop hosting configuration")?;
        Ok((event, scopes))
    }

    fn observe_config(
        &mut self,
        loaded: std::result::Result<Loaded, &'static str>,
        worlds: &BTreeSet<LanWorld>,
    ) -> Observed {
        let observed = loaded.and_then(|Loaded { games, stale }| {
            let lan_live = self.live_lan(&games, worlds);
            let (event, scopes) = self.observe(&games, &lan_live).map_err(|_| INVALID)?;
            self.scopes = scopes;
            Ok(Observed {
                event,
                games,
                lan_live,
                stale,
                failure: None,
            })
        });
        observed.unwrap_or_else(|failure| {
            self.scopes = Scopes::new();
            Observed {
                event: Event::InvalidConfig {
                    cause: "invalid desktop hosting configuration".into(),
                },
                games: Value::Null,
                lan_live: BTreeSet::new(),
                stale: false,
                failure: Some(failure),
            }
        })
    }

    fn reconcile(&mut self) -> Result<()> {
        let loaded = self.load_games();
        // Without a readable configuration nothing runs, but a shared LAN world
        // is remembered: it resumes if the next version still allows it.
        let worlds = match &loaded {
            Ok(loaded) => self.observe_lan(&loaded.games),
            Err(_) => BTreeSet::new(),
        };
        let mut seen = self.observe_config(loaded, &worlds);
        // Collect before closing a generation, keeping requests for the same
        // identity across approval, revocation and destination changes.
        let sampled = self.sample_peers();
        let mut change = supervisor::reduce(self.state.clone(), seen.event)?;
        loop {
            if !change.has_grants() {
                self.stop_generations(&change.effects)?;
                self.state.adopt(change.state, &change.effects);
                break;
            }
            let lock = if seen.stale {
                None
            } else {
                config::try_lock_mutations(&self.dir)?
            };
            let Some(lock) = lock else {
                self.stop_generations(&change.effects)?;
                self.save_connections();
                return sampled;
            };
            let loaded = self.load_games();
            seen = self.observe_config(loaded, &worlds);
            change = supervisor::reduce(self.state.clone(), seen.event)?;
            if seen.stale || !change.has_grants() {
                drop(lock);
                continue;
            }
            if change.has_stops() {
                // Close all old generations before replanning any grants.
                drop(lock);
                self.stop_generations(&change.effects)?;
            } else {
                self.state = change.state;
                let followups = self.apply_grants(change.effects, &seen.games)?;
                drop(lock);
                if !self.stop_generations(&followups)? {
                    break;
                }
            }
            let loaded = self.load_games();
            seen = self.observe_config(loaded, &worlds);
            change = supervisor::reduce(self.state.clone(), seen.event)?;
        }
        let current = supervisor::reduce(self.state.clone(), Event::Commit)?;
        self.state = current.state;
        self.statuses = current
            .games
            .into_iter()
            .map(|status| {
                let status = json!(status);
                (text(&status, "id").to_owned(), status)
            })
            .collect();
        if let Some(failure) = seen.failure {
            return Err(failure.into());
        }
        self.games = seen.games;
        self.lan_live = seen.lan_live;
        // Saving forgets devices that were removed a moment ago.
        let sessions = self.sessions();
        self.save_connections();
        if !seen.stale {
            self.record_history(&sessions, true, false);
        }
        sampled
    }

    fn sessions(&self) -> Sessions {
        let games = self.connections.iter().map(|(id, peers)| {
            let times = peers
                .iter()
                .filter_map(|(key, time)| Some((key.clone(), time.parse().ok()?)));
            (id.clone(), times.collect())
        });
        games.collect()
    }

    /// Only informs the host, so a problem with the file is tried again on the
    /// next pass and never affects a game. Until then the app shows the entries
    /// that it could not save. With an unusable configuration it must not
    /// `compare`, because that would count every game as removed.
    fn record_history(&mut self, sessions: &Sessions, compare: bool, stopping: bool) {
        let path = self.dir.join(history::FILE);
        if self.history.is_none() {
            self.history = History::open(&path).ok();
        }
        let Some(history) = &mut self.history else {
            return;
        };
        let now = chrono::Utc::now();
        if compare {
            let games = rows(&self.games);
            history.observe(games, &self.scopes, &self.requests, sessions, now);
        } else {
            history.observe_sessions(sessions, now);
        }
        let _ = if stopping {
            history.flush(&path)
        } else {
            history.save(&path)
        };
    }

    fn activity(&self) -> Value {
        let entries = self.history.iter().flat_map(|h| h.newest(100, |_| true));
        entries.map(activity_view).collect()
    }

    fn apply_grants(&mut self, effects: Vec<Effect>, games: &Value) -> Result<Vec<Effect>> {
        let mut followups = Vec::new();
        for effect in effects {
            let completed = match effect {
                Effect::Start { id, generation } => {
                    let error = self.start(games, &id, generation).err();
                    Event::StartCompleted {
                        id,
                        generation,
                        error,
                        now_ns: self.now_ns(),
                    }
                }
                Effect::Allow {
                    id,
                    generation,
                    approved,
                } => {
                    let error = bridge::call(
                        json!({"method":"host_allow","id":id,"generation":generation,"approved":approved}),
                    )
                    .err();
                    Event::AllowCompleted {
                        id,
                        generation,
                        error,
                    }
                }
                Effect::Stop { .. } | Effect::Revoke { .. } | Effect::Log { .. } => continue,
            };
            followups.extend(self.state.complete_grant(completed)?);
        }
        Ok(followups)
    }

    fn stop_generations(&mut self, effects: &[Effect]) -> Result<bool> {
        let mut stopped = false;
        for effect in effects {
            let (id, generation) = match effect {
                Effect::Stop { id, generation } => (id, generation),
                Effect::Revoke {
                    id,
                    generation,
                    revoked,
                } => {
                    let request = json!({"method":"host_revoke","id":id,"generation":generation,"approved":revoked});
                    if bridge::call(request).is_ok() {
                        self.state.record_revoke(id, *generation, revoked);
                        stopped = true;
                        continue;
                    }
                    // Could not end one device's access alone: stop the game.
                    // It restarts with the remaining devices.
                    (id, generation)
                }
                _ => continue,
            };
            let peers =
                bridge::call(json!({"method":"host_stop","id":id,"generation":generation}))?;
            self.record_connections(id, &peers["connected"]);
            self.running_identities.remove(id);
            self.dial_failures.remove(id);
            self.state.record_stop(id, *generation);
            self.connections_saved = None;
            stopped = true;
        }
        Ok(stopped)
    }

    pub fn shutdown(&mut self) -> Result<()> {
        self.state = State::default();
        // Ending a busy game's sessions takes seconds, so end them all at once.
        let stopped = bridge::call(json!({"method":"host_stop_all"}));
        if let Ok(games) = &stopped {
            for (id, peers) in games.as_object().into_iter().flatten() {
                self.record_connections(id, &peers["connected"]);
            }
        }
        self.running_identities.clear();
        self.connections_saved = None;
        let sessions = self.sessions();
        self.save_connections();
        if self.history.is_some() {
            self.record_history(&sessions, self.issue.is_none(), true);
        }
        stopped.map(|_| ())
    }

    fn start(&mut self, games: &Value, id: &str, generation: u64) -> Result<()> {
        let scope = self.scopes.get(id).ok_or("Game identity is unavailable")?;
        let game = rows(games)
            .iter()
            .find(|g| g["id"] == id)
            .ok_or("Hosted game was removed")?;
        let approved: Vec<_> = rows(&game["devices"])
            .iter()
            .map(|d| &d["publicKey"])
            .collect();
        let mut request = json!({
            "method":"host_start","id":id,"generation":generation,"keys":scope.keys,"approved":approved,
            "game":{"type":game["type"],"protocol":game["protocol"],"tunnelPort":game["tunnelPort"],"dest":game["dest"]}
        });
        if is_lan(game) {
            request["game"]["lanName"] = game["name"].clone();
        }
        bridge::call(request).map_err(|_| "Could not start the Tailcat game tunnel")?;
        self.running_identities
            .insert(id.to_owned(), scope.identity.clone());
        Ok(())
    }

    fn record_connections(&mut self, id: &str, peers: &Value) {
        if let Some(peers) = peers.as_object().filter(|p| !p.is_empty()) {
            let known = self.connections.entry(id.into()).or_default();
            for (key, time) in peers {
                if let Some(time) = time.as_str() {
                    if known.get(key).is_none_or(|last| last != time) {
                        known.insert(key.clone(), time.into());
                        self.connections_dirty = true;
                    }
                }
            }
        }
    }

    fn sample_peers(&mut self) -> Result<()> {
        let mut batches = BTreeMap::new();
        if !self.running_identities.is_empty() {
            if let Ok(peers) = bridge::call(json!({"method":"host_peers"})) {
                if let Some(peers) = peers.as_object() {
                    for (id, peer) in peers {
                        self.record_connections(id, &peer["connected"]);
                        if let Some(failed) = peer["dialFailed"].as_str() {
                            self.dial_failures.insert(id.clone(), failed.to_owned());
                        }
                        if let Some(requests) = peer.get("requests") {
                            let batch = serde_json::from_value(requests.clone())
                                .map_err(|_| "invalid desktop join request batch")?;
                            batches.insert(id.clone(), batch);
                        }
                    }
                }
            }
        }
        self.requests.merge(
            &self.scopes,
            &self.running_identities,
            batches,
            chrono::Utc::now(),
        )
    }

    fn save_connections(&mut self) {
        self.connections.retain(|id, peers| {
            let game = rows(&self.games).iter().find(|g| g["id"] == id.as_str());
            let len = peers.len();
            peers.retain(|key, _| {
                game.is_some_and(|g| {
                    rows(&g["devices"])
                        .iter()
                        .any(|d| d["publicKey"] == key.as_str())
                })
            });
            self.connections_dirty |= peers.len() != len;
            !peers.is_empty()
        });
        // The times change every few seconds while friends play.
        let due = self
            .connections_saved
            .is_none_or(|saved| saved.elapsed() >= CONNECTIONS_INTERVAL);
        if self.connections_dirty && due {
            let value =
                serde_json::to_vec(&self.connections).expect("connection timestamps serialize");
            if storage::write_atomic(&self.dir.join("connections.json"), &value).is_ok() {
                self.connections_dirty = false;
                self.connections_saved = Some(Instant::now());
            }
        }
    }

    fn observe_lan(&mut self, games: &Value) -> BTreeSet<LanWorld> {
        let shared = |id: &str| {
            rows(games)
                .iter()
                .find(|game| is_lan(game) && game["id"] == id && game["disabled"] != true)
        };
        self.lan_ports.retain(|id, port| {
            shared(id).is_some_and(|game| {
                text(game, "dest")
                    .parse::<SocketAddrV4>()
                    .is_ok_and(|dest| dest.port() == *port)
            })
        });
        if self.lan_ports.is_empty() {
            self.close_idle_lan();
            return BTreeSet::new();
        }
        // Discover worlds even while their shares are paused. Go uses the
        // same announcement deadline here and immediately before dialing.
        let Ok(worlds) = Self::worlds("lan_scan", true) else {
            self.lan_open = false;
            return BTreeSet::new();
        };
        self.lan_open = true;
        worlds
    }

    fn live_lan(&self, games: &Value, worlds: &BTreeSet<LanWorld>) -> BTreeSet<String> {
        rows(games)
            .iter()
            .filter_map(|game| {
                let id = text(game, "id");
                let &port = self.lan_ports.get(id)?;
                let dest = text(game, "dest").parse::<SocketAddrV4>().ok()?;
                if !is_lan(game) || game["disabled"] == true || dest.port() != port {
                    return None;
                }
                let name = text(game, "name").into();
                worlds
                    .contains(&LanWorld { name, port })
                    .then(|| id.to_owned())
            })
            .collect()
    }

    fn close_idle_lan(&mut self) {
        if self.lan_open && self.lan_deadline.is_none() && self.lan_ports.is_empty() {
            self.lan_open = bridge::call(json!({"method":"lan_close"})).is_err();
        }
    }

    fn worlds(method: &str, sharing: bool) -> Result<BTreeSet<LanWorld>> {
        let worlds = bridge::call(json!({"method":method,"sharing":sharing}))?;
        serde_json::from_value(worlds)
            .map_err(|_| "invalid Minecraft LAN discovery response".into())
    }

    pub fn command(&mut self, request: &Value, region: Option<&Value>) -> Result<Value> {
        let id = text(request, "id");
        match text(request, "method") {
            "scanLanWorlds" => {
                let worlds = Self::worlds("lan_scan", false)?;
                self.lan_open = true;
                self.lan_deadline = Some(Instant::now() + Duration::from_secs(5));
                return Ok(json!(worlds));
            }
            "stopLanScan" => {
                self.lan_deadline = None;
                self.close_idle_lan();
                return Ok(Value::Null);
            }
            _ => {}
        }
        if matches!(
            text(request, "method"),
            "approveHostedRequest" | "dismissHostedRequest"
        ) {
            self.refresh();
        } else {
            self.pump();
        }
        if let Some(issue) = &self.issue {
            return Err(issue.clone());
        }
        match text(request, "method") {
            "hostedGames" => Ok(self.view()),
            "createHostedGame" | "shareLanWorld" => self.create(request, region),
            "approveHostedDevice" | "revokeHostedDevice" => {
                self.game(id)?;
                let action = if request["method"] == "approveHostedDevice" {
                    "approve"
                } else {
                    "revoke"
                };
                self.mutate(action, json!({"id":id,"publicKey":request["publicKey"],"label":request["label"],"now":chrono::Utc::now().to_rfc3339()}))?;
                Ok(Value::Null)
            }
            "approveHostedRequest" | "dismissHostedRequest" => self.resolve_request(id, request),
            "renameHostedDevice" => {
                self.game(id)?;
                self.mutate(
                    "rename",
                    json!({"id":id,"publicKey":request["publicKey"],"label":request["label"]}),
                )?;
                Ok(Value::Null)
            }
            "replaceHostedInvitation" => self.replace_invitation(id, &request["expiresInHours"]),
            "hostedActivity" => Ok(self.activity()),
            "setHostingEnabled" => {
                let game = self.game(id)?;
                let enabled = request["enabled"]
                    .as_bool()
                    .ok_or("missing hosting state")?;
                if is_lan(game) && enabled {
                    return Err(
                        "Share this LAN world again after detecting it on Dashboard or Host".into(),
                    );
                }
                self.lan_ports.remove(id);
                self.mutate(
                    "set_disabled",
                    json!({"id":id,"value":{"disabled":!enabled}}),
                )?;
                self.close_idle_lan();
                if enabled {
                    self.check_started(id)?;
                }
                Ok(Value::Null)
            }
            "removeHostedGame" => {
                self.game(id)?;
                self.lan_ports.remove(id);
                self.mutate("remove", json!({"id":id}))?;
                self.close_idle_lan();
                Ok(Value::Null)
            }
            "hostedInvitation" => {
                let game = self.game(id)?.clone();
                self.invitation(&game)
            }
            _ => Err("unknown desktop hosting command".into()),
        }
    }

    fn resolve_request(&mut self, id: &str, action: &Value) -> Result<Value> {
        let request_id = action["requestId"]
            .as_u64()
            .ok_or("missing join request ID")?;
        let now = chrono::Utc::now();
        let request = self
            .requests
            .list(&self.scopes, now)
            .into_iter()
            .find(|request| request["id"] == request_id && request["game"] == id)
            .ok_or("That join request is no longer pending")?;
        if action["method"] == "approveHostedRequest" {
            let keys = &self.scopes[id].keys;
            self.mutate(
                "approve",
                json!({
                    "id":id,"publicKey":request["publicKey"],"label":action["label"],
                    "now":now.to_rfc3339(),"expectedKeys":keys,"sealed":true
                }),
            )?;
        } else {
            self.requests.dismiss(id, request_id, now);
            let saved = serde_json::to_vec(&self.requests.dismissals())
                .map_err(|_| "could not save the dismissal")?;
            storage::write_atomic(&self.dir.join(REQUESTS_FILE), &saved)
                .map_err(|_| "Dismissed until GameLink restarts; could not save it")?;
        }
        Ok(Value::Null)
    }

    fn game(&self, id: &str) -> Result<&Value> {
        rows(&self.games)
            .iter()
            .find(|g| g["id"] == id)
            .ok_or_else(|| "Hosted game was removed".into())
    }

    fn write_config(&mut self, action: &str, mut input: Value) -> Result<Value> {
        input["action"] = json!(action);
        input["path"] = json!(self.path());
        let result = config::dispatch("config.agent_mutate", input)?;
        // The last read is out of date. A revocation must not wait for it.
        self.last_read = None;
        Ok(result)
    }

    fn mutate(&mut self, action: &str, input: Value) -> Result<()> {
        let approval_id = (action == "approve").then(|| text(&input, "id").to_owned());
        let result = self.write_config(action, input);
        // Observe even a failed write. The key file or config may have changed.
        self.refresh();
        result?;
        if let Some(issue) = &self.issue {
            return Err(issue.clone());
        }
        if let Some(status) = approval_id
            .and_then(|id| self.statuses.get(&id))
            .filter(|status| status["state"] == "error")
        {
            return Err(text(status, "detail").into());
        }
        Ok(())
    }

    /// The game is saved either way, so its host must not add it again.
    fn check_started(&mut self, id: &str) -> Result<()> {
        if let Some(issue) = &self.issue {
            return Err(issue.clone());
        }
        if self.running_identities.contains_key(id) {
            return Ok(());
        }
        let keys = self.keys(id);
        let expired = keys.is_ok_and(|k| pure::check_invite_expiry(&k["expiresAt"]).is_err());
        Err(if expired { EXPIRED } else { NOT_STARTED }.into())
    }

    fn create(&mut self, request: &Value, region: Option<&Value>) -> Result<Value> {
        let port = request["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p != 0)
            .ok_or("Enter a port from 1 to 65535")?;
        let name = text(request, "name").trim();
        let lan = request["method"] == "shareLanWorld";
        let game_type = if lan {
            "minecraft-java"
        } else {
            text(request, "game")
        };
        desktop_game_type(game_type)?;
        pure::dispatch(
            "security.display",
            json!({"field":"name","text":name,"maxRunes":64,"required":true}),
        )?;
        let dest = destination(port).to_string();
        if lan {
            if self.lan_deadline.is_none()
                || !Self::worlds("lan_packets", false)?.contains(&LanWorld {
                    name: name.into(),
                    port,
                })
            {
                return Err(
                    "This LAN announcement expired. Open the world to LAN and try again".into(),
                );
            }
            if let Some(game) = rows(&self.games)
                .iter()
                .find(|g| is_lan(g) && g["name"] == name)
            {
                let id = text(game, "id").to_owned();
                self.lan_ports.insert(id.clone(), port);
                self.mutate("set_destination", json!({"id":id,"value":{"dest":dest}}))?;
                self.check_started(&id)?;
                return Ok(json!({"id":id}));
            }
        }
        if rows(&self.games).len() >= 32 {
            return Err("Too many hosted games (limit 32)".into());
        }
        let Some(region) = region else {
            return Ok(json!({"resolveRelay":true}));
        };
        if !self
            .path()
            .try_exists()
            .map_err(|_| "could not open desktop hosting configuration")?
        {
            config::dispatch(
                "config.agent_mutate",
                json!({"action":"init","path":self.path()}),
            )?;
        }
        let id = config::dispatch("config.new_id", Value::Null)?;
        // Other games have no standard port, so friends get the server's own.
        let custom = game_type == "custom";
        let tunnel_port = if custom { port } else { 0 };
        let protocol = if custom { text(request, "proto") } else { "" };
        let mut game = config::dispatch(
            "config.game_prepare",
            json!({
                "value":{"id":id,"name":name,"type":game_type,"protocol":protocol,
                    "tunnelPort":tunnel_port,"dest":dest},"region":region
            }),
        )?;
        let mut keys = bridge::call(json!({"method":"host_generate"}))?;
        keys["created"] = json!(chrono::Utc::now().to_rfc3339());
        keys["region"] = region.clone();
        game["created"] = keys["created"].clone();
        game["devices"] = json!([]);
        if lan {
            game["origin"] = json!(LAN_ORIGIN);
        }
        let protocol = text(&game, "protocol").to_owned();
        self.mutate("add", json!({"value":game,"keys":keys,"sealed":true}))?;
        if lan {
            self.lan_ports
                .insert(id.as_str().ok_or("invalid hosted ID")?.into(), port);
            self.refresh();
        }
        self.check_started(id.as_str().ok_or("invalid hosted ID")?)?;
        let mut result = json!({"id":id});
        if !lan && protocol == "tcp" {
            result["checkPort"] = json!(port);
        }
        Ok(result)
    }

    /// Gives the game a new identity. Whoever holds the old invitation can no
    /// longer reach it, and approved friends need the new one.
    fn replace_invitation(&mut self, id: &str, hours: &Value) -> Result<Value> {
        let game = self.game(id)?.clone();
        let expires_at = pure::invite_expiry(hours)?;
        let keys = self
            .keys(id)
            .map_err(|_| "Could not unlock this game's keys")?;
        let fresh = bridge::call(json!({"method":"host_generate"}))?;
        let mut new = keys.clone();
        new["privateKey"] = fresh["privateKey"].clone();
        new["presharedKey"] = fresh["presharedKey"].clone();
        new["created"] = json!(chrono::Utc::now().to_rfc3339());
        new["expiresAt"] = expires_at;
        self.mutate(
            "invite",
            json!({"id":id,"expectedGame":game,"expectedKeys":keys,"keys":new,"sealed":true}),
        )?;
        Ok(Value::Null)
    }

    fn invitation(&mut self, game: &Value) -> Result<Value> {
        let keys = self
            .keys(text(game, "id"))
            .map_err(|_| "Could not unlock this game's keys")?;
        pure::check_invite_expiry(&keys["expiresAt"])?;
        let addr = bridge::call(json!({"method":"host_address","keys":keys}))
            .map_err(|_| "Could not create the invitation for this game's relay")?;
        let mut invite = json!({"v":1,"name":game["name"],"game":game["type"],"proto":game["protocol"],"port":game["tunnelPort"],"addr":addr});
        if let Some(expires) = keys.get("expiresAt") {
            invite["expiresAt"] = expires.clone();
        }
        pure::dispatch("invite.fields", invite.clone())?;
        pure::dispatch("invite.encode", invite)
    }

    fn view(&mut self) -> Value {
        let mut pending_by_game: BTreeMap<String, Vec<_>> = BTreeMap::new();
        for request in self.requests.list(&self.scopes, chrono::Utc::now()) {
            pending_by_game
                .entry(text(&request, "game").into())
                .or_default()
                .push(request);
        }
        let ids: Vec<_> = rows(&self.games)
            .iter()
            .map(|game| text(game, "id").to_owned())
            .collect();
        let identities: Vec<_> = ids
            .iter()
            .map(|id| {
                let expires = self.keys(id).map(|keys| keys["expiresAt"].clone());
                (self.fingerprint(id), expires.unwrap_or_default())
            })
            .collect();
        let mut result = Vec::new();
        for (game, (fingerprint, expires_at)) in rows(&self.games).iter().zip(identities) {
            let id = text(game, "id");
            let status = &self.statuses[id];
            let approved: Vec<_> = rows(&game["devices"])
                .iter()
                .map(|d| {
                    let key = text(d, "publicKey");
                    let last = self.connections.get(id).and_then(|peers| peers.get(key));
                    json!({"publicKey":key,"label":text(d, "label"),"lastConnected":last})
                })
                .collect();
            let pending = pending_by_game.remove(id).unwrap_or_default();
            let port = text(game, "dest")
                .parse::<SocketAddrV4>()
                .expect("observed loopback destination")
                .port();
            let shared = game["disabled"] != true
                && (!is_lan(game) || self.lan_ports.get(id) == Some(&port));
            let paused = shared && is_lan(game) && !self.lan_live.contains(id);
            let detail = if paused {
                "World closed or not announced; sharing resumes if it reopens on the same port"
            } else if is_lan(game) && !shared {
                "Open this world to LAN and share it again"
            } else if !shared {
                "Sharing paused"
            } else {
                text(status, "detail")
            };
            result.push(json!({
                "serverFingerprint":fingerprint,"expiresAt":expires_at,"id":id,"name":game["name"],
                "game":game["type"],"proto":game["protocol"],"port":port,"lan":is_lan(game),
                "enabled":shared,"paused":paused,"state":status["state"],"detail":detail,"approved":approved,"pending":pending,
                // An unanswered UDP packet proves nothing.
                "dialFailed":self.dial_failures.get(id).filter(|_| shared && game["protocol"] == "tcp")
            }));
        }
        json!(result)
    }
}

/// What the People screen shows for one entry.
pub fn activity_view(entry: &Entry) -> Value {
    json!({"time":entry.time,"kind":entry.kind,"message":entry.message()})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn hosted_lan_revocation_replacement_and_restart_use_shared_policy() {
        let dir = tempfile::tempdir().unwrap();
        let requests = Rc::new(RefCell::new(Vec::new()));
        let worlds = Rc::new(RefCell::new(json!([{"name":"Cabin","port":51000}])));
        let batch = Rc::new(RefCell::new(Value::Null));
        let calls = requests.clone();
        let announcements = worlds.clone();
        let knocks = batch.clone();
        let _fake = bridge::fake::install(move |request| {
            calls.borrow_mut().push(request.clone());
            Ok(match text(request, "method") {
                "lan_scan" | "lan_packets" => announcements.borrow().clone(),
                "host_generate" => {
                    let secret = config::dispatch("config.new_id", Value::Null)?;
                    json!({"privateKey":secret,"presharedKey":secret})
                }
                "host_address" => json!("test-tailcat-address"),
                "host_public_key" => json!("nodekey:hostedfullkey"),
                "host_peers" => std::mem::take(&mut *knocks.borrow_mut()),
                _ => Value::Null,
            })
        });
        let host_dir = dir.path().join("hosting");
        let mut hosting = Hosting::new(host_dir.clone());
        let region = json!({"RegionID":1,"Nodes":[{}]});

        let share = |port| json!({"method":"shareLanWorld","name":"Cabin","port":port});
        let snapshots = json!({"method":"hostedGames"});
        let scan = json!({"method":"scanLanWorlds"});
        assert!(hosting.command(&share(51000), Some(&region)).is_err());
        hosting.command(&scan, None).unwrap();
        let new = hosting.command(&share(51000), Some(&region)).unwrap();
        let id = text(&new, "id");
        assert_eq!(
            hosting.command(&snapshots, None).unwrap()[0]["state"],
            "inactive"
        );
        let start = requests
            .borrow()
            .iter()
            .find(|call| call["method"] == "host_start")
            .unwrap()
            .clone();
        assert_eq!(start["approved"], json!([]));
        assert!(hosting.command(&snapshots, None).unwrap()[0]["detail"]
            .as_str()
            .unwrap()
            .contains("waiting for join requests"));

        let game_key = hosting.keys(id).unwrap();
        let raw = std::fs::read_to_string(hosting.keys_path(id)).unwrap();
        assert!(!raw.contains("privateKey"));
        assert!(!raw.contains(text(&game_key, "privateKey")));
        let invite = hosting
            .command(&json!({"method":"hostedInvitation","id":id}), None)
            .unwrap();
        assert!(text(&json!({"invite":invite}), "invite").starts_with("glink1."));
        assert!(!hosting
            .command(&snapshots, None)
            .unwrap()
            .to_string()
            .contains("glink1."));

        let key = generated_public_key();
        let other = generated_public_key();
        let now = chrono::Utc::now();
        let queue = |entries: Vec<(&str, chrono::DateTime<chrono::Utc>)>| {
            let knocks: Vec<_> = entries
                .into_iter()
                .map(|(key, at)| json!({"publicKey":key,"firstSeen":at,"lastSeen":at,"attempts":1}))
                .collect();
            *batch.borrow_mut() = json!({(id):{"connected":{},"requests":knocks}});
        };
        queue(vec![(&key, now), (&other, now)]);
        hosting.refresh();
        let games = hosting.command(&snapshots, None).unwrap();
        let pending = rows(&games[0]["pending"]);
        assert_eq!(pending.len(), 2);
        assert!(rows(&games[0]["approved"]).is_empty());
        let request_id =
            |key: &str| pending.iter().find(|r| r["publicKey"] == key).unwrap()["id"].clone();
        let dismissed = request_id(&other);
        let approve = |request_id: &Value| json!({"method":"approveHostedRequest","id":id,"requestId":request_id,"label":"Friend"});
        hosting
            .command(
                &json!({"method":"dismissHostedRequest","id":id,"requestId":dismissed}),
                None,
            )
            .unwrap();
        queue(vec![(&other, now)]);
        hosting.refresh();
        assert!(hosting.command(&approve(&dismissed), None).is_err());
        assert_eq!(
            hosting.command(&snapshots, None).unwrap()[0]["pending"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let later = chrono::Utc::now();
        queue(vec![(&other, later)]);
        hosting.refresh();
        hosting.command(&approve(&request_id(&key)), None).unwrap();
        let games = hosting.command(&snapshots, None).unwrap();
        assert_eq!(games[0]["state"], "serving");
        assert_eq!(games[0]["approved"][0]["publicKey"], key);
        // The shim clears its batch every poll; a dismissed key knocking again
        // later stays ignored until the invitation is rotated.
        assert!(rows(&games[0]["pending"]).is_empty());
        assert!(hosting.command(&approve(&request_id(&key)), None).is_err());
        let saved = std::fs::read_to_string(host_dir.join(REQUESTS_FILE)).unwrap();
        assert!(saved.contains(&other) && !saved.contains(&key));
        assert!(!games.to_string().contains("hostedfullkey"));
        assert_eq!(
            games[0]["serverFingerprint"],
            gamelink_core::requests::server_fingerprint("nodekey:hostedfullkey")
        );

        *worlds.borrow_mut() = json!([{"name":"Cabin","port":52000}]);
        assert!(hosting.command(&share(51000), None).is_err());
        assert_eq!(hosting.command(&share(52000), None).unwrap()["id"], id);
        let game = &hosting.command(&snapshots, None).unwrap()[0];
        assert_eq!(game["port"], 52000);
        assert_eq!(game["approved"][0]["publicKey"], key);
        assert_eq!(hosting.keys(id).unwrap(), game_key);
        assert_eq!(
            hosting
                .command(&json!({"method":"hostedInvitation","id":id}), None)
                .unwrap(),
            invite
        );

        let action = json!({"method":"revokeHostedDevice","id":id,"publicKey":key});
        hosting.command(&action, None).unwrap();
        assert_eq!(
            hosting.command(&snapshots, None).unwrap()[0]["state"],
            "inactive"
        );
        let observed: Vec<_> = requests
            .borrow()
            .iter()
            .filter(|call| matches!(text(call, "method"), "host_start" | "host_stop"))
            .cloned()
            .collect();
        assert_eq!(
            observed
                .iter()
                .map(|call| text(call, "method"))
                .collect::<Vec<_>>(),
            [
                "host_start",
                "host_stop",
                "host_start",
                "host_stop",
                "host_start",
                "host_stop",
                "host_start"
            ]
        );
        assert_eq!(observed[0]["game"]["dest"], "127.0.0.1:51000");
        assert_eq!(observed[0]["game"]["lanName"], "Cabin");
        assert_eq!(observed[1]["generation"], observed[0]["generation"]);
        assert_eq!(observed[2]["approved"], json!([key]));
        assert_eq!(observed[3]["generation"], observed[2]["generation"]);
        assert_eq!(observed[4]["game"]["dest"], "127.0.0.1:52000");
        assert_eq!(
            observed[4]["game"]["tunnelPort"],
            observed[0]["game"]["tunnelPort"]
        );
        assert_eq!(observed[5]["generation"], observed[4]["generation"]);
        assert_eq!(observed[6]["approved"], json!([]));

        // A config reload must replace the dial guard when the LAN name changes.
        let path = hosting.path();
        let mut config: Value =
            serde_json::from_slice(&storage::read_bounded(&path).unwrap()).unwrap();
        config["games"][0]["name"] = json!("Renamed Cabin");
        storage::write_atomic(&path, &serde_json::to_vec(&config).unwrap()).unwrap();
        *worlds.borrow_mut() = json!([
            {"name":"Cabin","port":52000},
            {"name":"Renamed Cabin","port":52000},
        ]);
        hosting.refresh();
        let calls = requests.borrow();
        let replacement: Vec<_> = calls
            .iter()
            .filter(|call| matches!(text(call, "method"), "host_start" | "host_stop"))
            .skip(observed.len())
            .collect();
        assert_eq!(replacement.len(), 2);
        assert_eq!(replacement[0]["method"], "host_stop");
        assert_eq!(replacement[1]["game"]["lanName"], "Renamed Cabin");
        drop(calls);

        let mut reopened = Hosting::new(host_dir);
        assert!(reopened.requests.dismissals() == hosting.requests.dismissals());
        let saved = reopened.command(&snapshots, None).unwrap();
        assert_eq!(saved[0]["id"], id);
        assert_eq!(saved[0]["enabled"], false);
    }

    #[test]
    fn closed_lan_world_pauses_and_resumes_only_on_its_confirmed_port() {
        let dir = tempfile::tempdir().unwrap();
        let requests = Rc::new(RefCell::new(Vec::new()));
        let port = Rc::new(RefCell::new(Some(51000)));
        let fail_stop = Rc::new(std::cell::Cell::new(false));
        let reject_stop = fail_stop.clone();
        let calls = requests.clone();
        let announcement = port.clone();
        let _fake = bridge::fake::install(move |request| {
            calls.borrow_mut().push(text(request, "method").to_owned());
            Ok(match text(request, "method") {
                "lan_scan" | "lan_packets" => match *announcement.borrow() {
                    Some(port) => json!([{"name":"Cabin","port":port}]),
                    None => json!([]),
                },
                "host_stop" if reject_stop.get() => return Err("test stop failure".into()),
                "host_generate" => {
                    let secret = config::dispatch("config.new_id", Value::Null)?;
                    json!({"privateKey":secret,"presharedKey":secret})
                }
                _ => Value::Null,
            })
        });
        let count = |method: &str| requests.borrow().iter().filter(|m| *m == method).count();
        let mut hosting = Hosting::new(dir.path().join("hosting"));
        let region = json!({"RegionID":1,"Nodes":[{}]});
        let scan = json!({"method":"scanLanWorlds"});
        let leave = json!({"method":"stopLanScan"});
        let snapshot = |hosting: &mut Hosting| {
            hosting.refresh();
            hosting
                .command(&json!({"method":"hostedGames"}), None)
                .unwrap()[0]
                .clone()
        };

        // Closing Host with nothing shared stops discovery.
        hosting.command(&scan, None).unwrap();
        hosting.command(&leave, None).unwrap();
        assert_eq!(count("lan_close"), 1);

        hosting.command(&scan, None).unwrap();
        let share = json!({"method":"shareLanWorld","name":"Cabin","port":51000});
        let id = text(&hosting.command(&share, Some(&region)).unwrap(), "id").to_owned();
        hosting.command(&leave, None).unwrap();
        assert_eq!(count("lan_close"), 1, "a shared world keeps discovery open");
        let scans = count("lan_scan");
        let game = snapshot(&mut hosting);
        assert!(
            count("lan_scan") > scans,
            "discovery keeps receiving after Host closes"
        );
        assert_eq!(
            (game["enabled"].clone(), game["paused"].clone()),
            (json!(true), json!(false))
        );
        assert_eq!(count("host_start"), 1);

        // The world closes: no announcement for the whole grace period.
        *port.borrow_mut() = None;
        let game = snapshot(&mut hosting);
        assert_eq!(
            count("host_stop"),
            1,
            "the tunnel to the closed world stops"
        );
        assert_eq!(
            (game["enabled"].clone(), game["paused"].clone()),
            (json!(true), json!(true))
        );
        assert!(text(&game, "detail").contains("resumes if it reopens on the same port"));
        assert_eq!(game["state"], "inactive");

        // Another world on a new port needs the host's click.
        *port.borrow_mut() = Some(52000);
        assert_eq!(snapshot(&mut hosting)["paused"], true);
        assert_eq!(count("host_start"), 1);

        // The same world on the same port resumes by itself.
        *port.borrow_mut() = Some(51000);
        let game = snapshot(&mut hosting);
        assert_eq!(game["paused"], false);
        assert_eq!(count("host_start"), 2);

        let approve = json!({
            "method":"approveHostedDevice","id":id,"publicKey":generated_public_key(),"label":"Friend"
        });
        hosting.command(&approve, None).unwrap();
        assert_eq!(hosting.view()[0]["state"], "serving");

        // An expired announcement only changes the published state after the tunnel stops.
        *port.borrow_mut() = None;
        assert_eq!(hosting.view()[0]["paused"], false);
        fail_stop.set(true);
        hosting.refresh();
        assert_eq!(hosting.issue.as_deref(), Some("test stop failure"));
        let still_serving = &hosting.view()[0];
        assert_eq!(still_serving["state"], "serving");
        assert_eq!(still_serving["paused"], false);
        fail_stop.set(false);
        let paused = snapshot(&mut hosting);
        assert_eq!(paused["state"], "inactive");
        assert_eq!(paused["paused"], true);
        assert_eq!(count("lan_close"), 1, "a paused share keeps discovery open");

        // Stop sharing while paused with Host closed stops discovery.
        let stop = json!({"method":"setHostingEnabled","id":id,"enabled":false});
        hosting.command(&stop, None).unwrap();
        assert_eq!(count("lan_close"), 2);
        let scans = count("lan_scan");
        assert_eq!(snapshot(&mut hosting)["enabled"], false);
        assert_eq!(count("lan_scan"), scans, "nothing shared and Host closed");
    }

    #[test]
    fn revoking_one_device_keeps_the_game_running_and_falls_back_to_a_restart() {
        for fails in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut hosting = Hosting::new(dir.path().join("hosting"));
            let requests = Rc::new(RefCell::new(Vec::new()));
            let calls = requests.clone();
            let _fake = bridge::fake::install(move |request| {
                let method = text(request, "method");
                if matches!(method, "host_start" | "host_stop" | "host_revoke") {
                    calls.borrow_mut().push(request.clone());
                }
                Ok(match method {
                    "host_generate" => {
                        let secret = config::dispatch("config.new_id", Value::Null)?;
                        json!({"privateKey":secret,"presharedKey":secret})
                    }
                    "host_revoke" if fails => return Err("sessions did not end".into()),
                    _ => Value::Null,
                })
            });
            let game = hosting.command(
                &json!({"method":"createHostedGame","game":"minecraft-java","name":"Game","port":25565}),
                Some(&json!({"RegionID":1,"Nodes":[{}]})),
            ).unwrap();
            let id = text(&game, "id");
            let (alice, bob) = (generated_public_key(), generated_public_key());
            for key in [&alice, &bob] {
                let approve = json!({"method":"approveHostedDevice","id":id,"publicKey":key,"label":"Friend"});
                hosting.command(&approve, None).unwrap();
            }
            requests.borrow_mut().clear();
            let revoke = json!({"method":"revokeHostedDevice","id":id,"publicKey":alice});
            hosting.command(&revoke, None).unwrap();
            hosting.reconcile().unwrap();
            hosting.reconcile().unwrap();
            assert_eq!(hosting.view()[0]["state"], "serving");
            let observed = requests.borrow();
            assert_eq!(
                observed[0],
                json!({"method":"host_revoke","id":id,"generation":2,"approved":[alice]})
            );
            if fails {
                assert_eq!(observed.len(), 3);
                assert_eq!(
                    observed[1],
                    json!({"method":"host_stop","id":id,"generation":2})
                );
                assert_eq!(observed[2]["method"], "host_start");
                assert_eq!(observed[2]["approved"], json!([bob]));
            } else {
                assert_eq!(observed.len(), 1, "revoking one device ended every session");
            }
        }
    }

    #[test]
    fn live_approval_uses_the_current_generation_and_restarts_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosting = Hosting::new(dir.path().join("hosting"));
        let lock_path = hosting.dir.join("agent.lock");
        let requests = Rc::new(RefCell::new(Vec::new()));
        let calls = requests.clone();
        let fail_allow = Rc::new(std::cell::Cell::new(false));
        let reject_allow = fail_allow.clone();
        let fail_stop = Rc::new(std::cell::Cell::new(false));
        let reject_stop = fail_stop.clone();
        let _fake = bridge::fake::install(move |request| {
            let method = text(request, "method");
            if matches!(method, "host_start" | "host_stop" | "host_allow") {
                calls.borrow_mut().push(request.clone());
            }
            Ok(match method {
                "host_generate" => {
                    let secret = config::dispatch("config.new_id", Value::Null)?;
                    json!({"privateKey":secret,"presharedKey":secret})
                }
                "host_allow" if reject_allow.get() => return Err("test allow failure".into()),
                "host_stop" if reject_stop.get() => return Err("test stop failure".into()),
                "host_stop" => {
                    let lock = std::fs::OpenOptions::new()
                        .write(true)
                        .open(&lock_path)
                        .unwrap();
                    lock.try_lock().expect("held the config lock during stop");
                    lock.unlock().unwrap();
                    Value::Null
                }
                _ => Value::Null,
            })
        });
        let game = hosting.command(
            &json!({"method":"createHostedGame","game":"minecraft-java","name":"Game","port":25565}),
            Some(&json!({"RegionID":1,"Nodes":[{}]})),
        ).unwrap();
        let id = text(&game, "id");
        let approve = |key: &str| json!({"method":"approveHostedDevice","id":id,"publicKey":key,"label":"Friend"});
        let alice = generated_public_key();
        let bob = generated_public_key();
        hosting.command(&approve(&alice), None).unwrap();
        requests.borrow_mut().clear();
        hosting.command(&approve(&bob), None).unwrap();
        assert_eq!(
            *requests.borrow(),
            [json!({"method":"host_allow","id":id,"generation":2,"approved":[bob]})]
        );
        assert_eq!(hosting.view()[0]["state"], "serving");

        requests.borrow_mut().clear();
        fail_allow.set(true);
        let carol = generated_public_key();
        hosting.command(&approve(&carol), None).unwrap();
        let observed = requests.borrow();
        assert_eq!(observed.len(), 3);
        assert_eq!(
            observed[0],
            json!({"method":"host_allow","id":id,"generation":2,"approved":[carol]})
        );
        assert_eq!(
            observed[1],
            json!({"method":"host_stop","id":id,"generation":2})
        );
        assert_eq!(observed[2]["method"], "host_start");
        assert_eq!(observed[2]["generation"], 3);
        assert_eq!(observed[2]["approved"], json!([alice, bob, carol]));
        drop(observed);

        requests.borrow_mut().clear();
        fail_stop.set(true);
        let saved = storage::read_bounded(&hosting.path()).unwrap();
        assert_eq!(
            hosting
                .command(&approve(&generated_public_key()), None)
                .unwrap_err(),
            "test stop failure"
        );
        assert_eq!(requests.borrow().len(), 2);
        // The failed update may have applied. Even reverting the config
        // requires closing that generation before it can serve again.
        storage::write_atomic(&hosting.path(), &saved).unwrap();
        fail_stop.set(false);
        hosting.reconcile().unwrap();
        let observed = requests.borrow();
        assert_eq!(observed.len(), 4);
        assert_eq!(
            observed[2],
            json!({"method":"host_stop","id":id,"generation":3})
        );
        assert_eq!(observed[3]["method"], "host_start");
        assert_eq!(observed[3]["generation"], 4);
        assert_eq!(observed[3]["approved"], json!([alice, bob, carol]));
    }

    #[test]
    fn revoked_hosted_device_is_never_added_from_a_stale_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosting = Hosting::new(dir.path().join("hosting"));
        let path = hosting.path();
        let revoke = Rc::new(RefCell::new(None));
        let pending_revoke = revoke.clone();
        let _fake = bridge::fake::install(move |request| match text(request, "method") {
            "host_generate" => {
                let secret = config::dispatch("config.new_id", Value::Null)?;
                Ok(json!({"privateKey":secret,"presharedKey":secret}))
            }
            "host_peers" => {
                // Peers are sampled after the config read and before applying effects.
                if let Some(mutation) = pending_revoke.borrow_mut().take() {
                    config::dispatch("config.agent_mutate", mutation)?;
                }
                Ok(Value::Null)
            }
            "host_allow" => panic!("allowed a device from a stale snapshot"),
            _ => Ok(Value::Null),
        });
        let game = hosting.command(
            &json!({"method":"createHostedGame","game":"minecraft-java","name":"Game","port":25565}),
            Some(&json!({"RegionID":1,"Nodes":[{}]})),
        ).unwrap();
        let id = text(&game, "id");
        let alice = generated_public_key();
        let bob = generated_public_key();
        hosting
            .command(
                &json!({"method":"approveHostedDevice","id":id,"publicKey":alice,"label":"Alice"}),
                None,
            )
            .unwrap();

        config::dispatch(
            "config.agent_mutate",
            json!({"path":path,"action":"approve","id":id,"publicKey":bob,"now":chrono::Utc::now()}),
        )
        .unwrap();
        *revoke.borrow_mut() = Some(json!({"path":path,"action":"revoke","id":id,"publicKey":bob}));
        hosting.reconcile().unwrap();

        let view = hosting.view();
        assert_eq!(view[0]["state"], "serving");
        assert_eq!(rows(&view[0]["approved"]).len(), 1);
        assert_eq!(view[0]["approved"][0]["publicKey"], alice);
    }

    #[test]
    fn revoked_first_hosted_approval_is_never_started_from_a_stale_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosting = Hosting::new(dir.path().join("hosting"));
        let path = hosting.path();
        let revoke = Rc::new(RefCell::new(None));
        let pending_revoke = revoke.clone();
        let _fake = bridge::fake::install(move |request| match text(request, "method") {
            "host_generate" => {
                let secret = config::dispatch("config.new_id", Value::Null)?;
                Ok(json!({"privateKey":secret,"presharedKey":secret}))
            }
            "host_peers" => {
                if let Some(mutation) = pending_revoke.borrow_mut().take() {
                    config::dispatch("config.agent_mutate", mutation).unwrap();
                }
                Ok(Value::Null)
            }
            "host_start" => {
                assert_eq!(request["approved"], json!([]));
                Ok(Value::Null)
            }
            "host_allow" => panic!("allowed a device from a stale snapshot"),
            _ => Ok(Value::Null),
        });
        let game = hosting.command(
            &json!({"method":"createHostedGame","game":"minecraft-java","name":"Game","port":25565}),
            Some(&json!({"RegionID":1,"Nodes":[{}]})),
        ).unwrap();
        let id = text(&game, "id");
        assert!(
            hosting.running_identities.contains_key(id),
            "the initial generation must be running to sample peers"
        );
        let alice = generated_public_key();
        config::dispatch(
            "config.agent_mutate",
            json!({"path":path,"action":"approve","id":id,"publicKey":alice,"now":chrono::Utc::now()}),
        )
        .unwrap();
        *revoke.borrow_mut() =
            Some(json!({"path":path,"action":"revoke","id":id,"publicKey":alice}));
        hosting.reconcile().unwrap();

        assert!(revoke.borrow().is_none(), "the revoke hook did not run");
        assert_eq!(hosting.view()[0]["state"], "inactive");
        assert_eq!(hosting.view()[0]["approved"], json!([]));
    }

    #[test]
    fn failed_live_approval_and_restart_report_an_error_and_keep_the_approval() {
        let dir = tempfile::tempdir().unwrap();
        let mut hosting = Hosting::new(dir.path().join("hosting"));
        let batch = Rc::new(RefCell::new(Value::Null));
        let knocks = batch.clone();
        let fail = Rc::new(std::cell::Cell::new(false));
        let reject = fail.clone();
        let _fake = bridge::fake::install(move |request| match text(request, "method") {
            "host_generate" => {
                let secret = config::dispatch("config.new_id", Value::Null)?;
                Ok(json!({"privateKey":secret,"presharedKey":secret}))
            }
            "host_peers" => Ok(std::mem::take(&mut *knocks.borrow_mut())),
            "host_allow" | "host_start" if reject.get() => Err("test tunnel failure".into()),
            _ => Ok(Value::Null),
        });
        let game = hosting.command(
            &json!({"method":"createHostedGame","game":"minecraft-java","name":"Game","port":25565}),
            Some(&json!({"RegionID":1,"Nodes":[{}]})),
        ).unwrap();
        let id = text(&game, "id");
        hosting.command(
            &json!({"method":"approveHostedDevice","id":id,"publicKey":generated_public_key(),"label":"Alice"}),
            None,
        ).unwrap();

        let bob = generated_public_key();
        let now = chrono::Utc::now();
        *batch.borrow_mut() = json!({(id):{"connected":{},"requests":[{
            "publicKey":bob,"firstSeen":now,"lastSeen":now,"attempts":1
        }]}});
        hosting.refresh();
        let request = hosting.view()[0]["pending"][0]["id"].clone();
        assert!(request.is_u64());

        fail.set(true);
        let error = hosting
            .command(
                &json!({"method":"approveHostedRequest","id":id,"requestId":request,"label":"Bob"}),
                None,
            )
            .unwrap_err();
        assert_eq!(error, "Could not start the Tailcat game tunnel");
        assert_eq!(hosting.view()[0]["state"], "error");
        assert_eq!(
            hosting.load_games().unwrap().games[0]["devices"][1]["publicKey"],
            bob
        );

        fail.set(false);
        hosting.clock -= Duration::from_secs(11);
        hosting.refresh();
        assert_eq!(hosting.view()[0]["state"], "serving");
        assert_eq!(hosting.view()[0]["approved"][1]["publicKey"], bob);
    }

    /// One game with one approved device, hosted through a recording bridge.
    #[cfg(unix)]
    struct Hosted {
        dir: tempfile::TempDir,
        hosting: Hosting,
        id: String,
        device: String,
        calls: Rc<RefCell<Vec<String>>>,
        peers: Rc<RefCell<Value>>,
        fail_start: Rc<std::cell::Cell<bool>>,
        _fake: bridge::fake::Installed,
    }

    #[cfg(unix)]
    impl Hosted {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let calls = Rc::new(RefCell::new(Vec::new()));
            let peers = Rc::new(RefCell::new(Value::Null));
            let fail_start = Rc::new(std::cell::Cell::new(false));
            let (log, connected, reject) = (calls.clone(), peers.clone(), fail_start.clone());
            let fake = bridge::fake::install(move |request| {
                let method = text(request, "method");
                log.borrow_mut().push(method.to_owned());
                Ok(match method {
                    "host_generate" => {
                        let secret = config::dispatch("config.new_id", Value::Null)?;
                        json!({"privateKey":secret,"presharedKey":secret})
                    }
                    "host_start" if reject.get() => return Err("test start failure".into()),
                    "host_public_key" => json!("nodekey:hostedfullkey"),
                    "host_peers" | "host_stop_all" => connected.borrow().clone(),
                    _ => Value::Null,
                })
            });
            let mut hosting = Hosting::new(dir.path().join("hosting"));
            let game = hosting.command(
                &json!({"method":"createHostedGame","game":"minecraft-java","name":"Game","port":25565}),
                Some(&json!({"RegionID":1,"Nodes":[{}]})),
            ).unwrap();
            let id = text(&game, "id").to_owned();
            let device = generated_public_key();
            hosting
                .command(
                    &json!({"method":"approveHostedDevice","id":id,"publicKey":device,"label":"Friend"}),
                    None,
                )
                .unwrap();
            calls.borrow_mut().clear();
            Self {
                dir,
                hosting,
                id,
                device,
                calls,
                peers,
                fail_start,
                _fake: fake,
            }
        }

        /// Reconciles and returns the starts and stops it caused.
        fn refresh(&mut self) -> Vec<String> {
            self.calls.borrow_mut().clear();
            self.hosting.refresh();
            let calls = self.calls.borrow();
            let effects = calls
                .iter()
                .filter(|m| matches!(m.as_str(), "host_start" | "host_stop" | "host_allow"));
            effects.cloned().collect()
        }

        fn state(&mut self) -> Value {
            self.hosting.view()[0]["state"].clone()
        }
    }

    /// Makes a file unreadable without changing it, or readable again.
    #[cfg(unix)]
    fn set_readable(path: &Path, readable: bool) {
        use std::os::unix::fs::PermissionsExt;
        let mode = if readable { 0o600 } else { 0 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(
            std::fs::read(path).is_ok(),
            readable,
            "these tests cannot run as root"
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_briefly_unreadable_config_keeps_friends_connected_for_ten_seconds() {
        let mut h = Hosted::new();
        let path = h.hosting.path();
        set_readable(&path, false);
        for _ in 0..3 {
            assert!(h.refresh().is_empty());
            assert_eq!(h.hosting.issue, None);
            assert_eq!(h.state(), "serving");
        }
        set_readable(&path, true);
        assert!(h.refresh().is_empty());

        // Each failure gets its own grace period, and it ends.
        set_readable(&path, false);
        assert!(h.refresh().is_empty());
        let last = h.hosting.last_read.as_mut().unwrap();
        *last.failing_since.as_mut().unwrap() -= READ_GRACE;
        assert_eq!(h.refresh(), ["host_stop"]);
        assert_eq!(h.hosting.issue.as_deref(), Some(UNREADABLE));
        assert!(h.refresh().is_empty());
        set_readable(&path, true);
        assert_eq!(h.refresh(), ["host_start"]);
        assert_eq!(h.state(), "serving");
    }

    #[test]
    #[cfg(unix)]
    fn a_shared_lan_world_resumes_after_a_long_read_failure_unless_it_was_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let log = calls.clone();
        let _fake = bridge::fake::install(move |request| {
            log.borrow_mut().push(text(request, "method").to_owned());
            Ok(match text(request, "method") {
                "lan_scan" | "lan_packets" => json!([{"name":"Cabin","port":51000}]),
                "host_generate" => {
                    let secret = config::dispatch("config.new_id", Value::Null)?;
                    json!({"privateKey":secret,"presharedKey":secret})
                }
                _ => Value::Null,
            })
        });
        let count = |method: &str| calls.borrow().iter().filter(|m| *m == method).count();
        let mut hosting = Hosting::new(dir.path().join("hosting"));
        hosting
            .command(&json!({"method":"scanLanWorlds"}), None)
            .unwrap();
        let share = json!({"method":"shareLanWorld","name":"Cabin","port":51000});
        let game = hosting
            .command(&share, Some(&json!({"RegionID":1,"Nodes":[{}]})))
            .unwrap();
        let path = hosting.path();
        let fail = |hosting: &mut Hosting, starts: usize| {
            set_readable(&path, false);
            hosting.refresh();
            let last = hosting.last_read.as_mut().unwrap();
            *last.failing_since.as_mut().unwrap() -= READ_GRACE;
            hosting.refresh();
            assert_eq!((count("host_start"), count("host_stop")), (starts, starts));
            set_readable(&path, true);
        };
        fail(&mut hosting, 1);
        hosting.refresh();
        assert_eq!(count("host_start"), 2);

        fail(&mut hosting, 2);
        config::dispatch(
            "config.agent_mutate",
            json!({"path":hosting.path(),"action":"set_disabled","id":game["id"],"value":{"disabled":true}}),
        )
        .unwrap();
        hosting.refresh();
        assert_eq!(count("host_start"), 2);
        assert!(hosting.lan_ports.is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn invalid_or_changed_configuration_stops_access_without_a_grace_period() {
        let mut h = Hosted::new();
        let path = h.hosting.path();
        let good = storage::read_bounded(&path).unwrap();
        for bad in [b"{not json".as_slice(), b"{\"version\":2,\"games\":[]}"] {
            storage::write_atomic(&path, bad).unwrap();
            assert_eq!(h.refresh(), ["host_stop"]);
            assert_eq!(h.hosting.issue.as_deref(), Some(INVALID));
            // An invalid file does not become acceptable by being unreadable.
            set_readable(&path, false);
            h.refresh();
            assert!(h.hosting.issue.is_some());
            storage::write_atomic(&path, &good).unwrap();
            assert_eq!(h.refresh(), ["host_start"]);
        }

        // Another process revokes the device, and then the file is locked.
        config::dispatch(
            "config.agent_mutate",
            json!({"path":path,"action":"revoke","id":h.id,"publicKey":h.device}),
        )
        .unwrap();
        set_readable(&path, false);
        assert_eq!(h.refresh(), ["host_stop"]);
        set_readable(&path, true);
        assert_eq!(h.refresh(), ["host_start"]);
        assert_eq!(h.state(), "inactive");
    }

    #[test]
    #[cfg(unix)]
    fn revoking_in_the_app_ends_the_grace_period_of_an_older_read() {
        let mut h = Hosted::new();
        let path = h.hosting.path();
        // A locked file cannot be changed, and the failed attempt drops nobody.
        set_readable(&path, false);
        let revoke = json!({"method":"revokeHostedDevice","id":h.id,"publicKey":h.device});
        assert!(h.hosting.command(&revoke, None).is_err());
        assert_eq!(h.state(), "serving");
        set_readable(&path, true);
        h.calls.borrow_mut().clear();
        h.hosting.command(&revoke, None).unwrap();
        assert!(h.calls.borrow().iter().any(|m| m == "host_stop"));
        assert_eq!(h.state(), "inactive");
        assert_eq!(h.hosting.view()[0]["approved"], json!([]));

        // The saved revocation cannot be read back, and the file looks the same
        // as before it, as it can where time stamps are coarse.
        let mut h = Hosted::new();
        let path = h.hosting.path();
        let revoke = json!({"id":h.id,"publicKey":h.device});
        h.hosting.write_config("revoke", revoke).unwrap();
        if let Some(last) = &mut h.hosting.last_read {
            last.stamp = stamp(&path).unwrap();
        }
        set_readable(&path, false);
        assert_eq!(h.refresh(), ["host_stop"]);
        set_readable(&path, true);
    }

    #[test]
    #[cfg(unix)]
    fn an_unreadable_config_still_expires_access_and_never_grants_it() {
        let mut h = Hosted::new();
        let path = h.hosting.path();
        let keys_path = h.hosting.keys_path(&h.id);
        let mut keys = h.hosting.keys(&h.id).unwrap();
        keys["expiresAt"] =
            json!((chrono::Utc::now() + chrono::Duration::milliseconds(700)).to_rfc3339());
        let sealed = json!({"sealed":storage::seal(&keys.to_string()).unwrap()});
        storage::write_atomic(&keys_path, sealed.to_string().as_bytes()).unwrap();
        assert_eq!(h.refresh(), ["host_stop", "host_start"]);
        set_readable(&path, false);
        assert!(h.refresh().is_empty());
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(h.refresh(), ["host_stop"]);

        // A failed start is due again, but the file cannot be read.
        let mut h = Hosted::new();
        let path = h.hosting.path();
        h.fail_start.set(true);
        let disabled = |h: &mut Hosted, disabled: bool| {
            config::dispatch(
                "config.agent_mutate",
                json!({"path":path,"action":"set_disabled","id":h.id,"value":{"disabled":disabled}}),
            )
            .unwrap();
            h.refresh()
        };
        assert_eq!(disabled(&mut h, true), ["host_stop"]);
        assert_eq!(disabled(&mut h, false), ["host_start"]);
        assert_eq!(h.state(), "error");
        h.fail_start.set(false);
        h.hosting.clock -= Duration::from_secs(11);
        set_readable(&path, false);
        assert!(h.refresh().is_empty());
        set_readable(&path, true);
        assert_eq!(h.refresh(), ["host_start"]);
    }

    #[test]
    #[cfg(unix)]
    fn unchanged_keys_are_unlocked_once_and_replaced_keys_at_once() {
        let mut h = Hosted::new();
        h.hosting.view();
        let keys_path = h.hosting.keys_path(&h.id);
        // Unlocking them again would fail and stop the game.
        set_readable(&keys_path, false);
        h.calls.borrow_mut().clear();
        for _ in 0..10 {
            h.hosting.refresh();
            assert!(h.hosting.view()[0]["serverFingerprint"].is_string());
        }
        let calls = h.calls.borrow().clone();
        assert!(calls.iter().all(|m| m == "host_peers"), "{calls:?}");
        set_readable(&keys_path, true);

        storage::write_atomic(&keys_path, b"{}").unwrap();
        assert_eq!(h.refresh(), ["host_stop"]);
        assert_eq!(h.state(), "error");
    }

    #[test]
    #[cfg(unix)]
    fn connection_times_are_saved_once_a_minute_and_when_hosting_stops() {
        let mut h = Hosted::new();
        let path = h.dir.path().join("hosting/connections.json");
        let mut connect = |time: &str| {
            *h.peers.borrow_mut() = json!({(&h.id):{"connected":{(&h.device):time}}});
            h.hosting.refresh();
            assert_eq!(h.hosting.view()[0]["approved"][0]["lastConnected"], time);
            std::fs::read_to_string(&path).unwrap()
        };
        assert!(connect("2026-01-01T00:00:00Z").contains("00:00:00Z"));
        assert!(connect("2026-01-01T00:00:05Z").contains("00:00:00Z"));
        h.hosting.connections_saved = Some(Instant::now() - CONNECTIONS_INTERVAL);
        h.hosting.refresh();
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("00:00:05Z"));
        // Quitting stops every game with one call, which has the final times.
        *h.peers.borrow_mut() = json!({(&h.id):{"connected":{(&h.device):"2026-01-01T00:00:10Z"}}});
        h.calls.borrow_mut().clear();
        h.hosting.shutdown().unwrap();
        assert_eq!(*h.calls.borrow(), ["host_stop_all"]);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("00:00:10Z"));
    }

    #[test]
    #[cfg(unix)]
    fn a_game_that_did_not_answer_a_friend_is_reported_until_it_restarts() {
        let mut h = Hosted::new();
        assert_eq!(h.hosting.view()[0]["dialFailed"], Value::Null);
        let time = "2026-01-01T00:00:00Z";
        *h.peers.borrow_mut() = json!({(&h.id):{"connected":{},"dialFailed":time}});
        h.refresh();
        assert_eq!(h.hosting.view()[0]["dialFailed"], time);
        *h.peers.borrow_mut() = Value::Null;
        let revoke = json!({"method":"revokeHostedDevice","id":h.id,"publicKey":h.device});
        h.hosting.command(&revoke, None).unwrap();
        assert_eq!(h.hosting.view()[0]["dialFailed"], Value::Null);
    }

    #[test]
    #[cfg(unix)]
    fn what_happens_to_a_hosted_game_is_recorded_for_the_host() {
        let mut h = Hosted::new();
        let log = |h: &mut Hosted| {
            let shown = h
                .hosting
                .command(&json!({"method":"hostedActivity"}), None)
                .unwrap();
            let mut lines: Vec<_> = rows(&shown)
                .iter()
                .map(|entry| text(entry, "message").to_owned())
                .collect();
            lines.reverse();
            lines
        };
        assert_eq!(
            log(&mut h),
            ["Started hosting Game", "Approved Friend for Game"]
        );
        let time = chrono::Utc::now().to_rfc3339();
        *h.peers.borrow_mut() = json!({(&h.id):{"connected":{(&h.device):time}}});
        h.refresh();
        *h.peers.borrow_mut() = Value::Null;
        let rename =
            json!({"method":"renameHostedDevice","id":h.id,"publicKey":h.device,"label":"Sam"});
        assert!(h.refresh().is_empty());
        h.calls.borrow_mut().clear();
        h.hosting.command(&rename, None).unwrap();
        assert!(!h
            .calls
            .borrow()
            .iter()
            .any(|m| m == "host_start" || m == "host_stop"));
        assert_eq!(h.hosting.view()[0]["approved"][0]["label"], "Sam");
        let revoke = json!({"method":"revokeHostedDevice","id":h.id,"publicKey":h.device});
        h.hosting.command(&revoke, None).unwrap();
        let expected = [
            "Started hosting Game",
            "Approved Friend for Game",
            "Friend started playing Game",
            "Renamed Friend to Sam on Game",
            "Removed Sam from Game",
        ];
        assert_eq!(log(&mut h), expected);
        assert!(h.hosting.command(&rename, None).is_err());

        // An unreadable file says nothing, and a new start continues.
        std::fs::write(h.hosting.path(), "{").unwrap();
        h.refresh();
        assert_eq!(
            h.hosting
                .history
                .as_ref()
                .unwrap()
                .newest(9, |_| true)
                .len(),
            5
        );
        let mut reopened = Hosting::new(h.dir.path().join("hosting"));
        reopened.refresh();
        assert!(reopened.issue.is_some());
        let saved = History::load(&h.dir.path().join("hosting").join(history::FILE)).unwrap();
        assert_eq!(saved.newest(9, |_| true).len(), 5);
    }

    #[test]
    #[cfg(unix)]
    fn quitting_with_a_broken_configuration_saves_the_visit_and_removes_nobody() {
        let mut h = Hosted::new();
        std::fs::write(h.hosting.path(), "{").unwrap();
        h.refresh();
        assert!(h.hosting.issue.is_some());
        let time = chrono::Utc::now().to_rfc3339();
        *h.peers.borrow_mut() = json!({(&h.id):{"connected":{(&h.device):time}}});
        h.hosting.shutdown().unwrap();
        let path = h.dir.path().join("hosting").join(history::FILE);
        let saved = History::load(&path).unwrap();
        let log: Vec<_> = saved.newest(9, |_| true);
        assert_eq!(log[0].message(), "Friend started playing Game");
        assert_eq!(log.len(), 3, "added, approved and played");
    }

    #[test]
    #[cfg(unix)]
    fn a_history_that_cannot_be_saved_never_affects_hosting() {
        let mut h = Hosted::new();
        let path = h.dir.path().join("hosting").join(history::FILE);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let time = chrono::Utc::now().to_rfc3339();
        *h.peers.borrow_mut() = json!({(&h.id):{"connected":{(&h.device):time}}});
        // Revoked in the same pass that first reports the visit.
        let revoke = json!({"method":"revokeHostedDevice","id":h.id,"publicKey":h.device});
        h.hosting.next_poll = Instant::now() + Duration::from_secs(60);
        h.hosting.command(&revoke, None).unwrap();
        assert!(rows(&h.hosting.view()[0]["approved"]).is_empty());
        let shown = h.hosting.activity().to_string();
        assert!(shown.contains("Friend started playing Game"), "{shown}");
        assert!(shown.contains("Removed Friend from Game"), "{shown}");
        std::fs::remove_dir(&path).unwrap();
        h.refresh();
        let saved = History::load(&path).unwrap();
        assert_eq!(saved.newest(9, |_| true).len(), 4);
    }

    #[test]
    #[cfg(unix)]
    fn replacing_an_invitation_restarts_the_game_with_a_protected_identity() {
        let mut h = Hosted::new();
        let old = h.hosting.keys(&h.id.clone()).unwrap();
        let replace = |hours: Value| json!({"method":"replaceHostedInvitation","id":h.id,"expiresInHours":hours});
        let (day, never, bad) = (replace(json!(24)), replace(Value::Null), replace(json!(0)));
        assert!(h.hosting.command(&bad, None).is_err());
        assert_eq!(h.hosting.keys(&h.id.clone()).unwrap(), old);

        h.calls.borrow_mut().clear();
        h.hosting.command(&day, None).unwrap();
        let effects: Vec<_> = h
            .calls
            .borrow()
            .iter()
            .filter(|m| matches!(m.as_str(), "host_start" | "host_stop"))
            .cloned()
            .collect();
        assert_eq!(effects, ["host_stop", "host_start"]);
        let new = h.hosting.keys(&h.id.clone()).unwrap();
        assert_ne!(new["privateKey"], old["privateKey"]);
        assert_ne!(new["presharedKey"], old["presharedKey"]);
        let raw = std::fs::read_to_string(h.hosting.keys_path(&h.id)).unwrap();
        assert!(raw.contains("sealed") && !raw.contains(text(&new, "privateKey")));
        let game = h.hosting.view()[0].clone();
        assert_eq!(game["state"], "serving");
        assert_eq!(game["expiresAt"], new["expiresAt"]);
        assert!(game["expiresAt"].is_string());
        assert_eq!(game["approved"][0]["publicKey"], h.device);

        // An expired invitation stops the game until it is replaced.
        let enable = |on: bool| json!({"method":"setHostingEnabled","id":h.id,"enabled":on});
        let (stop, start) = (enable(false), enable(true));
        let mut expired = new.clone();
        expired["expiresAt"] = json!("2026-01-01T00:00:00Z");
        let sealed = json!({"sealed":storage::seal(&expired.to_string()).unwrap()});
        let path = h.hosting.keys_path(&h.id);
        storage::write_atomic(&path, sealed.to_string().as_bytes()).unwrap();
        h.refresh();
        assert_ne!(h.state(), "serving");
        h.hosting.command(&stop, None).unwrap();
        assert_eq!(h.hosting.command(&start, None).unwrap_err(), EXPIRED);
        h.hosting.command(&never, None).unwrap();
        assert_eq!(h.state(), "serving");
        assert_eq!(h.hosting.view()[0]["expiresAt"], Value::Null);
    }

    #[test]
    #[cfg(unix)]
    fn any_game_can_be_hosted_by_its_port_and_protocol() {
        let mut h = Hosted::new();
        let region = json!({"RegionID":1,"Nodes":[{}]});
        let create = |proto: &str, port: u16| json!({"method":"createHostedGame","game":"custom","name":"Crusader","port":port,"proto":proto});
        for proto in ["", "icmp"] {
            assert!(h
                .hosting
                .command(&create(proto, 47624), Some(&region))
                .is_err());
        }
        for proto in ["tcp", "udp"] {
            let new = h
                .hosting
                .command(&create(proto, 47624), Some(&region))
                .unwrap();
            assert_eq!(new["checkPort"].is_null(), proto == "udp");
            let config = h.hosting.game(text(&new, "id")).unwrap();
            assert_eq!(config["protocol"], proto);
            assert_eq!(config["tunnelPort"], 47624);
            assert_eq!(config["dest"], "127.0.0.1:47624");
            let shown = h.hosting.view();
            let shown = rows(&shown).iter().find(|g| g["id"] == new["id"]).unwrap();
            assert_eq!(shown["game"], "custom");
            assert_eq!(shown["proto"], proto);
        }
    }

    #[test]
    #[cfg(unix)]
    fn sharing_reports_a_tunnel_that_did_not_start_and_keeps_the_game() {
        let mut h = Hosted::new();
        h.fail_start.set(true);
        let region = json!({"RegionID":1,"Nodes":[{}]});
        let create =
            json!({"method":"createHostedGame","game":"factorio","name":"Factory","port":34197});
        assert_eq!(
            h.hosting.command(&create, Some(&region)).unwrap_err(),
            NOT_STARTED
        );
        assert_eq!(rows(&h.hosting.view()).len(), 2);

        let id = h.id.clone();
        let enable = |on: bool| json!({"method":"setHostingEnabled","id":id,"enabled":on});
        h.hosting.command(&enable(false), None).unwrap();
        assert_eq!(
            h.hosting.command(&enable(true), None).unwrap_err(),
            NOT_STARTED
        );
        assert_eq!(h.hosting.game(&h.id).unwrap()["disabled"], false);
        h.hosting.command(&enable(false), None).unwrap();
        h.fail_start.set(false);
        h.hosting.clock -= Duration::from_secs(11);
        h.hosting.command(&enable(true), None).unwrap();
        let shown = h.hosting.view();
        assert!(rows(&shown).iter().all(|game| game["state"] != "error"));
    }

    #[test]
    fn sharing_a_lan_world_reports_a_tunnel_that_did_not_start() {
        let dir = tempfile::tempdir().unwrap();
        let port = Rc::new(std::cell::Cell::new(51000));
        let fail = Rc::new(std::cell::Cell::new(true));
        let (announced, reject) = (port.clone(), fail.clone());
        let _fake = bridge::fake::install(move |request| {
            Ok(match text(request, "method") {
                "lan_scan" | "lan_packets" => json!([{"name":"Cabin","port":announced.get()}]),
                "host_generate" => {
                    let secret = config::dispatch("config.new_id", Value::Null)?;
                    json!({"privateKey":secret,"presharedKey":secret})
                }
                "host_start" if reject.get() => return Err("test start failure".into()),
                _ => Value::Null,
            })
        });
        let mut hosting = Hosting::new(dir.path().join("hosting"));
        let region = json!({"RegionID":1,"Nodes":[{}]});
        let share = |hosting: &mut Hosting, to: u16| {
            port.set(to);
            hosting
                .command(&json!({"method":"scanLanWorlds"}), None)
                .unwrap();
            let share = json!({"method":"shareLanWorld","name":"Cabin","port":to});
            hosting.command(&share, Some(&region))
        };
        // Added, and then changed to the world's new port.
        for to in [51000, 52000] {
            assert_eq!(share(&mut hosting, to).unwrap_err(), NOT_STARTED);
            hosting.clock -= Duration::from_secs(11);
        }
        fail.set(false);
        share(&mut hosting, 53000).unwrap();
        assert_eq!(rows(&hosting.view()).len(), 1);
        assert_eq!(hosting.view()[0]["port"], 53000);
    }

    fn generated_public_key() -> String {
        let mut key = String::from("nodekey:");
        for _ in 0..6 {
            key.push_str(
                config::dispatch("config.new_id", Value::Null)
                    .unwrap()
                    .as_str()
                    .unwrap(),
            );
        }
        key.truncate("nodekey:".len() + 64);
        key
    }

    #[test]
    fn a_hosted_game_cannot_reconcile_to_a_non_loopback_destination() {
        let mut host = Hosting::new(PathBuf::new());
        assert!(host
            .observe(
                &json!([{
                    "id":"game","name":"Example","type":"factorio","protocol":"udp",
                    "tunnelPort":34197,"dest":"192.0.2.2:34197","devices":[]
                }]),
                &BTreeSet::new()
            )
            .is_err());
    }
}
