//! Rust desktop application host. One lock serializes policy and ordered effects.
//! Go callbacks only enqueue snapshots, so closure barriers cannot reenter it.
use crate::{bridge, hosting::Hosting};
use crate::{
    minecraft_lists::ListSync,
    presence::{Presence, RequestNotices},
    startup::{Failure, Reason},
};
use gamelink_core::{client_lifecycle, config, desktop, launch, pure, storage};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU8, Ordering},
        Condvar, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, String>;
static APP: OnceLock<Mutex<Option<App>>> = OnceLock::new();
/// Set when the worker has something to do before its next regular pass.
static WORK: Mutex<bool> = Mutex::new(false);
static WORK_ADDED: Condvar = Condvar::new();
/// The last known `Disconnects`, for the UI thread, which must not wait for APP.
static DISCONNECTS: AtomicU8 = AtomicU8::new(0);
type Host = Mutex<Option<App>>;
/// The log may grow to this size, and one older file of that size is kept.
const LOG_LIMIT: u64 = 2 << 20;
/// "Keep trying" waits this long between two attempts. An attempt asks the host
/// for about ten seconds, and a host only notes a few new devices per second.
const RETRY_PAUSE: Duration = Duration::from_secs(20);
const RETRY_LIMIT: Duration = Duration::from_secs(5 * 60);
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
fn policy(method: &str, v: Value) -> Result<Value> {
    desktop::dispatch(method, v)
}
#[derive(Default, serde::Deserialize, serde::Serialize)]
#[serde(default, rename_all = "camelCase")]
struct SettingsInput {
    demo_mode: bool,
    auto_reconnect: bool,
    check_on_startup: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    check_for_updates: Option<bool>,
    verbose_logging: bool,
    allow_local_relay: bool,
    minecraft_server_list: bool,
    prism_instances_dir: String,
    presence_notifications: bool,
    join_request_notifications: bool,
    game_executables: Option<BTreeMap<String, String>>,
    game_launch_args: Option<BTreeMap<String, String>>,
}
#[derive(Default, serde::Deserialize, serde::Serialize)]
#[serde(default, rename_all = "camelCase")]
struct FormInput {
    name: String,
    description: String,
    game: String,
    proto: String,
    port: i64,
    local_port: i64,
    address: String,
}
#[derive(Default, serde::Deserialize, serde::Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Request {
    method: String,
    id: String,
    text: String,
    name: String,
    description: String,
    local_port: i64,
    port: i64,
    game: String,
    public_key: String,
    request_id: Option<u64>,
    label: String,
    enabled: Option<bool>,
    limit: i64,
    replace: String,
    form: FormInput,
    settings: SettingsInput,
}
pub fn release_check_dir() -> Option<PathBuf> {
    let lock = APP.get()?.lock().ok()?;
    let app = lock.as_ref()?;
    (app.cfg["settings"]["checkForUpdates"] == true).then(|| app.dir.clone())
}
pub fn log_release_check_error(error: &'static str) {
    let Some(lock) = APP.get().and_then(|app| app.lock().ok()) else {
        return;
    };
    if let Some(app) = lock.as_ref() {
        write_log(&app.dir, &format!("[debug] release check: {error}"));
    }
}

/// Whose connections end if GameLink closes now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Disconnects {
    pub friends: bool,
    pub player: bool,
}
impl Disconnects {
    fn of<'a>(friends: bool, mut connections: impl Iterator<Item = &'a Value>) -> Self {
        Self {
            friends,
            player: connections.any(|state| {
                state["tunnel"] == true
                    && state["demo"] != true
                    && matches!(
                        text(&state["status"], "state"),
                        "connected" | "reconnecting"
                    )
            }),
        }
    }
    pub fn current() -> Self {
        let bits = DISCONNECTS.load(Ordering::Acquire);
        Self {
            friends: bits & 1 != 0,
            player: bits & 2 != 0,
        }
    }
    pub fn warning(self) -> Option<&'static str> {
        match (self.friends, self.player) {
            (true, true) => {
                Some("Friends playing through this PC and your own game will be disconnected.")
            }
            (true, false) => Some("Friends playing through this PC will be disconnected."),
            (false, true) => Some("Your game will be disconnected from the server."),
            (false, false) => None,
        }
    }
}

/// Lets the worker rest: briefly while a connection is being made or checked,
/// otherwise until its next one-second pass or until `call` has work for it.
pub fn wait_for_work() {
    let busy = APP
        .get()
        .and_then(|app| app.lock().ok())
        .is_some_and(|app| app.as_ref().is_some_and(App::busy));
    let delay = Duration::from_millis(if busy { 100 } else { 1000 });
    if let Ok(work) = WORK.lock() {
        if let Ok((mut work, _)) = WORK_ADDED.wait_timeout_while(work, delay, |work| !*work) {
            *work = false;
        }
    }
}
pub fn wake_worker() {
    if let Ok(mut work) = WORK.lock() {
        *work = true;
        WORK_ADDED.notify_all();
    }
}

pub fn open() -> std::result::Result<(), Failure> {
    let mut lock = APP
        .get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|_| Failure::other("desktop host unavailable", None))?;
    if lock.is_some() {
        return Err(Failure::other("desktop is already initialized", None));
    }
    *lock = Some(App::open()?);
    Ok(())
}
pub fn call(request: Value) -> Result<Value> {
    call_in(APP.get_or_init(|| Mutex::new(None)), request)
}

fn call_in(host: &Host, request: Value) -> Result<Value> {
    if serde_json::to_vec(&request)
        .map_err(|_| "invalid desktop request")?
        .len()
        > bridge::MAX_INPUT
    {
        return Err("desktop request exceeds size limit".into());
    }
    let request: Request =
        serde_json::from_value(request).map_err(|_| "invalid desktop request")?;
    let request = serde_json::to_value(request).map_err(|_| "invalid desktop request")?;
    let id = text(&request, "id");
    match text(&request, "method") {
        "shutdown" => shutdown(host).map(|()| Value::Null),
        "updates" => locked(host, false, |app| app.command(&request, None)),
        "check" => check_and_wait(host, id, &request),
        "launchGame" => {
            let plan = with_app(host, |app| app.command(&request, None))?;
            launch(host, id, &plan)
        }
        "createHostedGame" | "shareLanWorld" => {
            let mut result = with_app(host, |app| app.command(&request, None))?;
            if result["resolveRelay"] == true {
                let region = bridge::call(json!({"method":"host_resolve"}))?;
                result = with_app(host, |app| app.command(&request, Some(&region)))?;
            }
            Ok(with_port_warning(result))
        }
        _ => with_app(host, |app| app.command(&request, None)),
    }
}

/// Runs `work` with the application lock and wakes the worker if that left
/// something to do.
fn with_app<T>(host: &Host, work: impl FnOnce(&mut App) -> Result<T>) -> Result<T> {
    locked(host, true, work)
}

/// Runs `work` with the application lock, and then finishes the connections it
/// ended without that lock: closing one can take seconds.
fn locked<T>(host: &Host, wake: bool, work: impl FnOnce(&mut App) -> Result<T>) -> Result<T> {
    let mut lock = host.lock().map_err(|_| "desktop host unavailable")?;
    let app = lock.as_mut().ok_or("desktop is not initialized")?;
    let result = work(app);
    let stops = std::mem::take(&mut app.stops);
    app.announce();
    let wake = wake && (app.updates != 0 || app.busy());
    drop(lock);
    if wake {
        wake_worker();
    }
    for (id, generation) in stops {
        let _ = bridge::call(json!({"method":"stop","id":id,"generation":generation}));
        let mut lock = host.lock().map_err(|_| "desktop host unavailable")?;
        if let Some(app) = lock.as_mut() {
            app.stopped(&id, generation);
        }
    }
    result
}

fn shutdown(host: &Host) -> Result<()> {
    let mut lock = host.lock().map_err(|_| "desktop host unavailable")?;
    let Some(mut app) = lock.take() else {
        return Ok(());
    };
    DISCONNECTS.store(0, Ordering::Release);
    app.shutdown()
}

/// A check returns its result, but holds no lock while it waits for it, so
/// that another command can cancel it.
fn check_and_wait(host: &Host, id: &str, request: &Value) -> Result<Value> {
    let (already_checking, mut check) = with_app(host, |app| {
        let running = |app: &App| {
            app.states
                .get(id)
                .is_some_and(|state| !state["probe"].is_null())
        };
        let before = running(app);
        Ok((before, app.command(request, None)?))
    })?;
    while !already_checking && check["state"] == "checking" {
        std::thread::sleep(Duration::from_millis(20));
        check = locked(host, false, |app| {
            app.pump()?;
            Ok(app.step(id, json!({"type":"view"}))?["check"].clone())
        })
        .or_else(|error| match host.lock() {
            Ok(lock) if lock.is_none() => Ok(json!({"state":"unknown"})),
            _ => Err(error),
        })?;
    }
    Ok(check)
}

/// Starting a program can wait for a Windows permission prompt.
fn launch(host: &Host, id: &str, plan: &Value) -> Result<Value> {
    if plan["waitForList"] == true {
        // Minecraft reads its server list when it starts.
        with_app(host, |app| Ok(app.minecraft.shared()))?.wait();
        with_app(host, |app| app.still_connected(id, plan))?;
    }
    #[cfg(test)]
    std::thread::sleep(tests::LAUNCH_TAKES.get());
    launch::dispatch(
        if plan["kind"] == "uri" {
            "launch.uri"
        } else {
            "launch.program"
        },
        json!({"exe":plan["target"],"uri":plan["target"],"args":plan["args"]}),
    )
    .map_err(|e| format!("could not start the game: {e}"))?;
    with_app(host, |app| Ok(app.launched(id, plan)))
}

/// Tells the host if nothing answers on the port of a new TCP game. That is
/// only a warning, because the game may well be started later.
fn with_port_warning(mut result: Value) -> Value {
    let port = result["checkPort"].as_u64().unwrap_or(0) as u16;
    if let Some(result) = result.as_object_mut() {
        result.remove("checkPort");
    }
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    if port != 0 && std::net::TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_err()
    {
        result["warning"] = json!(format!(
            "Nothing is answering on port {port} yet. Start the game server, or check that this is its port."
        ));
    }
    result
}

/// The next desktop notification that is due.
pub fn take_notification() -> Option<String> {
    let mut lock = APP.get()?.lock().ok()?;
    lock.as_mut()?.take_notification(Instant::now())
}

fn append_log(dir: &Path, lines: &str) {
    use std::io::Write;
    let path = dir.join("gamelink.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_LIMIT) {
        // The start of a connection problem is often in the older file.
        if std::fs::rename(&path, dir.join("gamelink.log.1")).is_err() {
            let _ = std::fs::remove_file(&path);
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(path) {
        let _ = file.write_all(lines.as_bytes());
    }
}

pub fn write_log(dir: &Path, line: &str) {
    let time = chrono::Local::now().format("%H:%M:%S%.3f");
    append_log(dir, &format!("{time} {line}\n"));
}

/// Held while this process uses the profile folder. Two processes would each
/// write their own copy of the whole configuration.
pub(crate) struct ProfileLock(std::fs::File);
impl ProfileLock {
    pub(crate) fn acquire(dir: &Path) -> std::result::Result<Option<Self>, Failure> {
        let path = dir.join("gamelink.lock");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(|e| {
            Failure::other(format!("could not open {}: {e}", path.display()), Some(dir))
        })?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(std::fs::TryLockError::WouldBlock) => Err(Failure {
                reason: Reason::AlreadyRunning,
                dir: Some(dir.to_owned()),
            }),
            // Some network folders have no locks. GameLink still works there.
            Err(std::fs::TryLockError::Error(_)) => Ok(None),
        }
    }
}
impl Drop for ProfileLock {
    fn drop(&mut self) {
        // A game that is being started can briefly hold a copy of the handle.
        let _ = self.0.unlock();
    }
}

struct App {
    dir: PathBuf,
    cfg: Value,
    identity: Value,
    states: BTreeMap<String, Value>,
    activity: Vec<Value>,
    timers: BTreeMap<String, (u64, Instant, u16)>,
    resources: BTreeMap<String, u64>,
    updates: u64,
    startup: Option<Instant>,
    checks: Vec<String>,
    hosting: Hosting,
    minecraft: ListSync,
    presence: Presence,
    request_notices: RequestNotices,
    /// Devices waiting for approval on games hosted here, as last announced.
    join_requests: usize,
    /// Who a closing window would disconnect, as last announced.
    announced: Disconnects,
    /// Connections and checks to stop once the application lock is free.
    stops: Vec<(String, u64)>,
    /// Those that have not finished stopping. The next connection or check of
    /// the same server waits for that in `waiting`.
    closing: BTreeMap<String, u64>,
    waiting: BTreeMap<String, Value>,
    keep_trying: Option<KeepTrying>,
    /// Relay and key facts per server ID, with the sealed address they belong
    /// to, so that showing a list does not unlock every address again.
    details: BTreeMap<String, (String, Value)>,
    /// Fields are dropped in this order, so this must stay last: dropping
    /// `minecraft` finishes a sync that writes to the profile, and another
    /// GameLink may use the folder as soon as this lock is gone.
    _profile: Option<ProfileLock>,
}

/// Repeats a connection attempt that the server did not answer, usually while
/// its host has yet to approve this device.
struct KeepTrying {
    id: String,
    until: Instant,
    until_time: String,
    next: Option<Instant>,
}

/// Commands that only look. Any other one is the user moving on to something
/// else, which ends "Keep trying".
fn is_passive(method: &str) -> bool {
    matches!(
        method,
        "updates"
            | "version"
            | "identity"
            | "paths"
            | "overview"
            | "servers"
            | "settings"
            | "activity"
            | "diagnostics"
            | "previewInvite"
            | "hostedGames"
            | "hostedActivity"
            | "scanLanWorlds"
            | "stopLanScan"
    )
}

/// Whether the player would take these two for the same server. Never enough to
/// replace one without asking: the sender chooses the name.
fn same_name(a: &Value, b: &Value) -> bool {
    text(a, "name").trim().to_lowercase() == text(b, "name").trim().to_lowercase()
        && a["game"] == b["game"]
}

impl App {
    fn open() -> std::result::Result<Self, Failure> {
        bridge::call(json!({"method":"init"})).map_err(|e| Failure::other(e, None))?;
        let result = Self::load();
        if result.is_err() {
            let _ = bridge::call(json!({"method":"shutdown"}));
        }
        result
    }
    fn load() -> std::result::Result<Self, Failure> {
        let dir = if let Some(dir) = std::env::var_os("GAMELINK_HOME").filter(|s| !s.is_empty()) {
            PathBuf::from(dir)
        } else {
            #[cfg(windows)]
            let base = std::env::var_os("APPDATA");
            #[cfg(not(windows))]
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|p| PathBuf::from(p).join(".config").into_os_string())
                });
            let base =
                base.ok_or_else(|| Failure::other("cannot find a configuration directory", None))?;
            PathBuf::from(base).join("GameLink")
        };
        Self::load_in(dir)
    }
    fn load_in(dir: PathBuf) -> std::result::Result<Self, Failure> {
        storage::ensure_dir(&dir).map_err(|e| Failure::other(e, Some(&dir)))?;
        let profile = ProfileLock::acquire(&dir)?;
        let path = dir.join("identity.json");
        let identity =
            storage::dispatch("storage.identity_load", json!({"path":path})).map_err(|error| {
                Failure {
                    reason: if error.contains(storage::IDENTITY_LOCKED) {
                        Reason::LockedIdentity(error)
                    } else {
                        Reason::Other(error)
                    },
                    dir: Some(dir.clone()),
                }
            })?;
        Self::load_with(dir.clone(), profile, identity)
            .map_err(|error| Failure::other(error, Some(&dir)))
    }
    fn load_with(dir: PathBuf, profile: Option<ProfileLock>, mut identity: Value) -> Result<Self> {
        let path = dir.join("identity.json");
        let created = identity["missing"] == true;
        if created {
            identity = bridge::call(json!({"method":"generate"}))?;
            identity["created"] = json!(now());
            storage::dispatch(
                "storage.identity_save",
                json!({"path":path,"privateKey":identity["privateKey"],"created":identity["created"]}),
            )?;
        }
        identity["publicKey"] =
            bridge::call(json!({"method":"identity","privateKey":identity["privateKey"]}))
                .map_err(|e| format!("identity file {} cannot be used: {e}", path.display()))?;
        identity
            .as_object_mut()
            .ok_or("invalid identity")?
            .remove("privateKey");
        let cfg_path = dir.join("config.json");
        let config_path = cfg_path
            .to_str()
            .ok_or("configuration path is not valid UTF-8")?;
        let opened = config::dispatch("config.client_open", json!({"path":config_path}))?;
        let cfg = config::assign_client_ports(config_path, opened.clone())?;
        // Migration resets a pinned port that clashes with another server's.
        let reset_pins = rows(&opened["servers"])
            .iter()
            .zip(rows(&cfg["servers"]))
            .filter(|(before, after)| {
                before["localPort"].as_u64().is_some_and(|p| p != 0) && after["localPort"] == 0
            })
            .map(|(before, _)| {
                format!(
                    "Server “{}” had local port {}, which another saved server already uses; it now uses an automatic port",
                    text(before, "name"),
                    before["localPort"]
                )
            })
            .collect::<Vec<_>>();
        let activity = storage::read_bounded(&dir.join("activity.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok())
            .unwrap_or_default();
        let activity = activity
            .into_iter()
            .rev()
            .take(200)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let startup = if cfg["settings"]["checkOnStartup"] == true {
            Some(Instant::now() + Duration::from_millis(1500))
        } else {
            None
        };
        let hosting = Hosting::new(dir.join("hosting"));
        let minecraft = ListSync::new(dir.clone());
        let mut app = Self {
            dir,
            _profile: profile,
            cfg,
            identity,
            states: BTreeMap::new(),
            activity,
            timers: BTreeMap::new(),
            resources: BTreeMap::new(),
            updates: 0,
            startup,
            checks: vec![],
            hosting,
            minecraft,
            presence: Presence::default(),
            request_notices: RequestNotices::default(),
            join_requests: 0,
            announced: Disconnects::default(),
            stops: vec![],
            closing: BTreeMap::new(),
            waiting: BTreeMap::new(),
            keep_trying: None,
            details: BTreeMap::new(),
        };
        app.minecraft.refresh(&app.cfg);
        app.presence.set_enabled(
            app.cfg["settings"]["presenceNotifications"] == true,
            Instant::now(),
        );
        app.request_notices
            .set_enabled(app.cfg["settings"]["joinRequestNotifications"] == true, 0);
        if app.cfg["settings"]["verboseLogging"] == true {
            bridge::call(json!({"method":"verbose","verbose":true}))?;
        }
        if created {
            app.add_log("info", "", "Created this device's identity");
        }
        for message in reset_pins {
            app.add_log("warning", "", &message);
        }
        Ok(app)
    }
    fn shutdown(&mut self) -> Result<()> {
        self.timers.clear();
        self.checks.clear();
        self.startup = None;
        self.keep_trying = None;
        let mut failure = self.hosting.shutdown().err();
        for id in self.states.keys().cloned().collect::<Vec<_>>() {
            if let Err(error) = self.step(&id, json!({"type":"close"})) {
                failure = Some(error);
            }
        }
        // This closes every connection at once, and waits for all of them.
        self.stops.clear();
        self.waiting.clear();
        bridge::call(json!({"method":"shutdown"}))?;
        failure.map_or(Ok(()), Err)
    }
    fn add_log(&mut self, kind: &str, id: &str, message: &str) {
        let message = pure::dispatch("security.redact", json!({"text":message,"secrets":[]}))
            .unwrap_or(json!("[redacted]"));
        self.activity
            .push(json!({"time":now(),"kind":kind,"serverId":id,"message":message}));
        if self.activity.len() > 200 {
            self.activity.remove(0);
        }
        self.save_activity();
        self.updates |= 2;
    }
    /// Whether something is about to happen that the user is waiting for.
    fn busy(&self) -> bool {
        !self.timers.is_empty()
            || !self.checks.is_empty()
            || self.startup.is_some()
            || self
                .states
                .values()
                .any(|state| state["pending"] == true || !state["probe"].is_null())
    }
    fn disconnects(&self) -> Disconnects {
        Disconnects::of(self.hosting.serving(), self.states.values())
    }
    /// Notes changes that the window shows and that no command reports itself.
    fn announce(&mut self) {
        self.publish_disconnects();
        let requests = self.hosting.join_requests().count;
        if self.join_requests != requests {
            self.join_requests = requests;
            self.updates |= 1;
        }
    }
    fn publish_disconnects(&mut self) {
        let now = self.disconnects();
        if self.announced != now {
            self.announced = now;
            self.updates |= 1;
        }
        let bits = u8::from(now.friends) | u8::from(now.player) << 1;
        DISCONNECTS.store(bits, Ordering::Release);
    }
    fn save_activity(&self) {
        if let Ok(bytes) = serde_json::to_vec(&self.activity) {
            let _ = storage::write_atomic(&self.dir.join("activity.json"), &bytes);
        }
    }
    fn server(&self, id: &str) -> Result<Value> {
        rows(&self.cfg["servers"])
            .iter()
            .find(|s| s["id"] == id)
            .cloned()
            .ok_or("server not found".into())
    }
    fn mutate(&mut self, action: &str, id: &str, value: Value) -> Result<Value> {
        let result = config::dispatch(
            "config.client_mutate",
            json!({"path":self.dir.join("config.json"),"config":self.cfg,"action":action,"id":id,"value":value}),
        )?;
        self.cfg = result["config"].clone();
        Ok(result["result"].clone())
    }
    /// The loopback port a server's Minecraft list entry should use: the port
    /// its live tunnel actually bound (it differs from `stablePort` after a
    /// fallback), otherwise the stable port.
    fn list_port(&self, server: &Value) -> Value {
        self.states
            .get(text(server, "id"))
            .filter(|state| state["tunnel"] == true)
            .map(|state| &state["status"]["localPort"])
            .filter(|port| port.as_u64().is_some_and(|p| p != 0))
            .unwrap_or(&server["stablePort"])
            .clone()
    }
    fn refresh_minecraft_lists(&mut self) {
        let mut cfg = self.cfg.clone();
        for server in cfg["servers"].as_array_mut().into_iter().flatten() {
            server["stablePort"] = self.list_port(server);
        }
        self.minecraft.refresh(&cfg);
        self.updates |= 5;
    }
    fn minecraft_listed(&self) -> bool {
        self.minecraft.listed(text(
            &self.cfg["settings"]["gameExecutables"],
            "minecraft-java",
        ))
    }
    fn settings_view(&self) -> Result<Value> {
        let mut settings = policy(
            "desktop.settings_view",
            json!({"settings":self.cfg["settings"]}),
        )?;
        settings["minecraftSyncError"] = json!(self.minecraft.error());
        settings["canCheckForUpdates"] = json!(gamelink_core::update::can_check());
        Ok(settings)
    }
    fn address(&self, id: &str) -> Result<String> {
        let server = self.server(id)?;
        pure::check_invite_expiry(&server["expiresAt"])?;
        storage::unseal(text(&server, "addr"))
    }
    fn validate(&self, address: &str, allow: bool) -> Result<Value> {
        bridge::call(json!({"method":"validate","address":address,"allowLocalRelay":allow}))
    }
    fn step(&mut self, id: &str, mut event: Value) -> Result<Value> {
        if matches!(
            text(&event, "type"),
            "view" | "join" | "check" | "disconnect" | "remove" | "close" | "edit_port"
        ) && event.get("liveStatus").is_none()
        {
            let stats = bridge::call(json!({"method":"stats"}))?;
            if !stats[id].is_null() {
                event["liveStatus"] = stats[id].clone();
            }
        }
        let result = client_lifecycle::reduce(json!({"state":self.states.get(id),"event":event}))?;
        self.states.insert(id.into(), result["state"].clone());
        if let Some(error) = result["error"].as_str().filter(|s| !s.is_empty()) {
            return Err(error.into());
        }
        for effect in rows(&result["effects"]) {
            let generation = effect["generation"].as_u64().unwrap_or(0);
            match text(effect, "type") {
                "stop" | "cancel_probe" => {
                    self.stop(id, generation);
                    if self
                        .presence
                        .active
                        .as_ref()
                        .is_some_and(|(server, current)| server == id && *current == generation)
                    {
                        self.presence.active = None;
                    }
                    if self.timers.get(id).is_some_and(|t| t.0 == generation) {
                        self.timers.remove(id);
                    }
                }
                _ => (),
            }
        }
        for log in rows(&result["logs"]) {
            self.add_log(text(log, "kind"), id, text(log, "message"));
        }
        if result["notify"] == true {
            self.updates |= 1;
        }
        Ok(result)
    }
    fn generation(result: &Value, kind: &str) -> Option<u64> {
        rows(&result["effects"])
            .iter()
            .find(|e| e["type"] == kind)
            .and_then(|e| e["generation"].as_u64())
    }
    /// Ends a connection or check. `with_app` does so when the lock is free.
    fn stop(&mut self, id: &str, generation: u64) {
        if self.resources.get(id) != Some(&generation) {
            return;
        }
        self.resources.remove(id);
        if self.waiting.remove(id).is_none() {
            self.closing.insert(id.into(), generation);
            self.stops.push((id.into(), generation));
        }
    }
    fn stop_retiring(&mut self, id: &str) {
        if let Some(&generation) = self.resources.get(id) {
            self.stop(id, generation);
        }
        self.timers.remove(id);
    }
    /// A stop has finished, so what was waiting for it can begin.
    fn stopped(&mut self, id: &str, generation: u64) {
        if self.closing.get(id) == Some(&generation) {
            self.closing.remove(id);
        }
        if let Some(request) = self.waiting.remove(id) {
            // A failure is shown on the server's card.
            let _ = self.begin(request);
        }
    }
    /// Starts a connection or check, after the previous one of this server.
    fn begin(&mut self, request: Value) -> Result<()> {
        let id = text(&request, "id").to_owned();
        let generation = request["generation"].as_u64().unwrap_or(0);
        self.resources.insert(id.clone(), generation);
        if self.closing.contains_key(&id) {
            self.waiting.insert(id, request);
            return Ok(());
        }
        let joining = request["method"] == "join";
        let Err(error) = bridge::call(request) else {
            return Ok(());
        };
        // Nothing was started, so no end will be reported. Report it here, so
        // that the display does not stay at "connecting" and a retry works.
        self.resources.remove(&id);
        let ended = if joining {
            json!({"type":"join_end","generation":generation,"failed":true,"error":error,"now":now()})
        } else {
            json!({"type":"check_end","generation":generation,"outcome":"start_error","now":now()})
        };
        self.step(&id, ended)?;
        Err(error)
    }
    fn expired(server: &Value) -> bool {
        pure::check_invite_expiry(&server["expiresAt"]).is_err()
    }
    /// The connected game, if any, that would lose traffic to a check of this
    /// server. All connections of this device share one key, and a relay sends
    /// replies for a key to whichever of them wrote last.
    fn disturbs(&mut self, id: &str) -> Option<String> {
        let relayed: Vec<_> = rows(&self.cfg["servers"])
            .iter()
            .filter(|server| {
                self.states.get(text(server, "id")).is_some_and(|state| {
                    server["id"] != id
                        && state["tunnel"] == true
                        && state["status"]["path"] == "relay"
                })
            })
            .cloned()
            .collect();
        if relayed.is_empty() {
            return None;
        }
        let target = self.server(id).ok()?;
        let relays = self.details(&target)["relayHosts"].clone();
        relayed.into_iter().find_map(|server| {
            let busy = self.details(&server)["relayHosts"].clone();
            rows(&relays)
                .iter()
                .any(|relay| rows(&busy).contains(relay))
                .then(|| text(&server, "name").to_owned())
        })
    }
    fn join(&mut self, id: &str) -> Result<()> {
        self.attempt(id, false)
    }
    fn attempt(&mut self, id: &str, quiet: bool) -> Result<()> {
        if id.starts_with("demo-") {
            let info = demo_info(id);
            let result=self.step(id,json!({"type":"demo_join","enabled":self.cfg["settings"]["demoMode"]==true,"valid":!info.is_null()}))?;
            self.stop_retiring(id);
            if let Some(generation) = Self::generation(&result, "start_timer") {
                self.timers.insert(
                    id.into(),
                    (
                        generation,
                        Instant::now() + Duration::from_millis(900),
                        info["defaultPort"].as_u64().unwrap_or(0) as u16,
                    ),
                );
            }
            return Ok(());
        }
        let server = self.server(id)?;
        if Self::expired(&server) {
            self.step(id, json!({"type":"expired","now":now()}))?;
        }
        let address = self.address(id)?;
        let result = self.step(
            id,
            json!({"type":"join","name":server["name"],"quiet":quiet}),
        )?;
        self.stop_retiring(id);
        if let Some(generation) = Self::generation(&result, "start_join") {
            if server["game"] == "minecraft-java"
                && self.cfg["settings"]["minecraftServerList"] == true
            {
                self.refresh_minecraft_lists();
            }
            let params = policy("desktop.join_parameters", json!({"server":server}))?;
            let reserved = rows(&self.cfg["servers"])
                .iter()
                .filter(|row| row["id"] != id)
                .filter_map(|row| row["stablePort"].as_u64())
                .collect::<Vec<_>>();
            let options = json!({"Name":server["name"],"Game":server["game"],"Proto":server["proto"],"TunnelPort":server["port"],"LocalPort":server["localPort"],"PreferPort":params["preferPort"],"ReservedPorts":reserved,"AutoReconnect":self.cfg["settings"]["autoReconnect"]});
            self.begin(
                json!({"method":"join","id":id,"generation":generation,"address":address,"allowLocalRelay":self.cfg["settings"]["allowLocalRelay"],"options":options}),
            )?;
        }
        Ok(())
    }
    fn check(&mut self, id: &str) -> Result<Value> {
        let server = match self.server(id) {
            Ok(s) => s,
            Err(_) => return Ok(json!({"state":"unknown"})),
        };
        let connected = self
            .states
            .get(id)
            .is_some_and(|state| state["pending"] == true || state["tunnel"] == true);
        if !connected && Self::expired(&server) {
            return Ok(self.step(id, json!({"type":"expired","now":now()}))?["result"].clone());
        }
        let result = self.step(
            id,
            json!({"type":"check","name":server["name"],"now":now()}),
        )?;
        if let Some(generation) = Self::generation(&result, "start_probe") {
            self.stop_retiring(id);
            let Ok(address) = self.address(id) else {
                return Ok(self.step(id,json!({"type":"check_end","generation":generation,"outcome":"address_error","now":now()}))?["result"].clone());
            };
            self.begin(
                json!({"method":"check","id":id,"generation":generation,"address":address,"options":{"Game":server["game"],"Proto":server["proto"],"TunnelPort":server["port"]},"allowLocalRelay":self.cfg["settings"]["allowLocalRelay"]}),
            )?;
        } else if result["connection"]["state"] == "connected" {
            if let Some(online) = self.is_online(id, &result["result"], true) {
                self.presence.observe(id, online, Instant::now());
            }
        }
        Ok(result["result"].clone())
    }
    /// A check the player asked for. It says so if it was skipped.
    fn manual_check(&mut self, id: &str) -> Result<Value> {
        let idle = self.states.get(id).is_none_or(|state| {
            state["probe"].is_null() && state["tunnel"] != true && state["pending"] != true
        });
        if let Some(game) = idle.then(|| self.disturbs(id)).flatten() {
            let name = text(&self.server(id)?, "name").to_owned();
            let mut check = self.step(id, json!({"type":"view"}))?["check"].clone();
            check["skipped"] = json!(format!(
                "“{name}” was not checked. It uses the same relay as “{game}”, and a check now could make your game lag."
            ));
            return Ok(check);
        }
        self.check(id)
    }
    /// What a check says about whether the game can be played. None if it says
    /// nothing. Bedrock and Factorio answer checks when they run. For other
    /// games a silent answer still means that the host is online.
    fn is_online(&self, id: &str, check: &Value, agent_answered: bool) -> Option<bool> {
        match text(check, "state") {
            "online" => Some(true),
            "offline" | "unreachable" => Some(false),
            "unknown" if agent_answered => self
                .server(id)
                .is_ok_and(|s| !matches!(text(&s, "game"), "minecraft-bedrock" | "factorio"))
                .then_some(true),
            _ => None,
        }
    }
    fn take_notification(&mut self, now: Instant) -> Option<String> {
        let waiting = self.hosting.join_requests();
        if self.request_notices.take(now, waiting.newest) {
            let who = match waiting.count {
                1 => "Someone wants".to_owned(),
                n => format!("{n} devices want"),
            };
            let game = match waiting.game {
                Some(name) => format!("“{name}”"),
                None => "your games".into(),
            };
            return Some(format!("{who} to join {game}. Open People to review."));
        }
        let id = self.presence.take_notice(now)?;
        let server = self.server(&id).ok()?;
        let answered = self
            .states
            .get(&id)
            .is_some_and(|state| state["check"]["state"] == "online");
        Some(if answered {
            format!("{} is online", text(&server, "name"))
        } else {
            format!("The host of {} is online", text(&server, "name"))
        })
    }
    /// Makes the next "Keep trying" attempt if it is due, or gives up.
    fn try_again(&mut self, now: Instant) -> Result<()> {
        let Some(trying) = &mut self.keep_trying else {
            return Ok(());
        };
        let id = trying.id.clone();
        let state = self.states.get(&id).unwrap_or(&Value::Null);
        if state["pending"] == true {
            return Ok(());
        }
        let refused = state["tunnel"] != true && state["phase"] == "unreachable";
        let next = *trying.next.get_or_insert(now + RETRY_PAUSE);
        if refused && now < next && now < trying.until {
            return Ok(());
        }
        trying.next = None; // the pause starts when this attempt has ended
        let expired = refused && now >= trying.until;
        let game = self.disturbs(&id);
        // A failure to start is shown on the card, and ends this.
        if refused && !expired && game.is_none() && self.attempt(&id, true).is_ok() {
            return Ok(());
        }
        self.keep_trying = None;
        self.updates |= 1;
        let why = match game {
            _ if expired => "The server did not answer".into(),
            Some(game) if refused => {
                format!("It uses the same relay as “{game}”, which could make your game lag")
            }
            _ => return Ok(()),
        };
        let name = text(&self.server(&id)?, "name").to_owned();
        self.add_log(
            "warning",
            &id,
            &format!("Stopped trying to reach “{name}”. {why}"),
        );
        Ok(())
    }
    fn pump(&mut self) -> Result<()> {
        let events = bridge::call(json!({"method":"events"}))?;
        // A terminal callback carries its final status. Process statuses before
        // terminal events even when Go map iteration returns the opposite order.
        for terminal in [false, true] {
            for callback in rows(&events) {
                let kind = text(callback, "kind");
                if kind == "log" {
                    if terminal {
                        let log = &callback["value"];
                        let mut lines = String::new();
                        for line in rows(&log["lines"]).iter().filter_map(Value::as_str) {
                            lines.push_str(line);
                            lines.push('\n');
                        }
                        append_log(&self.dir, &lines);
                        if let Some(dropped) = log["dropped"].as_u64().filter(|n| *n > 0) {
                            write_log(
                                &self.dir,
                                &format!("{dropped} more lines were not recorded"),
                            );
                        }
                    }
                    continue;
                }
                if (kind != "status") != terminal {
                    continue;
                }
                let id = text(callback, "id");
                let generation = callback["generation"].clone();
                let mut event = if kind == "status" {
                    json!({"status":callback["value"]})
                } else {
                    callback["value"].clone()
                };
                event["type"] = json!(kind);
                event["generation"] = generation.clone();
                event["now"] = json!(now());
                let observed = kind == "check_end"
                    && matches!(
                        text(&event, "outcome"),
                        "online" | "error" | "network_error"
                    )
                    && generation.is_u64()
                    && self
                        .states
                        .get(id)
                        .is_some_and(|state| state["probe"]["generation"] == generation);
                let agent_answered = event["outcome"] == "online";
                let result = self.step(id, event)?;
                if kind == "join_end"
                    && callback["value"]["failed"] != true
                    && self.cfg["settings"]["minecraftServerList"] == true
                    && self
                        .server(id)
                        .is_ok_and(|server| server["game"] == "minecraft-java")
                {
                    // Point the list entry at the port the tunnel really bound.
                    self.refresh_minecraft_lists();
                }
                if observed {
                    let online = self.is_online(id, &result["check"], agent_answered);
                    let round = self
                        .presence
                        .active
                        .as_ref()
                        .is_some_and(|(server, active)| {
                            server == id && Some(*active) == generation.as_u64()
                        });
                    if round {
                        self.presence
                            .probed(id, online, agent_answered, Instant::now());
                    } else if let Some(online) = online {
                        self.presence.observe(id, online, Instant::now());
                    }
                }
                if kind == "check_end"
                    || (kind == "join_end" && callback["value"]["failed"] == true)
                {
                    bridge::call(json!({"method":"stop","id":id,"generation":generation}))?;
                    if self.resources.get(id).copied() == generation.as_u64() {
                        self.resources.remove(id);
                    }
                    if self
                        .presence
                        .active
                        .as_ref()
                        .is_some_and(|(server, active)| {
                            server == id && Some(*active) == generation.as_u64()
                        })
                    {
                        self.presence.active = None;
                    }
                }
            }
        }
        for (id, (generation, deadline, port)) in self.timers.clone() {
            if Instant::now() >= deadline {
                self.timers.remove(&id);
                self.step(
                    &id,
                    json!({"type":"demo_timer","generation":generation,"port":port,"now":now()}),
                )?;
            }
        }
        if self.startup.is_some_and(|t| Instant::now() >= t) {
            self.startup = None;
            self.schedule_checks();
        }
        if self.minecraft.take_finished() {
            self.updates |= 5;
        }
        let instant = Instant::now();
        self.try_again(instant)?;
        self.presence.schedule(
            instant,
            rows(&self.cfg["servers"]).iter().map(|s| text(s, "id")),
        );
        if !self.resources.keys().any(|id| {
            self.states
                .get(id)
                .is_some_and(|s| s["check"]["state"] == "checking")
        }) {
            // These checks run by themselves, so they never get in the way of a
            // game. The previous result stays, with its age.
            if let Some(id) = self.checks.pop() {
                if self.disturbs(&id).is_none() {
                    self.check(&id)?;
                }
            } else if let Some(id) = self
                .presence
                .next_probe(instant)
                .filter(|id| self.disturbs(id).is_none())
            {
                self.check(&id)?;
                if let Some(generation) = self
                    .states
                    .get(&id)
                    .and_then(|s| s["probe"]["generation"].as_u64())
                {
                    self.presence.active = Some((id, generation));
                }
            }
        }
        Ok(())
    }
    fn schedule_checks(&mut self) {
        if self.checks.is_empty() {
            self.checks = rows(&self.cfg["servers"])
                .iter()
                .rev()
                .map(|s| text(s, "id").into())
                .collect();
        }
    }
    fn details(&mut self, server: &Value) -> Value {
        let (id, sealed) = (text(server, "id"), text(server, "addr"));
        if let Some((known, details)) = self.details.get(id) {
            if known == sealed {
                return details.clone();
            }
        }
        let details = storage::unseal(sealed).and_then(|addr| self.validate(&addr, true));
        let Ok(details) = details else {
            return Value::Null;
        };
        self.details
            .insert(id.into(), (sealed.into(), details.clone()));
        details
    }
    fn view(&mut self, server: Value) -> Result<Value> {
        let stats = bridge::call(json!({"method":"stats"}))?;
        self.view_with(server, &stats)
    }
    fn view_with(&mut self, server: Value, stats: &Value) -> Result<Value> {
        let id = text(&server, "id");
        let info = info(&server["game"]);
        let mut connection = self.step(id, json!({"type":"view","liveStatus":stats[id]}))?;
        let trying = self.keep_trying.as_ref().filter(|trying| trying.id == id);
        connection["connection"]["keepTryingUntil"] = json!(trying.map(|t| &t.until_time));
        let details = self.details(&server);
        Ok(
            json!({"id":server["id"],"name":server["name"],"description":text(&server,"description"),"game":server["game"],"gameName":info["name"],"proto":server["proto"],"port":server["port"],"localPort":server["localPort"],"stablePort":server["stablePort"],"minecraftListed":server["game"]=="minecraft-java"&&self.minecraft_listed(),"launchConnects":desktop::launch_connects(&server["game"],&self.cfg["settings"],cfg!(windows)),"defaultPort":info["defaultPort"],"addedAt":server["addedAt"],"expiresAt":server["expiresAt"],"hint":info["hint"],"hasExecutable":!text(&self.cfg["settings"]["gameExecutables"],text(&server,"game")).is_empty() || (cfg!(windows)&&!text(&info,"launchUri").is_empty()),"relayHosts":details["relayHosts"],"defaultRelay":details["defaultRelay"]==true,"serverKey":text(&details,"serverKey"),"serverFingerprint":details["serverPublicKey"].as_str().map(gamelink_core::requests::server_fingerprint),"demo":false,"connection":connection["connection"],"check":connection["check"]}),
        )
    }
    fn servers(&mut self) -> Result<Value> {
        let mut out = vec![];
        let stats = bridge::call(json!({"method":"stats"}))?;
        for server in rows(&self.cfg["servers"]).to_vec() {
            out.push(self.view_with(server, &stats)?);
        }
        if self.cfg["settings"]["demoMode"] == true {
            for (id, name, typ) in [
                ("demo-mc", "Demo: Survival World", "minecraft-java"),
                ("demo-bedrock", "Demo: Creative Realm", "minecraft-bedrock"),
                ("demo-factorio", "Demo: Mega Factory", "factorio"),
            ] {
                let info = info(&json!(typ));
                let state = self.step(id, json!({"type":"view"}))?;
                out.push(json!({"id":id,"name":name,"description":"Sample server for trying the interface","game":typ,"gameName":info["name"],"proto":info["protocol"],"port":info["defaultPort"],"defaultPort":info["defaultPort"],"localPort":0,"hint":info["hint"],"demo":true,"hasExecutable":false,"relayHosts":null,"serverKey":"","defaultRelay":false,"addedAt":"0001-01-01T00:00:00Z","check":{"state":"unknown","message":"Demo servers are not real","latencyMs":null,"path":"","checkedAt":"0001-01-01T00:00:00Z"},"connection":state["connection"]}));
            }
        }
        Ok(json!(out))
    }
    fn command(&mut self, r: &Value, region: Option<&Value>) -> Result<Value> {
        let method = text(r, "method");
        let trying = self.keep_trying.as_ref().map(|trying| trying.id.as_str());
        if method == "keepTrying" && trying == Some(text(r, "id")) {
            return Ok(Value::Null); // pressed twice
        }
        if !is_passive(method) && self.keep_trying.take().is_some() {
            self.updates |= 1;
        }
        match method {
            "hostedGames"
            | "hostedActivity"
            | "createHostedGame"
            | "shareLanWorld"
            | "scanLanWorlds"
            | "stopLanScan"
            | "approveHostedRequest"
            | "dismissHostedRequest"
            | "approveHostedDevice"
            | "revokeHostedDevice"
            | "renameHostedDevice"
            | "replaceHostedInvitation"
            | "setHostingEnabled"
            | "removeHostedGame"
            | "hostedInvitation" => return self.hosting.command(r, region),
            "updates" => self.hosting.pump(),
            _ => {}
        }
        self.pump()?;
        let id = text(r, "id");
        match method {
            "updates" => {
                self.announce();
                let bits = self.updates;
                self.updates = 0;
                Ok(json!(bits))
            }
            "version" => Ok(
                json!({"app":"GameLink","version":crate::VERSION,"transport":"Tailcat (WireGuard, direct with DERP relay fallback)"}),
            ),
            "identity" => Ok(
                json!({"publicKey":self.identity["publicKey"],"created":self.identity["created"],"configDir":self.dir,"protection":if cfg!(windows){"Windows DPAPI (current user) plus user-profile file permissions"}else{"file permissions (0600)"}}),
            ),
            "paths" => Ok(
                json!({"configDir":self.dir,"configFile":self.dir.join("config.json"),"identityFile":self.dir.join("identity.json"),"activityFile":self.dir.join("activity.json"),"logFile":self.dir.join("gamelink.log")}),
            ),
            "settings" => self.settings_view(),
            "updateSettings" => {
                let settings = policy(
                    "desktop.settings_prepare",
                    json!({"settings":r["settings"],"saved":self.cfg["settings"]}),
                )?;
                let old = &self.cfg["settings"];
                let list_changed = ["minecraftServerList", "prismInstancesDir"]
                    .iter()
                    .any(|&key| old[key] != settings[key]);
                let verbose = settings["verboseLogging"] == true;
                let verbose_changed = verbose != (old["verboseLogging"] == true);
                #[cfg(windows)]
                let remove_notice = ["presenceNotifications", "joinRequestNotifications"]
                    .iter()
                    .any(|&key| old[key] == true && settings[key] != true);
                self.mutate("settings", "", settings)?;
                if list_changed {
                    self.refresh_minecraft_lists();
                }
                if verbose_changed {
                    bridge::call(json!({"method":"verbose","verbose":verbose}))?;
                }
                self.request_notices.set_enabled(
                    self.cfg["settings"]["joinRequestNotifications"] == true,
                    self.hosting.join_requests().newest,
                );
                if let Some((id, generation)) = self.presence.set_enabled(
                    self.cfg["settings"]["presenceNotifications"] == true,
                    Instant::now(),
                ) {
                    self.step(&id, json!({"type":"cancel_check","generation":generation}))?;
                }
                #[cfg(windows)]
                if remove_notice {
                    self.updates |= 8;
                }
                self.updates |= 5;
                self.settings_view()
            }
            "servers" => self.servers(),
            "overview" => {
                let servers = self.servers()?;
                let mut overview = policy(
                    "desktop.overview",
                    json!({"servers":servers,"publicKey":self.identity["publicKey"]}),
                )?;
                overview["closingWarning"] = json!(self.disconnects().warning());
                overview["joinRequests"] = json!(self.hosting.join_requests().count);
                Ok(overview)
            }
            "activity" => {
                let limit = r["limit"].as_u64().filter(|n| *n > 0).unwrap_or(200) as usize;
                Ok(json!(self
                    .activity
                    .iter()
                    .rev()
                    .take(limit)
                    .collect::<Vec<_>>()))
            }
            "clearActivity" => {
                self.activity.clear();
                self.save_activity();
                Ok(Value::Null)
            }
            "previewInvite" | "importInvite" => {
                let inv = pure::dispatch("invite.decode", json!({"text":r["text"]}))?;
                let details = self.validate(
                    text(&inv, "addr"),
                    self.cfg["settings"]["allowLocalRelay"] == true,
                )?;
                if r["method"] == "previewInvite" {
                    let mut preview =
                        policy("desktop.preview", json!({"invite":inv,"details":details}))?;
                    preview["expiresAt"] = inv["expiresAt"].clone();
                    let named =
                        |s: &Value| json!({"id":s["id"],"name":s["name"],"addedAt":s["addedAt"]});
                    let saved = self.saved_as(&inv, &details);
                    preview["similar"] = match saved {
                        Some(_) => json!([]),
                        None => rows(&self.cfg["servers"])
                            .iter()
                            .filter(|s| same_name(s, &inv))
                            .map(named)
                            .collect(),
                    };
                    preview["saved"] = saved.as_ref().map(named).unwrap_or(Value::Null);
                    Ok(preview)
                } else {
                    let input = policy(
                        "desktop.server_input",
                        json!({"value":inv,"import":true,"localPort":r["localPort"]}),
                    )?;
                    self.save_server(input, &details, text(r, "replace"), "Imported")
                }
            }
            "addServer" => {
                let details = self.validate(
                    text(&r["form"], "address"),
                    self.cfg["settings"]["allowLocalRelay"] == true,
                )?;
                let input = policy("desktop.server_input", json!({"value":r["form"]}))?;
                self.save_server(input, &details, "", "Added")
            }
            "updateServer" => {
                pure::dispatch(
                    "security.port",
                    json!({"port":r["localPort"],"optional":true}),
                )?;
                let old = self.server(id)?;
                self.step(
                    id,
                    json!({"type":"edit_port","changed":old["localPort"]!=r["localPort"]}),
                )?;
                let server=self.mutate("update",id,json!({"name":text(r,"name").trim(),"description":text(r,"description").trim(),"localPort":r["localPort"]}))?;
                if server["game"] == "minecraft-java"
                    && self.cfg["settings"]["minecraftServerList"] == true
                {
                    self.refresh_minecraft_lists();
                }
                self.updates |= 1;
                self.view(server)
            }
            "removeServer" => {
                let server = self.server(id)?;
                self.step(id, json!({"type":"remove"}))?;
                if let Err(error) = self.mutate("remove", id, Value::Null) {
                    self.step(id, json!({"type":"restore"}))?;
                    return Err(error);
                }
                self.presence.remove(id);
                self.details.remove(id);
                if server["game"] == "minecraft-java" {
                    self.refresh_minecraft_lists();
                }
                self.add_log(
                    "info",
                    "",
                    &format!("Removed server “{}”", text(&server, "name")),
                );
                self.updates |= 1;
                Ok(Value::Null)
            }
            "join" => {
                self.join(id)?;
                Ok(Value::Null)
            }
            "disconnect" => {
                self.step(id, json!({"type":"disconnect"}))?;
                Ok(Value::Null)
            }
            "check" => self.manual_check(id),
            "checkAll" => {
                self.schedule_checks();
                let ids: Vec<_> = rows(&self.cfg["servers"])
                    .iter()
                    .map(|s| text(s, "id").to_owned())
                    .collect();
                let skipped = ids.iter().filter(|id| self.disturbs(id).is_some()).count();
                Ok(match skipped {
                    0 => Value::Null,
                    1 => json!("1 server was not checked. It uses the same relay as your game, and a check now could make the game lag."),
                    n => json!(format!("{n} servers were not checked. They use the same relay as your game, and checks now could make the game lag.")),
                })
            }
            "keepTrying" => {
                let name = text(&self.server(id)?, "name").to_owned();
                if self
                    .states
                    .get(id)
                    .is_none_or(|state| state["phase"] != "unreachable" || state["tunnel"] == true)
                {
                    return Err("join the server first".into());
                }
                if let Some(game) = self.disturbs(id) {
                    return Err(format!(
                        "GameLink cannot keep trying “{name}” now. It uses the same relay as “{game}”, and that could make your game lag. Disconnect from “{game}” first."
                    ));
                }
                let limit = chrono::Duration::from_std(RETRY_LIMIT).expect("a short time");
                self.keep_trying = Some(KeepTrying {
                    id: id.into(),
                    until: Instant::now() + RETRY_LIMIT,
                    until_time: (chrono::Utc::now() + limit)
                        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                    next: Some(Instant::now()),
                });
                self.try_again(Instant::now())?;
                self.updates |= 1;
                Ok(Value::Null)
            }
            "launchGame" => {
                let server = self.server(id)?;
                let connection = self.step(id, json!({"type":"view"}))?["connection"].clone();
                let java_list = server["game"] == "minecraft-java"
                    && self.cfg["settings"]["minecraftServerList"] == true;
                if java_list {
                    self.refresh_minecraft_lists();
                }
                let mut plan = policy(
                    "desktop.launch_plan",
                    json!({"server":server,"connection":connection,"settings":self.cfg["settings"],"canOpenURI":cfg!(windows)}),
                )?;
                plan["waitForList"] = json!(java_list);
                Ok(plan)
            }
            "diagnostics" => {
                let server = self.server(id)?;
                let view = self.view(server)?;
                Ok(json!(diagnostics(&view, text(&self.identity, "publicKey"))))
            }
            _ => Err("unknown desktop command".into()),
        }
    }
    /// Fails if the player left the server since the plan to start its game.
    fn still_connected(&self, id: &str, plan: &Value) -> Result<()> {
        let connected = self.server(id).is_ok()
            && self.states.get(id).is_some_and(|state| {
                state["tunnel"] == true
                    && matches!(
                        text(&state["status"], "state"),
                        "connected" | "reconnecting"
                    )
                    && state["status"]["localAddr"] == plan["result"]["address"]
            });
        connected
            .then_some(())
            .ok_or("The game was not started, because you are no longer connected.".into())
    }
    /// Logs a started game and returns what the player has to do next.
    fn launched(&mut self, id: &str, plan: &Value) -> Value {
        self.add_log("info", id, text(plan, "message"));
        let mut result = plan["result"].clone();
        let Ok(server) = self.server(id) else {
            return result;
        };
        let port = self.list_port(&server);
        if plan["waitForList"] == true
            && self.minecraft_listed()
            && result["address"] == format!("127.0.0.1:{port}")
        {
            result["minecraftEntry"] = json!(format!("{} (GameLink)", text(&server, "name")));
        }
        result
    }
    /// The saved server that an address leads to. Every hosted game has a key of
    /// its own. Older versions could save one several times.
    fn saved_as(&mut self, wanted: &Value, details: &Value) -> Option<Value> {
        let key = details["serverPublicKey"]
            .as_str()
            .filter(|k| !k.is_empty())?;
        let saved: Vec<_> = rows(&self.cfg["servers"])
            .to_vec()
            .into_iter()
            .filter(|server| self.details(server)["serverPublicKey"] == key)
            .collect();
        saved
            .iter()
            .find(|server| same_tunnel(server, wanted))
            .or(saved.first())
            .cloned()
    }
    /// Saves a server, or updates the entry that already leads to it. `replace`
    /// names an entry that the player chose to give this new address.
    fn save_server(
        &mut self,
        mut input: Value,
        details: &Value,
        replace: &str,
        verb: &str,
    ) -> Result<Value> {
        let saved = match self.saved_as(&input, details) {
            None if !replace.is_empty() => Some(
                self.server(replace)
                    .ok()
                    .filter(|server| same_name(server, &input))
                    .ok_or("that saved server has changed; check the invitation again")?,
            ),
            saved => saved,
        };
        input["addr"] = json!(storage::seal(text(&input, "addr"))?);
        let updated = saved.is_some();
        let server = if let Some(saved) = saved {
            self.readdress(&saved, input, details)?
        } else {
            input["id"] = config::dispatch("config.new_id", json!({}))?;
            input["addedAt"] = json!(now());
            let server = self.mutate("add", "", input)?;
            self.checks.push(text(&server, "id").into());
            server
        };
        if server["game"] == "minecraft-java" && self.cfg["settings"]["minecraftServerList"] == true
        {
            self.refresh_minecraft_lists();
        }
        self.add_log(
            "info",
            text(&server, "id"),
            &format!(
                "{} server “{}”",
                if updated { "Updated" } else { verb },
                text(&server, "name")
            ),
        );
        self.updates |= 1;
        let mut view = self.view(server)?;
        view["updated"] = json!(updated);
        Ok(view)
    }
    fn readdress(&mut self, saved: &Value, input: Value, details: &Value) -> Result<Value> {
        let id = text(saved, "id");
        let connected = self.states.get(id).is_some_and(|state| {
            state["tunnel"] == true
                && matches!(
                    text(&state["status"], "state"),
                    "connected" | "reconnecting"
                )
        });
        let same_server = same_tunnel(saved, &input)
            && self.details(saved)["serverPublicKey"] == details["serverPublicKey"];
        if connected && !same_server {
            return Err(format!(
                "You are connected to “{}”. Disconnect from it first, then try again.",
                text(saved, "name")
            ));
        }
        let server = self.mutate("readdress", id, input)?;
        if !connected {
            self.step(id, json!({"type":"readdressed"}))?;
            self.checks.push(id.into());
        }
        Ok(server)
    }
}
fn same_tunnel(a: &Value, b: &Value) -> bool {
    ["game", "proto", "port"]
        .iter()
        .all(|&key| a[key] == b[key])
}
fn info(typ: &Value) -> Value {
    rows(&pure::dispatch("games.all", json!({})).expect("catalog"))
        .iter()
        .find(|g| g["type"] == *typ)
        .cloned()
        .unwrap_or(Value::Null)
}
fn demo_info(id: &str) -> Value {
    info(&json!(match id {
        "demo-mc" => "minecraft-java",
        "demo-bedrock" => "minecraft-bedrock",
        "demo-factorio" => "factorio",
        _ => "",
    }))
}
fn diagnostics(v: &Value, key: &str) -> String {
    let c = &v["connection"];
    let hosts = rows(&v["relayHosts"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let mut out=format!("GameLink {} diagnostics\nServer: {} ({})\nProtocol: {}, tunnel port {}, stable local port {}\nRelay: {} (public relay: {})\nServer key: {}\nThis device: {}\nState: {} - {}\n",crate::VERSION,text(v,"name"),text(v,"gameName"),text(v,"proto"),v["port"],v["stablePort"],hosts,v["defaultRelay"],text(v,"serverKey"),key,text(c,"state"),text(c,"message"));
    if !text(c, "localAddr").is_empty() {
        out += &format!(
            "Local address: {} (preferred port busy: {})\n",
            text(c, "localAddr"),
            c["portFallback"]
        );
    }
    out += &format!("Path: {}", text(c, "path"));
    if !text(c, "relay").is_empty() {
        out += &format!(" via relay {}", text(c, "relay"));
    }
    if let Some(ms) = c["latencyMs"].as_f64() {
        out += &format!(", latency {ms:.1} ms");
    }
    out+=&format!("\nGame port reachable through tunnel: {}\nActive connections: {}, UDP flows: {}, reconnects: {}, oversize UDP drops: {}\nTraffic: {} bytes to server, {} bytes from server\nLast check: {} {}\nLimits: UDP datagrams larger than 1232 bytes cannot be carried and are dropped.\n\nNo secrets are included in this report.\n",text(c,"gameReachable"),c["activeConns"],c["udpFlows"],c["reconnects"],c["oversizeDrops"],c["bytesToServer"],c["bytesFromServer"],text(&v["check"],"state"),text(&v["check"],"message"));
    out
}

// The Go client tests (tests/testsupport/client/lifecycle_test.go) used fake
// tunnels behind Manager. These drive the Rust application host the same way,
// against a scripted bridge. They build `App` directly, so they never touch the
// process-wide `APP` or `GAMELINK_HOME` used by bridge::tests.
#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, fs, rc::Rc};

    struct Script {
        calls: Vec<Value>,
        errors: BTreeMap<String, String>,
        stats: Value,
        events: Vec<Value>,
        validate: Value,
        /// Server keys by address, for tests with more than one server.
        keys: BTreeMap<String, String>,
        relays: BTreeMap<String, Value>,
        peers: Value,
    }
    type Shared = Rc<RefCell<Script>>;

    fn script() -> Shared {
        Rc::new(RefCell::new(Script {
            calls: vec![],
            errors: BTreeMap::new(),
            stats: json!({}),
            events: vec![],
            validate: json!({"relayHosts":["derp.example.com"],"relayRegion":"Example","defaultRelay":true,"serverKey":"nodekey:servervalue","serverPublicKey":"nodekey:serverfullvalue"}),
            keys: BTreeMap::new(),
            relays: BTreeMap::new(),
            peers: Value::Null,
        }))
    }
    // Strict: an unscripted bridge method is a test failure, never a real call.
    fn fake(script: &Shared) -> bridge::fake::Installed {
        let script = script.clone();
        bridge::fake::install(move |request| {
            let mut s = script.borrow_mut();
            s.calls.push(request.clone());
            let method = request["method"].as_str().unwrap().to_owned();
            if let Some(error) = s.errors.get(&method) {
                return Err(error.clone());
            }
            match method.as_str() {
                "init" | "shutdown" | "join" | "check" | "stop" | "verbose" => Ok(Value::Null),
                "host_stop_all" => Ok(json!({})),
                "host_peers" => Ok(std::mem::take(&mut s.peers)),
                "host_start" | "host_allow" | "host_stop" => Ok(Value::Null),
                "host_public_key" => Ok(json!("nodekey:hosted")),
                "host_generate" => Ok(json!({"privateKey":"a","presharedKey":"b"})),
                "generate" => {
                    Ok(json!({"privateKey":"privkey:0011","publicKey":"nodekey:generated"}))
                }
                "identity" => Ok(json!("nodekey:devicepublickey")),
                "stats" => Ok(s.stats.clone()),
                "events" => Ok(json!(std::mem::take(&mut s.events))),
                "validate" => {
                    let address = request["address"].as_str().unwrap().trim();
                    let mut details = s.validate.clone();
                    if let Some(key) = s.keys.get(address) {
                        details["serverPublicKey"] = json!(key);
                    }
                    if let Some(relays) = s.relays.get(address) {
                        details["relayHosts"] = relays.clone();
                    }
                    Ok(details)
                }
                other => panic!("unscripted bridge method {other:?}"),
            }
        })
    }
    struct Env {
        app: App,
        script: Shared,
        dir: tempfile::TempDir,
        _bridge: bridge::fake::Installed,
    }
    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let script = script();
        let bridge = fake(&script);
        let app = App::load_in(dir.path().to_path_buf()).unwrap();
        // The first list sync ends at any time, and would announce a change.
        app.minecraft.shared().wait();
        app.minecraft.take_finished();
        Env {
            app,
            script,
            dir,
            _bridge: bridge,
        }
    }
    impl Env {
        fn add(&mut self, id: &str, game: &str, proto: &str, port: u16) {
            self.app
                .mutate(
                    "add",
                    "",
                    json!({"id":id,"name":format!("Server {id}"),"description":"","game":game,"proto":proto,"port":port,"localPort":0,
                           "addr":storage::seal("synthetic-address").unwrap(),"addedAt":"2026-01-01T00:00:00Z"}),
                )
                .unwrap();
        }
        fn mc(&mut self, id: &str) {
            self.add(id, "minecraft-java", "tcp", 25565);
        }
        fn push(&self, id: &str, generation: u64, kind: &str, value: Value) {
            self.script
                .borrow_mut()
                .events
                .push(json!({"id":id,"generation":generation,"kind":kind,"value":value}));
        }
        fn fail(&self, method: &str, message: &str) {
            self.script
                .borrow_mut()
                .errors
                .insert(method.into(), message.into());
        }
        fn calls(&self, method: &str) -> Vec<Value> {
            self.script
                .borrow()
                .calls
                .iter()
                .filter(|c| c["method"] == method)
                .cloned()
                .collect()
        }
        fn lifecycle(&self) -> Vec<String> {
            self.script
                .borrow()
                .calls
                .iter()
                .filter_map(|c| match c["method"].as_str().unwrap() {
                    m @ ("join" | "check" | "stop") => Some(format!(
                        "{m}:{}:{}",
                        c["id"].as_str().unwrap(),
                        c["generation"]
                    )),
                    m @ ("init" | "shutdown") => Some(m.to_owned()),
                    _ => None,
                })
                .collect()
        }
        fn connection(&mut self, id: &str) -> Value {
            self.app.step(id, json!({"type":"view"})).unwrap()["connection"].clone()
        }
        fn check_view(&mut self, id: &str) -> Value {
            self.app.step(id, json!({"type":"view"})).unwrap()["check"].clone()
        }
        fn connect(&mut self, id: &str, port: u16) {
            self.join(id).unwrap();
            let generation = self.app.resources[id];
            self.push(
                id,
                generation,
                "join_end",
                json!({"hasTunnel":true,"failed":false,"status":connected(port)}),
            );
            self.pump().unwrap();
            assert_eq!(self.connection(id)["state"], "connected");
        }
        fn last_log(&self) -> Value {
            self.app.activity.last().cloned().unwrap()
        }
        fn break_config_file(&self) {
            let path = self.dir.path().join("config.json");
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
        }
        fn command(&mut self, request: Value) -> Result<Value> {
            self.app.run(request)
        }
        fn join(&mut self, id: &str) -> Result<()> {
            let result = self.app.join(id);
            self.app.settle();
            result
        }
        fn check(&mut self, id: &str) -> Result<Value> {
            let result = self.app.check(id);
            self.app.settle();
            result
        }
        fn pump(&mut self) -> Result<()> {
            let result = self.app.pump();
            self.app.settle();
            result
        }
        fn invite(&self, name: &str, port: u16, addr: &str) -> Value {
            pure::dispatch(
                "invite.encode",
                json!({"name":name,"game":"minecraft-java","proto":"tcp","port":port,"addr":addr}),
            )
            .unwrap()
        }
        /// Fails the current attempt as a host that has not approved us does.
        fn no_answer(&mut self, id: &str) {
            let generation = self.app.resources[id];
            self.push(
                id,
                generation,
                "join_end",
                json!({"failed":true,"noResponse":true,"error":"no response"}),
            );
            self.pump().unwrap();
        }
    }
    thread_local! {
        /// How long a launched game takes to start.
        pub static LAUNCH_TAKES: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
    }
    impl App {
        /// What `call_in` does, on an app that no lock protects.
        fn run(&mut self, request: Value) -> Result<Value> {
            let request: Request = serde_json::from_value(request).unwrap();
            let request = serde_json::to_value(request).unwrap();
            let result = self.command(&request, None);
            self.settle();
            let result = result?;
            if request["method"] != "launchGame" {
                return Ok(result);
            }
            let id = request["id"].as_str().unwrap();
            let host = Mutex::new(None);
            launch(
                &host,
                id,
                &json!({"kind":result["kind"],"target":result["target"],"args":result["args"]}),
            )
            .or_else(|error| {
                if error == "desktop is not initialized" {
                    Ok(Value::Null)
                } else {
                    Err(error)
                }
            })?;
            Ok(self.launched(id, &result))
        }
        fn settle(&mut self) {
            for (id, generation) in std::mem::take(&mut self.stops) {
                let _ = bridge::call(json!({"method":"stop","id":id,"generation":generation}));
                self.stopped(&id, generation);
            }
            self.announce();
        }
    }
    fn connected(port: u16) -> Value {
        json!({"state":"connected","localAddr":format!("127.0.0.1:{port}"),"localPort":port,"path":"direct","latencyKnown":true,"latencyMs":3.0,"gameReachable":"yes"})
    }

    #[test]
    fn first_launch_creates_and_seals_the_device_identity_then_reuses_it() {
        let dir = tempfile::tempdir().unwrap();
        let script = script();
        let _bridge = fake(&script);
        let app = App::load_in(dir.path().to_path_buf()).unwrap();
        assert_eq!(app.identity["publicKey"], "nodekey:devicepublickey");
        assert!(app.identity.get("privateKey").is_none());
        assert_eq!(
            app.activity.last().unwrap()["message"],
            "Created this device's identity"
        );
        assert!(app.startup.is_some(), "checkOnStartup defaults to on");
        let raw = fs::read_to_string(dir.path().join("identity.json")).unwrap();
        assert!(raw.contains("gls1:"));
        let asked: Vec<_> = script
            .borrow()
            .calls
            .iter()
            .map(|c| c["method"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(asked, ["generate", "identity"]);
        assert_eq!(
            script.borrow().calls[1]["privateKey"],
            "privkey:0011",
            "the public key is derived from the stored private key"
        );
        drop(app);

        // Second launch: the stored identity is used and nothing is generated.
        script.borrow_mut().calls.clear();
        let app = App::load_in(dir.path().to_path_buf()).unwrap();
        assert!(app.identity["created"].as_str().is_some());
        let asked: Vec<_> = script
            .borrow()
            .calls
            .iter()
            .map(|c| c["method"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(asked, ["identity"]);
        assert_eq!(script.borrow().calls[0]["privateKey"], "privkey:0011");
        assert_eq!(app.activity.len(), 1, "no second creation entry");
    }

    #[test]
    fn populated_desktop_profile_keeps_identity_servers_preferences_and_panel_when_pairing() {
        let mut old = env();
        let dir = old.dir.path();
        let config = dir.join("config.json");
        let identity = dir.join("identity.json");
        let panel = dir.join("panel-connection.json");
        let invite = pure::dispatch(
            "invite.encode",
            json!({"name":"Imported game","game":"factorio","proto":"udp","port":34197,"addr":"tcInvite123"}),
        )
        .unwrap();
        let server = old
            .app
            .run(json!({"method":"importInvite","text":invite,"localPort":31000}))
            .unwrap();
        old.app.run(json!({"method":"updateSettings","settings":{"autoReconnect":false,"checkOnStartup":false,"gameLaunchArgs":{"factorio":"--windowed"}}})).unwrap();
        let expected_identity = old.app.run(json!({"method":"identity"})).unwrap();
        let expected_identity_file = fs::read(&identity).unwrap();
        let expected_config: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        let mut legacy_config = expected_config.clone();
        legacy_config["servers"][0]
            .as_object_mut()
            .unwrap()
            .remove("stablePort");
        storage::write_atomic(&config, &serde_json::to_vec(&legacy_config).unwrap()).unwrap();
        storage::write_atomic(
            &dir.join("host-connection.json"),
            &serde_json::to_vec(&json!([
                {"endpoint":"https://first.example","name":"Wings 2","token":storage::seal("fixture-host-a").unwrap()},
                {"endpoint":"https://second.example","name":"Wings 4","token":storage::seal("fixture-host-b").unwrap()}
            ])).unwrap(),
        ).unwrap();
        let panel_bytes = serde_json::to_vec(&json!({
            "endpoint":"https://panel.example","nodeIds":[2,4],"token":storage::seal("fixture-panel-token").unwrap()
        })).unwrap();
        storage::write_atomic(&panel, &panel_bytes).unwrap();

        drop(old.app);
        for _ in 0..2 {
            let mut app = App::load_in(dir.to_path_buf()).unwrap();
            assert_eq!(
                app.run(json!({"method":"identity"})).unwrap(),
                expected_identity
            );
            let list = app.run(json!({"method":"servers"})).unwrap();
            assert_eq!(list.as_array().unwrap().len(), 1);
            for field in ["id", "name", "localPort", "serverFingerprint"] {
                assert_eq!(list[0][field], server[field]);
            }
            let settings = app.run(json!({"method":"settings"})).unwrap();
            assert_eq!(settings["autoReconnect"], false);
            assert_eq!(settings["checkOnStartup"], false);
            assert_eq!(settings["gameLaunchArgs"]["factorio"], "--windowed");
            let saved_panel =
                crate::panel_inventory::call_in(json!({"method":"panelConnection"}), dir).unwrap();
            assert_eq!(saved_panel["nodeIds"], json!([2, 4]));
            let linked = crate::host_connection::call_in(
                json!({"method":"configureHost","endpoint":"https://agent.example","token":"fixture-agent-token"}),
                dir,
            ).unwrap();
            assert_eq!(
                linked["savedHosts"],
                json!([
                    {"endpoint":"https://agent.example","name":""},
                    {"endpoint":"https://first.example","name":"Wings 2"},
                    {"endpoint":"https://second.example","name":"Wings 4"}
                ])
            );
            assert_eq!(fs::read(&panel).unwrap(), panel_bytes);
            assert_eq!(fs::read(&identity).unwrap(), expected_identity_file);
            let reopened_config: Value =
                serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
            assert_eq!(reopened_config, expected_config);
        }
    }

    #[test]
    fn load_keeps_only_the_newest_200_activity_entries_and_honours_startup_off() {
        let dir = tempfile::tempdir().unwrap();
        let entries: Vec<Value> = (0..250)
            .map(|i| json!({"time":"t","kind":"info","serverId":"","message":format!("m{i}")}))
            .collect();
        fs::write(
            dir.path().join("activity.json"),
            serde_json::to_vec(&entries).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.path().join("config.json"),
            r#"{"version":1,"servers":[],"settings":{"checkOnStartup":false,"autoReconnect":true}}"#,
        )
        .unwrap();
        let script = script();
        let _bridge = fake(&script);
        let app = App::load_in(dir.path().to_path_buf()).unwrap();
        // 200 kept, then the identity creation entry pushes the oldest out.
        assert_eq!(app.activity.len(), 200);
        assert_eq!(app.activity[0]["message"], "m51");
        assert_eq!(app.activity[198]["message"], "m249");
        assert_eq!(
            app.activity[199]["message"],
            "Created this device's identity"
        );
        assert!(app.startup.is_none());
        drop(app);
        // Corrupt activity is ignored rather than fatal.
        fs::write(dir.path().join("activity.json"), "{").unwrap();
        assert!(App::load_in(dir.path().to_path_buf()).is_ok());
    }

    #[test]
    fn load_fails_on_a_corrupt_config_without_touching_it() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("config.json"), "{broken").unwrap();
        let script = script();
        let _bridge = fake(&script);
        let error = App::load_in(dir.path().to_path_buf()).err().unwrap();
        let Reason::Other(reason) = &error.reason else {
            panic!("{error:?}");
        };
        assert!(reason.contains("is corrupt"), "{reason}");
        assert!(reason.contains("config.json"), "{reason}");
        assert_eq!(error.dir.as_deref(), Some(dir.path()));
        assert_eq!(
            fs::read_to_string(dir.path().join("config.json")).unwrap(),
            "{broken"
        );
    }

    // TestJoinMarksPendingAndAwaitsProbeClientClosure (host half)
    #[test]
    fn join_passes_the_unsealed_address_and_owns_the_generation() {
        let mut e = env();
        e.mc("s1");
        e.join("s1").unwrap();
        assert_eq!(e.lifecycle(), ["join:s1:1"]);
        let request = e.calls("join").remove(0);
        assert_eq!(request["address"], "synthetic-address");
        assert_eq!(request["allowLocalRelay"], false);
        assert_eq!(request["options"]["Name"], "Server s1");
        assert_eq!(request["options"]["Game"], "minecraft-java");
        assert_eq!(request["options"]["Proto"], "tcp");
        assert_eq!(request["options"]["TunnelPort"], 25565);
        assert_eq!(request["options"]["LocalPort"], 0);
        assert_eq!(request["options"]["PreferPort"], 25565);
        assert_eq!(request["options"]["AutoReconnect"], true);
        assert_eq!(e.app.resources["s1"], 1);
        // Until the join completes the display stays "connecting", even if an
        // early status callback already says connected.
        e.push("s1", 1, "status", connected(25565));
        e.pump().unwrap();
        assert_eq!(e.connection("s1")["state"], "connecting");
        // A second join is refused while one is pending.
        assert_eq!(e.join("s1").unwrap_err(), "already connecting or connected");
        assert_eq!(e.calls("join").len(), 1);
        e.push(
            "s1",
            1,
            "join_end",
            json!({"hasTunnel":true,"failed":false,"status":connected(25565)}),
        );
        e.pump().unwrap();
        let view = e.connection("s1");
        assert_eq!(view["state"], "connected");
        assert_eq!(view["localAddr"], "127.0.0.1:25565");
        assert_eq!(e.last_log()["kind"], "connect");
        assert!(e.last_log()["message"]
            .as_str()
            .unwrap()
            .contains("Connected to \u{201c}Server s1\u{201d} at 127.0.0.1:25565 (direct, 3 ms)"));
    }

    // A port the user pinned must be bound exactly (the bridge fails the join
    // if it is busy); only automatic stable ports may fall back.
    #[test]
    fn join_requires_a_pinned_local_port_exactly() {
        let mut e = env();
        e.mc("s1");
        e.mc("s2");
        e.app
            .mutate(
                "update",
                "s1",
                json!({"name":"Server s1","description":"","localPort":40000}),
            )
            .unwrap();
        e.join("s1").unwrap();
        let request = e.calls("join").remove(0);
        assert_eq!(request["options"]["LocalPort"], 40000);
        assert_eq!(request["options"]["PreferPort"], 40000);
        assert_eq!(request["options"]["ReservedPorts"], json!([20000]));
    }

    #[test]
    fn startup_logs_a_pinned_port_reset_by_migration() {
        let mut e = env();
        e.mc("s1");
        e.mc("s2");
        let path = e.dir.path().join("config.json");
        let mut legacy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for server in legacy["servers"].as_array_mut().unwrap() {
            server["localPort"] = json!(30000);
            server.as_object_mut().unwrap().remove("stablePort");
        }
        fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        e.app._profile = None;
        e.app = App::load_in(e.dir.path().to_path_buf()).unwrap();
        assert_eq!(e.app.server("s1").unwrap()["localPort"], 30000);
        assert_eq!(e.app.server("s2").unwrap()["localPort"], 0);
        let log = e.last_log();
        assert_eq!(log["kind"], "warning");
        let message = log["message"].as_str().unwrap();
        assert!(
            message.contains("Server s2") && message.contains("30000"),
            "{message}"
        );
        assert!(!message.contains("Server s1"), "{message}");
    }

    // The first Java server's stable port is 25565; if something else holds it
    // the tunnel falls back, and the list entry must follow the bound port.
    #[test]
    fn minecraft_list_entry_uses_the_port_the_tunnel_bound() {
        let mut e = env();
        e.mc("s1");
        let game_dir = e.dir.path().join("minecraft-home");
        e.app.minecraft.set_default_dir(game_dir.clone());
        e.app.cfg["settings"]["minecraftServerList"] = json!(true);
        let server = e.app.server("s1").unwrap();
        assert_eq!(server["stablePort"], 25565);
        let listed = |port: u16| {
            let raw = fs::read(game_dir.join("servers.dat")).unwrap();
            let needle = format!("127.0.0.1:{port}");
            raw.windows(needle.len()).any(|w| w == needle.as_bytes())
        };
        e.connect("s1", 41234);
        e.app.minecraft.shared().wait();
        assert!(listed(41234) && !listed(25565));
        assert_eq!(e.app.list_port(&server), 41234);
        e.command(json!({"method":"disconnect","id":"s1"})).unwrap();
        assert_eq!(e.app.list_port(&server), 25565);
    }

    #[test]
    fn join_rejects_unknown_servers_and_unreadable_addresses_before_any_effect() {
        let mut e = env();
        assert_eq!(e.join("nope").unwrap_err(), "server not found");
        e.mc("s1");
        // A sealed address that cannot be opened (for example another user's).
        e.app.mutate("remove", "s1", Value::Null).unwrap();
        e.app
            .mutate(
                "add",
                "",
                json!({"id":"s1","name":"Bad","description":"","game":"minecraft-java","proto":"tcp","port":25565,"localPort":0,
                       "addr":"not-sealed","addedAt":"2026-01-01T00:00:00Z"}),
            )
            .unwrap();
        assert_eq!(e.join("s1").unwrap_err(), "unrecognised secret format");
        assert!(e.calls("join").is_empty());
        assert!(
            !e.app.states.contains_key("s1"),
            "no lifecycle state was created"
        );
    }

    #[test]
    fn expired_saved_invitation_cannot_start_a_join() {
        let mut e = env();
        let stored = policy(
            "desktop.server_input",
            json!({"import":true,"value":{"name":"Expired","game":"minecraft-java","proto":"tcp","port":25565,
                   "addr":"synthetic-address","expiresAt":"2000-01-01T00:00:00Z"}}),
        )
        .unwrap();
        let view = e
            .app
            .save_server(stored, &json!({}), "", "Imported")
            .unwrap();
        e.app.cfg = config::dispatch(
            "config.client_open",
            json!({"path":e.dir.path().join("config.json")}),
        )
        .unwrap();
        let id = text(&view, "id");
        assert!(e.join(id).unwrap_err().contains("expired"));
        assert!(e.calls("join").is_empty());
        // The card keeps saying so, and a check has nothing to ask.
        assert_eq!(e.check_view(id)["state"], "expired");
        assert_eq!(e.check(id).unwrap()["state"], "expired");
        assert!(e.calls("check").is_empty());
        assert_eq!(view["expiresAt"], "2000-01-01T00:00:00Z");
    }

    // When the bridge rejects the join outright, no join_end will ever arrive,
    // so the host reports the failure itself: the display must leave
    // "connecting" and a plain retry must work without a Disconnect first.
    #[test]
    fn failed_bridge_join_shows_an_error_and_can_be_retried() {
        let mut e = env();
        e.mc("s1");
        e.fail("join", "resource must be stopped before replacement");
        assert_eq!(
            e.join("s1").unwrap_err(),
            "resource must be stopped before replacement"
        );
        assert!(e.app.resources.is_empty());
        assert_eq!(e.connection("s1")["state"], "error");
        e.script.borrow_mut().errors.clear();
        e.join("s1").unwrap();
        assert_eq!(e.connection("s1")["state"], "connecting");
        assert!(e.app.resources.contains_key("s1"));
        assert_eq!(e.calls("join").len(), 2);
    }

    // TestJoinFailurePreservesFriendlyError
    #[test]
    fn failed_join_reports_a_friendly_error_and_releases_the_resource() {
        let mut e = env();
        e.mc("s1");
        e.join("s1").unwrap();
        e.push(
            "s1",
            1,
            "join_end",
            json!({"hasTunnel":false,"failed":true,"cancelled":false,"noResponse":false,"error":"connection refused"}),
        );
        e.pump().unwrap();
        let view = e.connection("s1");
        assert_eq!(view["state"], "error");
        assert_eq!(view["message"], "Connection refused");
        assert_eq!(e.lifecycle(), ["join:s1:1", "stop:s1:1"]);
        assert!(e.app.resources.is_empty());
        assert_eq!(e.last_log()["kind"], "error");
        assert_eq!(
            e.last_log()["message"],
            "Could not connect to \u{201c}Server s1\u{201d}: Connection refused"
        );
        // A retry after an error is allowed and gets a fresh generation.
        e.join("s1").unwrap();
        assert_eq!(e.lifecycle().last().unwrap(), "join:s1:2");
    }

    #[test]
    fn no_response_is_reported_as_unreachable_and_is_a_warning() {
        let mut e = env();
        e.mc("s1");
        e.join("s1").unwrap();
        e.push(
            "s1",
            1,
            "join_end",
            json!({"failed":true,"noResponse":true,"error":"no response from server"}),
        );
        e.pump().unwrap();
        assert_eq!(e.connection("s1")["state"], "unreachable");
        assert_eq!(e.last_log()["kind"], "warning");
    }

    // TestStaleJoinSuccessClosesBeforeReplacementBinds
    #[test]
    fn stale_generation_callbacks_cannot_change_a_newer_join() {
        let mut e = env();
        e.mc("s1");
        e.join("s1").unwrap();
        e.command(json!({"method":"disconnect","id":"s1"})).unwrap();
        // The old generation is stopped before the replacement binds.
        assert_eq!(e.lifecycle(), ["join:s1:1", "stop:s1:1"]);
        e.join("s1").unwrap();
        assert_eq!(e.lifecycle(), ["join:s1:1", "stop:s1:1", "join:s1:2"]);
        let before = e.app.states["s1"].clone();
        let activity = e.app.activity.len();
        // Late callbacks from generation 1: a successful join that returned a
        // tunnel, a status, and an error.
        e.push(
            "s1",
            1,
            "join_end",
            json!({"hasTunnel":true,"failed":false,"status":connected(25565)}),
        );
        e.push("s1", 1, "status", json!({"state":"error"}));
        e.pump().unwrap();
        assert_eq!(e.app.states["s1"], before, "stale callback mutated state");
        assert_eq!(e.app.activity.len(), activity);
        assert_eq!(e.app.resources["s1"], 2);
        assert_eq!(e.calls("join").len(), 2);
        // The current generation still completes normally.
        e.push(
            "s1",
            2,
            "join_end",
            json!({"hasTunnel":true,"failed":false,"status":connected(25565)}),
        );
        e.pump().unwrap();
        assert_eq!(e.connection("s1")["state"], "connected");
    }

    #[test]
    fn terminal_events_are_applied_after_statuses_regardless_of_arrival_order() {
        let mut e = env();
        e.mc("s1");
        e.join("s1").unwrap();
        // The terminal event arrives first, but the status carries its final value.
        e.push(
            "s1",
            1,
            "join_end",
            json!({"hasTunnel":true,"failed":false,"status":{"state":"connecting"}}),
        );
        e.push("s1", 1, "status", connected(25565));
        e.pump().unwrap();
        // Status was applied first (ignored while pending), then join_end; the
        // tunnel is up with the join_end status.
        assert_eq!(e.app.states["s1"]["tunnel"], true);
    }

    #[test]
    fn disconnect_stops_the_exact_generation_and_clears_ownership() {
        let mut e = env();
        e.mc("s1");
        e.connect("s1", 25565);
        e.command(json!({"method":"disconnect","id":"s1"})).unwrap();
        assert_eq!(e.lifecycle(), ["join:s1:1", "stop:s1:1"]);
        assert!(e.app.resources.is_empty());
        assert_eq!(e.connection("s1")["state"], "disconnected");
        assert_eq!(e.last_log()["kind"], "disconnect");
        // Disconnecting again is harmless and stops nothing more.
        e.command(json!({"method":"disconnect","id":"s1"})).unwrap();
        assert_eq!(e.calls("stop").len(), 1);
    }

    // TestRetryRetainsBusyPortGuardUntilTunnelClosed
    #[test]
    fn retry_stops_the_predecessor_first_and_the_port_guard_persists_while_unreachable() {
        let mut e = env();
        e.mc("s1");
        e.join("s1").unwrap();
        e.push(
            "s1",
            1,
            "join_end",
            json!({"hasTunnel":true,"failed":false,"status":{"state":"unreachable"}}),
        );
        e.pump().unwrap();
        assert_eq!(e.connection("s1")["state"], "unreachable");
        // An unreachable resource still holds its local port.
        let error = e
            .command(json!({"method":"updateServer","id":"s1","name":"World","description":"","localPort":12345}))
            .unwrap_err();
        assert_eq!(error, "disconnect before changing the local port");
        assert_eq!(e.app.server("s1").unwrap()["localPort"], 0);
        // Retrying stops generation 1 before generation 2 binds.
        e.join("s1").unwrap();
        assert_eq!(e.lifecycle(), ["join:s1:1", "stop:s1:1", "join:s1:2"]);
        assert_eq!(e.app.resources["s1"], 2);
    }

    #[test]
    fn local_port_can_change_when_idle_and_renames_are_always_allowed() {
        let mut e = env();
        e.mc("s1");
        let view = e
            .command(json!({"method":"updateServer","id":"s1","name":"  Renamed ","description":" d ","localPort":30000}))
            .unwrap();
        assert_eq!(view["name"], "Renamed");
        assert_eq!(view["description"], "d");
        assert_eq!(view["localPort"], 30000);
        e.connect("s1", 30000);
        let view = e
            .command(json!({"method":"updateServer","id":"s1","name":"Again","description":"","localPort":30000}))
            .unwrap();
        assert_eq!(view["name"], "Again");
        assert_eq!(view["connection"]["state"], "connected");
        assert!(e
            .command(json!({"method":"updateServer","id":"s1","name":"x","description":"","localPort":70000}))
            .is_err());
        assert_eq!(
            e.command(json!({"method":"updateServer","id":"missing","name":"x","description":"","localPort":0}))
                .unwrap_err(),
            "server not found"
        );
    }

    // TestRustClientWriteFailurePreservesMemory
    #[test]
    fn a_failed_config_write_leaves_the_in_memory_configuration_unchanged() {
        let mut e = env();
        e.mc("s1");
        e.break_config_file();
        e.command(json!({"method":"updates"})).unwrap();
        let before = e.app.cfg.clone();
        assert!(e
            .command(json!({"method":"updateServer","id":"s1","name":"after","description":"","localPort":0}))
            .is_err());
        assert_eq!(e.app.cfg, before);
        assert_eq!(e.app.server("s1").unwrap()["name"], "Server s1");
        let settings = json!({"demoMode":true,"autoReconnect":true});
        assert!(e
            .command(json!({"method":"updateSettings","settings":settings}))
            .is_err());
        assert_eq!(e.app.cfg, before);
        assert!(e.command(json!({"method":"settings"})).unwrap()["demoMode"] != true);
        assert_eq!(
            e.app.updates & 1,
            0,
            "a failed update must not announce a change"
        );
    }

    #[test]
    fn remove_server_restores_the_lifecycle_when_the_write_fails_and_logs_on_success() {
        let mut e = env();
        e.mc("s1");
        e.break_config_file();
        assert!(e
            .command(json!({"method":"removeServer","id":"s1"}))
            .is_err());
        assert!(e.app.server("s1").is_ok());
        // The failed removal did not leave the entry closed: it can still join.
        e.join("s1").unwrap();
        e.command(json!({"method":"disconnect","id":"s1"})).unwrap();

        let dir = e.dir.path().join("config.json");
        fs::remove_dir(&dir).unwrap();
        e.mc("s2");
        e.connect("s2", 25565);
        e.command(json!({"method":"removeServer","id":"s2"}))
            .unwrap();
        assert!(e.app.server("s2").is_err());
        // Removal closed the live tunnel and logged the removal.
        assert_eq!(e.lifecycle().last().unwrap(), "stop:s2:1");
        assert_eq!(
            e.last_log()["message"],
            "Removed server \u{201c}Server s2\u{201d}"
        );
        assert_eq!(
            e.command(json!({"method":"removeServer","id":"s2"}))
                .unwrap_err(),
            "server not found"
        );
        // A removed id cannot be re-joined while closed: its lifecycle is closed.
        assert_eq!(e.join("s2").unwrap_err(), "server not found");
    }

    #[test]
    fn check_probes_the_server_and_releases_the_probe_when_it_ends() {
        let mut e = env();
        e.mc("s1");
        let started = e.check("s1").unwrap();
        assert_eq!(started["state"], "checking");
        assert_eq!(e.lifecycle(), ["check:s1:1"]);
        let request = e.calls("check").remove(0);
        assert_eq!(request["address"], "synthetic-address");
        assert_eq!(request["options"]["Game"], "minecraft-java");
        assert_eq!(request["options"]["Proto"], "tcp");
        assert_eq!(request["options"]["TunnelPort"], 25565);
        assert_eq!(request["allowLocalRelay"], false);
        assert_eq!(e.app.resources["s1"], 1);
        // A duplicate request while probing does not start a second probe.
        assert_eq!(e.check("s1").unwrap()["state"], "checking");
        assert_eq!(e.calls("check").len(), 1);

        e.push(
            "s1",
            1,
            "check_end",
            json!({"outcome":"online","gameReachable":"yes","latencyMs":12.5,"path":"direct"}),
        );
        e.pump().unwrap();
        let view = e.check_view("s1");
        assert_eq!(view["state"], "online");
        assert_eq!(view["latencyMs"], 12.5);
        assert_eq!(e.lifecycle(), ["check:s1:1", "stop:s1:1"]);
        assert!(e.app.resources.is_empty());
    }

    #[test]
    fn check_outcomes_error_and_cancelled() {
        let mut e = env();
        e.mc("s1");
        e.check("s1").unwrap();
        e.push("s1", 1, "check_end", json!({"outcome":"error"}));
        e.pump().unwrap();
        let view = e.check_view("s1");
        assert_eq!(view["state"], "unreachable");
        assert!(view["message"].as_str().unwrap().starts_with("No response"));
        // A cancelled probe restores the previous result.
        e.check("s1").unwrap();
        e.push("s1", 2, "check_end", json!({"outcome":"cancelled"}));
        e.pump().unwrap();
        assert_eq!(e.check_view("s1")["state"], "unreachable");
    }

    #[test]
    fn check_reports_unknown_servers_and_unreadable_addresses_without_probing() {
        let mut e = env();
        assert_eq!(e.check("nope").unwrap()["state"], "unknown");
        e.app
            .mutate(
                "add",
                "",
                json!({"id":"s1","name":"Bad","description":"","game":"minecraft-java","proto":"tcp","port":25565,"localPort":0,
                       "addr":"not-sealed","addedAt":"2026-01-01T00:00:00Z"}),
            )
            .unwrap();
        let result = e.check("s1").unwrap();
        assert_eq!(result["state"], "failed");
        assert!(text(&result, "message").contains("saved address"));
        assert!(e.calls("check").is_empty());
        assert!(e.app.resources.is_empty());
    }

    // TestCheckDuplicateCancellationRestoreAndRemoveWait (host half) and the
    // connected shortcut from TestJoinMarksPending...
    #[test]
    fn check_while_connected_answers_from_the_live_status_and_join_cancels_a_probe() {
        let mut e = env();
        e.mc("s1");
        e.connect("s1", 25565);
        let result = e.check("s1").unwrap();
        assert_eq!(result["state"], "online");
        assert_eq!(result["message"], "Game server answered");
        assert!(e.calls("check").is_empty());

        let mut e = env();
        e.mc("s1");
        e.check("s1").unwrap();
        // Joining while probing cancels the probe (stop of its generation) first.
        e.join("s1").unwrap();
        assert_eq!(e.lifecycle(), ["check:s1:1", "stop:s1:1", "join:s1:2"]);
        // The cancelled probe's late result is inert.
        let before = e.app.states["s1"].clone();
        e.push(
            "s1",
            1,
            "check_end",
            json!({"outcome":"online","gameReachable":"yes","latencyMs":1.0,"path":"direct"}),
        );
        e.pump().unwrap();
        assert_eq!(e.app.states["s1"], before);
    }

    #[test]
    fn check_all_probes_servers_one_at_a_time() {
        let mut e = env();
        e.mc("s1");
        e.mc("s2");
        e.command(json!({"method":"checkAll"})).unwrap();
        e.pump().unwrap();
        assert_eq!(e.lifecycle(), ["check:s1:1"]);
        // While s1 is still checking, nothing else starts.
        e.pump().unwrap();
        e.pump().unwrap();
        assert_eq!(e.lifecycle(), ["check:s1:1"]);
        e.push(
            "s1",
            1,
            "check_end",
            json!({"outcome":"online","gameReachable":"yes","latencyMs":1.0,"path":"direct"}),
        );
        e.pump().unwrap();
        assert_eq!(e.lifecycle(), ["check:s1:1", "stop:s1:1", "check:s2:1"]);
    }

    #[test]
    fn background_checks_use_the_probe_and_ignore_completions_after_opt_out() {
        let mut e = env();
        e.mc("s1");
        e.app.startup = None;
        e.pump().unwrap();
        assert!(e.calls("check").is_empty());
        e.app
            .presence
            .set_enabled(true, Instant::now() - Duration::from_secs(135));
        e.pump().unwrap();
        let first = e.app.resources["s1"];
        assert_eq!(e.app.presence.active.as_ref().unwrap().1, first);
        e.push("s1", first, "check_end", json!({"outcome":"error"}));
        e.pump().unwrap();
        assert!(e.app.presence.take_notice(Instant::now()).is_none());

        e.check("s1").unwrap();
        let second = e.app.resources["s1"];
        e.push(
            "s1",
            second,
            "check_end",
            json!({"outcome":"online","gameReachable":"yes"}),
        );
        e.pump().unwrap();
        assert_eq!(
            e.app.presence.take_notice(Instant::now()).as_deref(),
            Some("s1")
        );

        let mut disabled = e.app.cfg["settings"].clone();
        disabled["presenceNotifications"] = json!(false);
        e.app.presence = Presence::default();
        e.app
            .presence
            .set_enabled(true, Instant::now() - Duration::from_secs(135));
        e.pump().unwrap();
        let pending = e.app.resources["s1"];
        e.command(json!({"method":"updateSettings","settings":disabled}))
            .unwrap();
        assert!(!e.app.resources.contains_key("s1"));
        e.push("s1", pending, "check_end", json!({"outcome":"error"}));
        e.pump().unwrap();
        assert_eq!(e.check_view("s1")["state"], "online");
        assert!(e.app.presence.take_notice(Instant::now()).is_none());
    }

    #[test]
    fn factorio_presence_requires_a_game_reply() {
        let mut e = env();
        e.add("factorio", "factorio", "udp", 34197);
        let app = &mut e.app;
        app.presence.set_enabled(true, Instant::now());
        assert_eq!(
            app.is_online("factorio", &json!({"state":"unknown"}), true),
            None
        );
        app.presence.observe("factorio", false, Instant::now());
        assert!(app.presence.take_notice(Instant::now()).is_none());

        app.presence.observe("factorio", true, Instant::now());
        assert_eq!(
            app.presence.take_notice(Instant::now()).as_deref(),
            Some("factorio")
        );
    }

    #[test]
    fn startup_checks_begin_once_the_deadline_passes() {
        let mut e = env();
        e.mc("s1");
        e.pump().unwrap();
        assert!(
            e.calls("check").is_empty(),
            "the startup delay has not elapsed"
        );
        e.app.startup = Some(Instant::now());
        e.pump().unwrap();
        assert_eq!(e.lifecycle(), ["check:s1:1"]);
        assert!(e.app.startup.is_none());
    }

    #[test]
    fn demo_servers_simulate_a_connection_without_touching_the_network() {
        let mut e = env();
        assert_eq!(e.join("demo-mc").unwrap_err(), "demo mode is off");
        let mut settings = e.app.cfg["settings"].clone();
        settings["demoMode"] = json!(true);
        e.app.mutate("settings", "", settings).unwrap();
        assert_eq!(e.join("demo-nope").unwrap_err(), "server not found");

        e.join("demo-mc").unwrap();
        assert_eq!(e.app.timers["demo-mc"].2, 25565);
        assert!(e.calls("join").is_empty(), "demo must not reach the bridge");
        assert_eq!(e.connection("demo-mc")["state"], "connecting");
        let servers = e.app.servers().unwrap();
        assert_eq!(servers.as_array().unwrap().len(), 3);
        assert_eq!(servers[0]["demo"], true);
        assert_eq!(servers[0]["connection"]["state"], "connecting");

        // The simulated connection completes when its timer fires.
        e.app.timers.get_mut("demo-mc").unwrap().1 = Instant::now();
        e.pump().unwrap();
        assert!(e.app.timers.is_empty());
        let view = e.connection("demo-mc");
        assert_eq!(view["state"], "connected");
        assert_eq!(view["localAddr"], "127.0.0.1:25565");
        assert_eq!(view["simulated"], true);

        e.command(json!({"method":"disconnect","id":"demo-mc"}))
            .unwrap();
        assert_eq!(e.connection("demo-mc")["state"], "disconnected");
    }

    #[test]
    fn replacing_a_demo_join_discards_the_old_timer() {
        let mut e = env();
        let mut settings = e.app.cfg["settings"].clone();
        settings["demoMode"] = json!(true);
        e.app.mutate("settings", "", settings).unwrap();
        e.join("demo-bedrock").unwrap();
        let first = e.app.timers["demo-bedrock"].0;
        e.command(json!({"method":"disconnect","id":"demo-bedrock"}))
            .unwrap();
        e.join("demo-bedrock").unwrap();
        let second = e.app.timers["demo-bedrock"].0;
        assert_eq!(second, first + 1);
        // A timer for the old generation firing late changes nothing.
        let before = e.app.states["demo-bedrock"].clone();
        e.app
            .step(
                "demo-bedrock",
                json!({"type":"demo_timer","generation":first,"port":19132,"now":now()}),
            )
            .unwrap();
        assert_eq!(e.app.states["demo-bedrock"], before);
        assert_eq!(e.app.timers["demo-bedrock"].2, 19132);
    }

    #[test]
    fn shutdown_closes_every_resource_then_shuts_the_bridge_down() {
        let mut e = env();
        e.mc("s1");
        e.mc("s2");
        e.connect("s1", 25565);
        e.check("s2").unwrap();
        e.app.checks.push("s2".into());
        e.app.startup = Some(Instant::now());
        e.app.shutdown().unwrap();
        // The bridge closes everything at once, so nothing is stopped one by one.
        let tail: Vec<_> = e.lifecycle().into_iter().skip(2).collect();
        assert_eq!(tail, ["shutdown"]);
        assert_eq!(e.calls("host_stop_all").len(), 1);
        assert!(e.app.timers.is_empty());
        assert!(e.app.checks.is_empty());
        assert!(e.app.startup.is_none());
    }

    #[test]
    fn shutdown_reports_failures_but_still_shuts_the_bridge_down() {
        let mut e = env();
        e.fail("host_stop_all", "stop failed");
        assert_eq!(e.app.shutdown().unwrap_err(), "stop failed");
        assert_eq!(e.lifecycle().last().unwrap(), "shutdown");
        let mut e = env();
        e.fail("shutdown", "close failed");
        assert_eq!(e.app.shutdown().unwrap_err(), "close failed");
    }

    #[test]
    fn open_initialises_the_bridge_and_shuts_it_down_if_loading_fails() {
        let script = script();
        let _bridge = fake(&script);
        let calls = || -> Vec<String> {
            script
                .borrow()
                .calls
                .iter()
                .map(|c| c["method"].as_str().unwrap().to_owned())
                .collect()
        };
        // init failing short-circuits before anything is loaded.
        script
            .borrow_mut()
            .errors
            .insert("init".into(), "already".into());
        assert_eq!(App::open().err().unwrap(), Failure::other("already", None));
        assert_eq!(calls(), ["init"]);
    }

    #[test]
    fn a_second_instance_cannot_open_the_same_profile() {
        let mut e = env();
        e.mc("s1");
        let files = || -> BTreeMap<PathBuf, Vec<u8>> {
            fs::read_dir(e.dir.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .map(|path| (path.clone(), fs::read(&path).unwrap()))
                .collect()
        };
        let before = files();
        let error = App::load_in(e.dir.path().to_path_buf()).err().unwrap();
        assert_eq!(error.reason, Reason::AlreadyRunning);
        assert!(files() == before);
        let dir = e.dir.path().to_path_buf();
        drop(e.app);
        assert!(App::load_in(dir).is_ok());
    }

    #[test]
    fn an_identity_from_another_account_is_told_apart_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.json");
        let script = script();
        let _bridge = fake(&script);
        for (identity, locked) in [
            (r#"{"version":1,"private_key":"gls1:!!!"}"#, true),
            (r#"{"version":2,"private_key":"gls1:!!!"}"#, false),
            ("{broken", false),
        ] {
            fs::write(&path, identity).unwrap();
            let error = App::load_in(dir.path().to_path_buf()).err().unwrap();
            assert_eq!(
                matches!(error.reason, Reason::LockedIdentity(_)),
                locked,
                "{error:?}"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), identity);
        }
        assert!(
            script.borrow().calls.is_empty(),
            "no identity was generated"
        );
    }

    #[test]
    fn closing_asks_only_if_a_game_connection_would_end() {
        let state =
            |status: &str, demo: bool| json!({"tunnel":true,"demo":demo,"status":{"state":status}});
        let warn = |friends, states: &[Value]| Disconnects::of(friends, states.iter()).warning();
        assert_eq!(warn(false, &[]), None);
        assert_eq!(
            warn(
                false,
                &[
                    state("unreachable", false),
                    state("connected", true),
                    json!({"pending":true,"tunnel":false})
                ]
            ),
            None
        );
        for status in ["connected", "reconnecting"] {
            let text = warn(false, &[state(status, false)]).unwrap();
            assert!(text.starts_with("Your game"));
        }
        assert!(warn(true, &[]).unwrap().starts_with("Friends"));
        assert!(warn(true, &[state("connected", false)])
            .unwrap()
            .contains("your own game"));

        let mut e = env();
        e.mc("s1");
        assert_eq!(
            e.command(json!({"method":"overview"})).unwrap()["closingWarning"],
            Value::Null
        );
        e.connect("s1", 25565);
        assert!(e.command(json!({"method":"overview"})).unwrap()["closingWarning"].is_string());
        e.command(json!({"method":"disconnect","id":"s1"})).unwrap();
        assert!(!e.app.disconnects().player);
    }

    #[test]
    fn the_worker_hurries_only_while_something_is_pending() {
        let mut e = env();
        assert!(e.app.busy(), "startup checks are due");
        e.app.startup = None;
        assert!(!e.app.busy());
        e.mc("s1");
        e.check("s1").unwrap();
        assert!(e.app.busy());
        let generation = e.app.resources["s1"];
        e.push("s1", generation, "check_end", json!({"outcome":"error"}));
        e.pump().unwrap();
        assert!(!e.app.busy());
        e.join("s1").unwrap();
        assert!(e.app.busy());
        let generation = e.app.resources["s1"];
        e.push(
            "s1",
            generation,
            "join_end",
            json!({"hasTunnel":true,"failed":false,"status":connected(25565)}),
        );
        e.pump().unwrap();
        e.app.cfg["settings"]["verboseLogging"] = json!(true);
        assert!(!e.app.busy(), "a steady connection needs no fast polling");
    }

    #[test]
    fn listing_servers_unlocks_each_address_once_and_reads_stats_once() {
        let mut e = env();
        for id in ["s1", "s2", "s3"] {
            e.mc(id);
        }
        let first = e.command(json!({"method":"servers"})).unwrap();
        assert_eq!(e.calls("stats").len(), 1);
        assert_eq!(e.calls("validate").len(), 3);
        for _ in 0..5 {
            assert_eq!(e.command(json!({"method":"servers"})).unwrap(), first);
        }
        assert_eq!(e.calls("validate").len(), 3);
        // A different address for the same server is read again.
        e.app.cfg["servers"][0]["addr"] = json!(storage::seal("another-address").unwrap());
        e.command(json!({"method":"servers"})).unwrap();
        assert_eq!(e.calls("validate").len(), 4);
        e.command(json!({"method":"removeServer","id":"s2"}))
            .unwrap();
        assert!(!e.app.details.contains_key("s2"));
    }

    #[test]
    fn stats_are_attached_to_lifecycle_events_for_the_matching_server_only() {
        let mut e = env();
        e.mc("s1");
        e.mc("s2");
        e.connect("s1", 25565);
        e.script.borrow_mut().stats = json!({"s1":{"generation":1,"state":"reconnecting","localAddr":"127.0.0.1:25565","localPort":25565}});
        assert_eq!(e.connection("s1")["state"], "reconnecting");
        assert_eq!(e.connection("s2")["state"], "disconnected");
    }

    #[test]
    fn every_bridge_log_line_is_written_in_order_and_the_file_stays_bounded() {
        let mut e = env();
        let path = e.dir.path().join("gamelink.log");
        let old = e.dir.path().join("gamelink.log.1");
        let lines: Vec<_> = (0..50).map(|n| format!("line {n}")).collect();
        e.push("s1", 1, "log", json!({"lines":lines,"dropped":0}));
        e.pump().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), lines.join("\n") + "\n");
        e.push("s1", 1, "log", json!({"lines":["last"],"dropped":12}));
        e.pump().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.ends_with(" 12 more lines were not recorded\n"),
            "{text}"
        );
        for n in 0..3 {
            fs::write(&path, vec![b'0' + n; LOG_LIMIT as usize + 1]).unwrap();
            e.push(
                "s1",
                1,
                "log",
                json!({"lines":["after rotation"],"dropped":0}),
            );
            e.pump().unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), "after rotation\n");
            assert_eq!(fs::read(&old).unwrap()[0], b'0' + n);
        }
    }

    #[test]
    fn verbose_logging_applies_at_once_and_after_a_restart() {
        let mut e = env();
        assert!(e.calls("verbose").is_empty());
        let mut settings = e.app.cfg["settings"].clone();
        settings["verboseLogging"] = json!(true);
        e.command(json!({"method":"updateSettings","settings":settings}))
            .unwrap();
        e.command(json!({"method":"updateSettings","settings":settings}))
            .unwrap();
        assert_eq!(e.calls("verbose").len(), 1);
        e.app._profile = None;
        e.app = App::load_in(e.dir.path().to_path_buf()).unwrap();
        assert_eq!(e.calls("verbose")[1]["verbose"], true);
        settings["verboseLogging"] = json!(false);
        e.command(json!({"method":"updateSettings","settings":settings}))
            .unwrap();
        assert_eq!(e.calls("verbose")[2]["verbose"], false);
    }

    /// Plays one background check of a server, from offline to `outcome`.
    fn notice_after(game: &str, proto: &str, outcome: Value) -> Option<String> {
        let mut e = env();
        e.app.startup = None;
        e.add("s1", game, proto, 7000);
        e.app.presence.set_enabled(true, Instant::now());
        for event in [json!({"outcome":"error"}), outcome] {
            e.check("s1").unwrap();
            let generation = e.app.resources["s1"];
            e.push("s1", generation, "check_end", event);
            e.pump().unwrap();
        }
        e.app.take_notification(Instant::now())
    }

    #[test]
    fn a_server_that_comes_back_is_announced_as_what_was_confirmed() {
        let answered = |reachable: &str| json!({"outcome":"online","gameReachable":reachable});
        let online = Some("Server s1 is online".to_owned());
        let host = Some("The host of Server s1 is online".to_owned());
        assert_eq!(
            notice_after("minecraft-java", "tcp", answered("yes")),
            online
        );
        // A Java server that hides its status, and games that cannot be asked.
        assert_eq!(
            notice_after("minecraft-java", "tcp", answered("unknown")),
            host
        );
        assert_eq!(notice_after("custom", "tcp", answered("unknown")), host);
        assert_eq!(notice_after("custom", "udp", answered("unknown")), host);
        assert_eq!(notice_after("factorio", "udp", answered("unknown")), None);
        assert_eq!(notice_after("custom", "tcp", answered("no")), None);
        let offline = json!({"outcome":"network_error"});
        assert_eq!(notice_after("minecraft-java", "tcp", offline), None);
    }

    /// "game" is connected directly. "same" shares its relay, "other" does not.
    fn shared_relay() -> Env {
        let mut e = env();
        e.app.startup = None;
        for (id, relay) in [
            ("game", "one.example"),
            ("same", "one.example"),
            ("other", "two.example"),
        ] {
            let address = format!("address-{id}");
            e.script
                .borrow_mut()
                .relays
                .insert(address.clone(), json!([relay]));
            e.mc(id);
            let last = e.app.cfg["servers"].as_array_mut().unwrap().last_mut();
            last.unwrap()["addr"] = json!(storage::seal(&address).unwrap());
        }
        e.connect("game", 25565);
        e
    }

    fn game_path(e: &mut Env, path: &str) {
        let mut status = connected(25565);
        status["path"] = json!(path);
        e.push("game", 1, "status", status);
        e.pump().unwrap();
    }

    #[test]
    fn background_checks_leave_the_relay_of_a_connected_game_alone() {
        let mut e = shared_relay();
        game_path(&mut e, "relay");

        let skipped = e.command(json!({"method":"checkAll"})).unwrap();
        assert!(skipped
            .as_str()
            .unwrap()
            .starts_with("1 server was not checked"));
        for _ in 0..5 {
            e.pump().unwrap();
        }
        assert_eq!(e.lifecycle(), ["join:game:1", "check:other:1"]);
        assert_eq!(e.check_view("same")["message"], "Not checked yet");
        e.push("other", 1, "check_end", json!({"outcome":"error"}));
        e.pump().unwrap();

        // Notification checks skip it too, and draw no conclusion from that.
        e.app
            .presence
            .set_enabled(true, Instant::now() - Duration::from_secs(135));
        for _ in 0..3 {
            e.app.presence.hurry();
            e.pump().unwrap();
        }
        let checks: Vec<_> = e.calls("check").iter().map(|c| c["id"].clone()).collect();
        assert_eq!(checks, ["other", "other"], "the round went past “same”");

        // Asked for by hand, the answer says why nothing happened.
        let result = e.command(json!({"method":"check","id":"same"})).unwrap();
        let why = text(&result, "skipped");
        assert!(
            why.contains("“Server same”") && why.contains("“Server game”"),
            "{why}"
        );
        assert_eq!(result["state"], "unknown");
        // A direct connection does not depend on the relay.
        game_path(&mut e, "direct");
        let result = e.command(json!({"method":"check","id":"same"})).unwrap();
        assert_eq!(result["state"], "checking");
    }

    #[test]
    fn keep_trying_does_not_start_on_the_relay_of_a_connected_game() {
        let mut e = shared_relay();
        e.join("same").unwrap();
        e.no_answer("same");
        game_path(&mut e, "relay");
        let joins = e.calls("join").len();
        let retry = json!({"method":"keepTrying","id":"same"});
        let error = e.command(retry.clone()).unwrap_err();
        assert!(error.contains("same relay as “Server game”"), "{error}");
        assert!(e.app.keep_trying.is_none());
        assert_eq!(e.calls("join").len(), joins);
        game_path(&mut e, "direct");
        e.command(retry).unwrap();
        assert_eq!(e.calls("join").len(), joins + 1);
    }

    #[test]
    fn keep_trying_ends_when_a_connected_game_falls_back_to_the_same_relay() {
        let mut e = shared_relay();
        e.join("same").unwrap();
        e.no_answer("same");
        e.command(json!({"method":"keepTrying","id":"same"}))
            .unwrap();
        e.no_answer("same");
        game_path(&mut e, "relay");
        let joins = e.calls("join").len();
        let next = e.app.keep_trying.as_ref().unwrap().next.unwrap();
        e.app.try_again(next).unwrap();
        assert_eq!(e.calls("join").len(), joins);
        assert!(e.app.keep_trying.is_none());
        assert!(text(&e.last_log(), "message").contains("same relay as “Server game”"));
    }

    #[test]
    fn a_status_of_a_closing_connection_does_not_revive_the_card() {
        let mut e = env();
        e.mc("s1");
        e.connect("s1", 25565);
        let mut live = connected(25565);
        live["generation"] = json!(1);
        e.script.borrow_mut().stats = json!({"s1":live});
        let request = |method: &str| {
            serde_json::to_value(Request {
                method: method.into(),
                id: "s1".into(),
                ..Request::default()
            })
            .unwrap()
        };
        let shown = |e: &mut Env| {
            let servers = e.app.command(&request("servers"), None).unwrap();
            servers[0]["connection"]["state"].clone()
        };
        e.app.command(&request("disconnect"), None).unwrap();
        assert_eq!(e.app.stops.len(), 1, "the bridge has not stopped it yet");
        assert_eq!(shown(&mut e), "disconnected");
        // Nor does it pass for the next connection, which waits for the stop.
        e.app.command(&request("join"), None).unwrap();
        assert_eq!(shown(&mut e), "connecting");
        e.app.command(&request("disconnect"), None).unwrap();
        e.app.settle();
        e.script.borrow_mut().stats = json!({});
        assert_eq!(shown(&mut e), "disconnected");
    }

    #[test]
    fn the_profile_stays_locked_until_the_last_list_sync_has_ended() {
        let e = env();
        let (app, dir) = (e.app, e.dir.path().to_path_buf());
        let shared = app.minecraft.shared();
        let held = shared.hold();
        std::thread::scope(|scope| {
            let closing = scope.spawn(move || drop(app));
            std::thread::sleep(Duration::from_millis(300));
            assert!(!closing.is_finished());
            assert!(ProfileLock::acquire(&dir).is_err());
            drop(held);
            closing.join().unwrap();
            assert!(ProfileLock::acquire(&dir).is_ok());
        });
    }

    #[test]
    #[cfg(unix)]
    fn a_game_is_not_started_for_a_server_that_was_left_meanwhile() {
        use std::os::unix::fs::PermissionsExt;
        for left_by in ["disconnect", "removeServer", ""] {
            let mut e = env();
            e.mc("s1");
            let (exe, started) = (e.dir.path().join("game"), e.dir.path().join("started"));
            fs::write(&exe, "#!/bin/sh\ntouch \"$(dirname \"$0\")/started\"\n").unwrap();
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
            e.app
                .minecraft
                .set_default_dir(e.dir.path().join("minecraft"));
            e.app.cfg["settings"]["minecraftServerList"] = json!(true);
            e.app.cfg["settings"]["gameExecutables"] = json!({"minecraft-java":exe});
            e.connect("s1", 25565);
            let request = serde_json::to_value(Request {
                method: "launchGame".into(),
                id: "s1".into(),
                ..Request::default()
            })
            .unwrap();
            let plan = e.app.command(&request, None).unwrap();
            assert_eq!(plan["waitForList"], true);
            if !left_by.is_empty() {
                e.command(json!({"method":left_by,"id":"s1"})).unwrap();
            }
            let host = Mutex::new(Some(e.app));
            let result = launch(&host, "s1", &plan);
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(result.is_ok(), left_by.is_empty(), "{left_by}");
            assert_eq!(started.exists(), left_by.is_empty(), "{left_by}");
        }
    }

    #[test]
    fn keep_trying_waits_between_attempts_and_connects_once_approved() {
        let mut e = env();
        e.mc("s1");
        let retry = json!({"method":"keepTrying","id":"s1"});
        assert!(e.command(retry.clone()).is_err(), "nothing was tried yet");
        e.join("s1").unwrap();
        e.no_answer("s1");
        let history = e.app.activity.len();
        e.command(retry).unwrap();
        let until = |e: &mut Env| {
            e.command(json!({"method":"servers"})).unwrap()[0]["connection"]["keepTryingUntil"]
                .clone()
        };
        assert!(until(&mut e).is_string());
        assert_eq!(e.calls("join").len(), 2, "the first attempt starts at once");
        // Pressing the button twice changes nothing.
        let first = until(&mut e);
        e.command(json!({"method":"keepTrying","id":"s1"})).unwrap();
        assert_eq!(until(&mut e), first);
        assert_eq!(e.calls("join").len(), 2);
        for attempts in 2..5 {
            let ended = Instant::now();
            e.no_answer("s1");
            let next = e.app.keep_trying.as_ref().unwrap().next.unwrap();
            assert!(next >= ended + RETRY_PAUSE);
            e.app.try_again(next - Duration::from_millis(1)).unwrap();
            assert_eq!(e.calls("join").len(), attempts);
            e.app.try_again(next).unwrap();
            assert_eq!(e.calls("join").len(), attempts + 1);
        }
        assert_eq!(e.app.activity.len(), history, "attempts fill no history");
        let generation = e.app.resources["s1"];
        e.push(
            "s1",
            generation,
            "join_end",
            json!({"hasTunnel":true,"failed":false,"status":connected(25565)}),
        );
        e.pump().unwrap();
        assert_eq!(e.connection("s1")["state"], "connected");
        assert_eq!(until(&mut e), Value::Null);
        assert_eq!(e.last_log()["kind"], "connect");
    }

    #[test]
    fn keep_trying_ends_by_itself_and_when_the_player_moves_on() {
        let start = || {
            let mut e = env();
            e.app.startup = None;
            e.mc("s1");
            e.mc("s2");
            e.join("s1").unwrap();
            e.no_answer("s1");
            e.command(json!({"method":"keepTrying","id":"s1"})).unwrap();
            e
        };
        let mut e = start();
        e.no_answer("s1");
        for method in [
            "updates",
            "servers",
            "overview",
            "activity",
            "hostedGames",
            "hostedActivity",
            "settings",
        ] {
            e.command(json!({"method":method})).unwrap();
        }
        assert!(e.app.keep_trying.is_some(), "looking around is fine");
        e.app.try_again(Instant::now() + RETRY_LIMIT).unwrap();
        assert!(e.app.keep_trying.is_none());
        assert!(text(&e.last_log(), "message").starts_with("Stopped trying"));
        assert_eq!(e.connection("s1")["state"], "unreachable");

        for (method, id) in [
            ("join", "s2"),
            ("disconnect", "s1"),
            ("removeServer", "s1"),
            ("check", "s2"),
        ] {
            let mut e = start();
            e.command(json!({"method":method,"id":id})).unwrap();
            assert!(e.app.keep_trying.is_none(), "{method}");
        }
        // An answer other than silence needs the player.
        let mut e = start();
        let generation = e.app.resources["s1"];
        let busy = json!({"failed":true,"error":"local port is in use"});
        e.push("s1", generation, "join_end", busy);
        e.pump().unwrap();
        assert!(e.app.keep_trying.is_none());
        assert_eq!(e.connection("s1")["state"], "error");
    }

    #[test]
    fn importing_a_saved_server_again_updates_it_in_place() {
        let mut e = env();
        let script = e.script.clone();
        let key = |address: &str, key: &str| {
            script.borrow_mut().keys.insert(address.into(), key.into());
        };
        key("tcFirst", "nodekey:world");
        key("tcMoved", "nodekey:world");
        key("tcRotated", "nodekey:rotated");
        let import = |e: &mut Env, invite: &Value, replace: &str| {
            e.command(
                json!({"method":"importInvite","text":invite,"localPort":0,"replace":replace}),
            )
        };
        let preview = |e: &mut Env, invite: &Value| {
            e.command(json!({"method":"previewInvite","text":invite}))
                .unwrap()
        };
        let first = e.invite("World", 25565, "tcFirst");
        assert_eq!(preview(&mut e, &first)["saved"], Value::Null);
        let added = import(&mut e, &first, "").unwrap();
        assert_eq!(added["updated"], false);
        let id = text(&added, "id").to_owned();
        e.command(json!({"method":"updateServer","id":id,"name":"My world","description":"mine","localPort":30000}))
            .unwrap();

        // The same invitation, and one for the same server on another port.
        for (address, port) in [("tcFirst", 25565), ("tcMoved", 25570)] {
            let invite = e.invite("Renamed by the host", port, address);
            assert_eq!(preview(&mut e, &invite)["saved"]["name"], "My world");
            let updated = import(&mut e, &invite, "").unwrap();
            assert_eq!(updated["updated"], true);
            for (field, value) in [
                ("id", json!(id)),
                ("name", json!("My world")),
                ("description", json!("mine")),
                ("localPort", json!(30000)),
                ("stablePort", json!(30000)),
                ("port", json!(port)),
            ] {
                assert_eq!(updated[field], value, "{field}");
            }
            assert_eq!(e.app.address(&id).unwrap(), address);
        }
        assert_eq!(rows(&e.app.cfg["servers"]).len(), 1);

        // While connected, only a change that keeps the connection is accepted.
        e.connect(&id, 30000);
        let same = e.invite("World", 25570, "tcMoved");
        import(&mut e, &same, "").unwrap();
        assert_eq!(e.connection(&id)["state"], "connected");
        let before = e.app.cfg.clone();
        let error = import(&mut e, &first, "").unwrap_err();
        assert!(error.contains("Disconnect from it first"), "{error}");
        let rotated = e.invite("my WORLD ", 25570, "tcRotated");
        assert!(import(&mut e, &rotated, &id).is_err());
        assert_eq!(e.app.cfg, before);
        e.command(json!({"method":"disconnect","id":id})).unwrap();

        // A rotated invitation has a new key. Its name is only a hint.
        let seen = preview(&mut e, &rotated);
        assert_eq!(seen["saved"], Value::Null);
        assert_eq!(seen["similar"][0]["id"], json!(id));
        let other = e.invite("Another world", 25570, "tcRotated");
        assert_eq!(preview(&mut e, &other)["similar"], json!([]));
        assert!(import(&mut e, &other, &id).is_err(), "not what was offered");
        let copy = import(&mut e, &rotated, "").unwrap();
        assert_ne!(copy["id"], json!(id), "never replaced without being asked");
        e.command(json!({"method":"removeServer","id":copy["id"]}))
            .unwrap();
        e.join(&id).unwrap();
        e.no_answer(&id);
        let replaced = import(&mut e, &rotated, &id).unwrap();
        assert_eq!(replaced["id"], json!(id));
        assert_eq!(replaced["name"], "My world");
        assert_eq!(replaced["connection"]["state"], "disconnected");
        assert_eq!(e.app.address(&id).unwrap(), "tcRotated");
        assert_eq!(rows(&e.app.cfg["servers"]).len(), 1);
    }

    #[test]
    fn a_waiting_device_reaches_the_overview_and_a_notification() {
        let mut e = env();
        let region = json!({"RegionID":1,"Nodes":[{}]});
        let created = e
            .app
            .command(
                &json!({"method":"createHostedGame","game":"minecraft-java","name":"Cabin","port":1}),
                Some(&region),
            )
            .unwrap();
        assert_eq!(created["checkPort"], 1);
        let id = text(&created, "id").to_owned();
        let mut settings = e.command(json!({"method":"settings"})).unwrap();
        assert_eq!(settings["joinRequestNotifications"], true, "the default");
        assert_eq!(
            e.command(json!({"method":"overview"})).unwrap()["joinRequests"],
            0
        );
        e.command(json!({"method":"updates"})).unwrap();

        let knock = |e: &mut Env, devices: &[char]| {
            let now = chrono::Utc::now();
            let requests: Vec<_> = devices
                .iter()
                .map(|d| json!({"publicKey":format!("nodekey:{}", d.to_string().repeat(64)),"firstSeen":now,"lastSeen":now,"attempts":1}))
                .collect();
            e.script.borrow_mut().peers = json!({(&id):{"connected":{},"requests":requests}});
            e.app.hosting.poll_now();
            // The worker asks for updates even while the window is hidden.
            e.command(json!({"method":"updates"})).unwrap()
        };
        assert_eq!(knock(&mut e, &['a']).as_u64().unwrap() & 1, 1);
        assert_eq!(
            e.command(json!({"method":"overview"})).unwrap()["joinRequests"],
            1
        );
        assert_eq!(knock(&mut e, &['a']), 0, "the same device changes nothing");
        let now = Instant::now();
        assert_eq!(
            e.app.take_notification(now).unwrap(),
            "Someone wants to join “Cabin”. Open People to review."
        );
        knock(&mut e, &['b', 'c']);
        assert_eq!(e.app.take_notification(now), None);
        assert_eq!(
            e.app
                .take_notification(now + Duration::from_secs(600))
                .unwrap(),
            "3 devices want to join “Cabin”. Open People to review."
        );
        settings["joinRequestNotifications"] = json!(false);
        e.command(json!({"method":"updateSettings","settings":settings}))
            .unwrap();
        knock(&mut e, &['d']);
        assert_eq!(
            e.app.take_notification(now + Duration::from_secs(1200)),
            None
        );
    }

    #[test]
    fn a_closed_port_is_a_warning_and_never_an_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let created = json!({"id":"game","checkPort":port});
        assert_eq!(with_port_warning(created.clone()), json!({"id":"game"}));
        drop(listener);
        let warned = with_port_warning(created);
        assert_eq!(warned["id"], "game");
        assert!(text(&warned, "warning")
            .starts_with(&format!("Nothing is answering on port {port} yet.")));
        // UDP games are not asked.
        assert_eq!(
            with_port_warning(json!({"id":"game"})),
            json!({"id":"game"})
        );
    }

    /// The field names of a response, for the frontend's stand-in to match.
    fn field_names(value: &Value, path: &str, names: &mut std::collections::BTreeSet<String>) {
        match value {
            Value::Object(fields) => {
                for (name, value) in fields {
                    let path = format!("{path}.{name}");
                    // Keyed by game, so not a fixed set of names.
                    if !matches!(name.as_str(), "gameExecutables" | "gameLaunchArgs") {
                        field_names(value, &path, names);
                    }
                    names.insert(path);
                }
            }
            Value::Array(items) => {
                for item in items {
                    field_names(item, path, names);
                }
            }
            _ => {}
        }
    }

    /// The frontend compares its mock backend with this file. After changing a
    /// response, run this test once with UPDATE_BACKEND_FIELDS=1.
    #[test]
    fn responses_have_the_fields_that_the_frontend_expects() {
        let mut e = env();
        let region = json!({"RegionID":1,"Nodes":[{}]});
        let host =
            json!({"method":"createHostedGame","game":"minecraft-java","name":"Cabin","port":1});
        let game = e.app.command(&host, Some(&region)).unwrap();
        for (device, method) in [('a', "approveHostedDevice"), ('b', "")] {
            let key = format!("nodekey:{}", device.to_string().repeat(64));
            if method.is_empty() {
                let now = chrono::Utc::now();
                let request = json!({"publicKey":key,"firstSeen":now,"lastSeen":now,"attempts":1});
                e.script.borrow_mut().peers =
                    json!({(text(&game, "id")):{"connected":{},"requests":[request]}});
                e.app.hosting.poll_now();
            } else {
                e.command(
                    json!({"method":method,"id":game["id"],"publicKey":key,"label":"Friend"}),
                )
                .unwrap();
            }
        }
        let invite = e.invite("World", 25565, "tcFirst");
        e.script.borrow_mut().keys = BTreeMap::from([
            ("tcFirst".into(), "nodekey:first".into()),
            ("tcSecond".into(), "nodekey:second".into()),
        ]);
        e.command(json!({"method":"importInvite","text":invite}))
            .unwrap();
        let rotated = pure::dispatch(
            "invite.encode",
            json!({"name":"World","game":"minecraft-java","proto":"tcp","port":25565,"addr":"tcSecond","note":"hi"}),
        )
        .unwrap();
        let mut all = json!({});
        for (name, request) in [
            ("servers", json!({"method":"servers"})),
            ("overview", json!({"method":"overview"})),
            ("settings", json!({"method":"settings"})),
            ("hostedGames", json!({"method":"hostedGames"})),
            ("hostedActivity", json!({"method":"hostedActivity"})),
            (
                "previewInvite",
                json!({"method":"previewInvite","text":rotated}),
            ),
        ] {
            let mut names = std::collections::BTreeSet::new();
            field_names(&e.command(request).unwrap(), name, &mut names);
            all[name] = json!(names);
        }
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../desktop/frontend/src/test/backend-fields.json");
        let mut current = serde_json::to_string_pretty(&all).unwrap();
        current.push('\n');
        if std::env::var_os("UPDATE_BACKEND_FIELDS").is_some() {
            fs::write(&path, &current).unwrap();
        }
        let expected = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        assert_eq!(current, expected);
    }

    /// Runs `slow` on another thread and checks that the app answers meanwhile.
    fn answers_during(host: &Host, slow: impl FnOnce(&Host) + Send) {
        let script = script();
        let _bridge = fake(&script);
        std::thread::scope(|scope| {
            let running = scope.spawn(|| slow(host));
            std::thread::sleep(Duration::from_millis(200));
            let started = Instant::now();
            call_in(host, json!({"method":"settings"})).unwrap();
            assert!(started.elapsed() < Duration::from_millis(200));
            assert!(!running.is_finished(), "this test needs a slow command");
            running.join().unwrap();
        });
    }

    #[test]
    fn a_slow_disconnect_holds_up_only_the_same_server() {
        let mut e = env();
        e.mc("s1");
        e.connect("s1", 25565);
        let host = Mutex::new(Some(e.app));
        let order = std::sync::Arc::new(Mutex::new(vec![]));
        let log = order.clone();
        answers_during(&host, |host| {
            let calls = log.clone();
            let _bridge = bridge::fake::install(move |request| {
                let method = text(request, "method").to_owned();
                if method == "stop" {
                    std::thread::sleep(Duration::from_millis(1500));
                }
                if matches!(method.as_str(), "stop" | "join") {
                    calls.lock().unwrap().push(method);
                }
                Ok(json!([]))
            });
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    // Join again while the old connection is still closing.
                    std::thread::sleep(Duration::from_millis(500));
                    let script = script();
                    let _bridge = fake(&script);
                    call_in(host, json!({"method":"join","id":"s1"})).unwrap();
                    assert!(script.borrow().calls.iter().all(|c| c["method"] != "join"));
                    let state = host.lock().unwrap().as_ref().unwrap().states["s1"].clone();
                    assert_eq!(state["phase"], "connecting");
                });
                call_in(host, json!({"method":"disconnect","id":"s1"})).unwrap();
            });
        });
        assert_eq!(*order.lock().unwrap(), ["stop", "join"]);
        assert!(host.lock().unwrap().as_ref().unwrap().closing.is_empty());
    }

    #[test]
    fn cancelling_a_connection_that_waits_for_an_old_one_starts_nothing() {
        let mut e = env();
        e.mc("s1");
        e.connect("s1", 25565);
        let request = |method: &str| {
            serde_json::to_value(Request {
                method: method.into(),
                id: "s1".into(),
                ..Request::default()
            })
            .unwrap()
        };
        e.app.command(&request("disconnect"), None).unwrap();
        e.app.command(&request("join"), None).unwrap();
        e.app.command(&request("disconnect"), None).unwrap();
        e.app.settle();
        assert_eq!(e.lifecycle(), ["join:s1:1", "stop:s1:1"]);
        assert!(e.app.resources.is_empty() && e.app.waiting.is_empty());
        e.join("s1").unwrap();
        assert_eq!(e.lifecycle().last().unwrap(), "join:s1:3");
    }

    #[test]
    #[cfg(unix)]
    fn a_game_that_is_slow_to_start_does_not_hold_up_the_app() {
        let mut e = env();
        e.add("s1", "factorio", "udp", 34197);
        e.app.cfg["settings"]["gameExecutables"] = json!({"factorio":"/bin/true"});
        e.connect("s1", 34197);
        let host = Mutex::new(Some(e.app));
        answers_during(&host, |host| {
            LAUNCH_TAKES.set(Duration::from_secs(2));
            let script = script();
            let _bridge = fake(&script);
            let result = call_in(host, json!({"method":"launchGame","id":"s1"})).unwrap();
            assert_eq!(result["address"], "127.0.0.1:34197");
        });
        let app = host.into_inner().unwrap().unwrap();
        assert!(text(app.activity.last().unwrap(), "message").starts_with("Launched true"));
    }

    #[test]
    fn informational_commands() {
        let mut e = env();
        assert_eq!(
            e.command(json!({"method":"version"})).unwrap()["app"],
            "GameLink"
        );
        let identity = e.command(json!({"method":"identity"})).unwrap();
        assert_eq!(identity["publicKey"], "nodekey:devicepublickey");
        assert!(identity.get("privateKey").is_none());
        #[cfg(windows)]
        let protection = "Windows DPAPI (current user) plus user-profile file permissions";
        #[cfg(not(windows))]
        let protection = "file permissions (0600)";
        assert_eq!(identity["protection"], protection);
        let paths = e.command(json!({"method":"paths"})).unwrap();
        assert!(paths["configFile"]
            .as_str()
            .unwrap()
            .ends_with("config.json"));
        assert!(paths["logFile"].as_str().unwrap().ends_with("gamelink.log"));
        let settings = e.command(json!({"method":"settings"})).unwrap();
        assert_eq!(settings["autoReconnect"], true);
        assert_eq!(
            e.command(json!({"method":"bogus"})).unwrap_err(),
            "unknown desktop command"
        );
        // The `updates` mask is read-and-clear.
        let bits = e.command(json!({"method":"updates"})).unwrap();
        assert_ne!(bits, 0, "identity creation was logged");
        assert_eq!(e.command(json!({"method":"updates"})).unwrap(), 0);
        let overview = e.command(json!({"method":"overview"})).unwrap();
        assert_eq!(overview["status"], "idle");
        assert_eq!(overview["publicKeyShort"], "nodekey:devicepubli\u{2026}");
    }

    #[test]
    fn activity_log_limit_clear_and_redaction() {
        let mut e = env();
        for i in 0..5 {
            e.app.add_log("info", "", &format!("entry {i}"));
        }
        e.app.add_log(
            "error",
            "",
            &format!("failed with privkey:{}", "ab".repeat(16)),
        );
        let newest = e.command(json!({"method":"activity","limit":2})).unwrap();
        assert_eq!(newest.as_array().unwrap().len(), 2);
        assert_eq!(newest[1]["message"], "entry 4");
        assert!(!newest[0]["message"].as_str().unwrap().contains("abab"));
        assert!(
            e.command(json!({"method":"activity"}))
                .unwrap()
                .as_array()
                .unwrap()
                .len()
                >= 6
        );
        // The log persists across restarts.
        assert!(fs::read_to_string(e.dir.path().join("activity.json"))
            .unwrap()
            .contains("entry 4"));
        e.command(json!({"method":"clearActivity"})).unwrap();
        assert!(e
            .command(json!({"method":"activity"}))
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());
        for _ in 0..210 {
            e.app.add_log("info", "", "x");
        }
        assert_eq!(e.app.activity.len(), 200);
    }

    #[test]
    fn settings_report_whether_this_build_can_check_for_updates() {
        let mut e = env();
        let expected = json!(gamelink_core::update::can_check());
        let view = e.command(json!({"method":"settings"})).unwrap();
        assert_eq!(view["canCheckForUpdates"], expected);
        let view = e
            .command(json!({"method":"updateSettings","settings":{"checkForUpdates":true}}))
            .unwrap();
        assert_eq!(view["canCheckForUpdates"], expected);
    }

    #[test]
    fn update_settings_validates_persists_and_announces() {
        let mut e = env();
        e.command(json!({"method":"updates"})).unwrap();
        let view = e
            .command(json!({"method":"updateSettings","settings":{"demoMode":true,"autoReconnect":false,"checkForUpdates":true,"gameLaunchArgs":{"factorio":"--windowed"}}}))
            .unwrap();
        assert_eq!(view["demoMode"], true);
        assert_eq!(view["autoReconnect"], false);
        assert_eq!(view["checkForUpdates"], true);
        assert_eq!(view["gameLaunchArgs"]["factorio"], "--windowed");
        assert_eq!(e.command(json!({"method":"updates"})).unwrap(), 5);
        let saved: Value =
            serde_json::from_slice(&fs::read(e.dir.path().join("config.json")).unwrap()).unwrap();
        assert_eq!(saved["settings"]["demoMode"], true);
        assert_eq!(saved["settings"]["checkForUpdates"], true);
        assert!(e
            .command(json!({"method":"updateSettings","settings":{"gameExecutables":{"factorio":"relative"}}}))
            .is_err());
        assert!(e
            .command(json!({"method":"updateSettings","settings":{"gameLaunchArgs":{"nope":"x"}}}))
            .is_err());
    }

    #[test]
    fn add_server_validates_the_address_seals_it_and_queues_a_check() {
        let mut e = env();
        let form = json!({"name":" Friends ","description":"","game":"factorio","proto":"udp","port":34197,"localPort":0,"address":" tcAbc123 "});
        let view = e
            .command(json!({"method":"addServer","form":form}))
            .unwrap();
        assert_eq!(view["name"], "Friends");
        assert_eq!(view["gameName"], "Factorio");
        assert_eq!(view["serverKey"], "nodekey:servervalue");
        assert_eq!(view["defaultRelay"], true);
        // The full server key is enough to knock; the UI gets a fingerprint.
        assert!(!view.to_string().contains("serverfullvalue"));
        assert_eq!(
            view["serverFingerprint"],
            gamelink_core::requests::server_fingerprint("nodekey:serverfullvalue")
        );
        let id = view["id"].as_str().unwrap().to_owned();
        let asked = e.calls("validate");
        assert_eq!(asked[0]["address"], " tcAbc123 ");
        assert_eq!(asked[0]["allowLocalRelay"], false);
        let stored = e.app.server(&id).unwrap();
        assert_eq!(
            storage::unseal(stored["addr"].as_str().unwrap()).unwrap(),
            "tcAbc123"
        );
        assert!(stored.get("address").is_none());
        let on_disk = fs::read_to_string(e.dir.path().join("config.json")).unwrap();
        assert!(!on_disk.contains("tcAbc123") || cfg!(not(windows)));
        assert!(e.app.checks.contains(&id));
        assert_eq!(
            e.last_log()["message"],
            "Added server \u{201c}Friends\u{201d}"
        );
        // A rejected address stores nothing.
        let before = e.app.cfg.clone();
        e.fail(
            "validate",
            "the server address is not a valid Tailcat address",
        );
        let error = e
            .command(json!({"method":"addServer","form":{"name":"X","game":"factorio","proto":"udp","port":34197,"address":"bad"}}))
            .unwrap_err();
        assert_eq!(error, "the server address is not a valid Tailcat address");
        assert_eq!(e.app.cfg, before);
    }

    #[test]
    fn invitations_preview_without_the_address_and_import_with_the_chosen_local_port() {
        let mut e = env();
        let invite = pure::dispatch(
            "invite.encode",
            json!({"name":"Imported","game":"factorio","proto":"udp","port":34197,"addr":"tcInvite123","note":"hello"}),
        )
        .unwrap();
        let preview = e
            .command(json!({"method":"previewInvite","text":invite}))
            .unwrap();
        assert!(preview.get("addr").is_none());
        assert_eq!(preview["gameName"], "Factorio");
        assert_eq!(preview["warnings"], json!([]));
        assert!(e.app.cfg["servers"].as_array().is_none_or(Vec::is_empty));

        let view = e
            .command(json!({"method":"importInvite","text":invite,"localPort":31000}))
            .unwrap();
        assert_eq!(view["name"], "Imported");
        assert_eq!(view["description"], "hello");
        assert_eq!(view["localPort"], 31000);
        assert_eq!(
            e.last_log()["message"],
            "Imported server \u{201c}Imported\u{201d}"
        );

        assert!(e
            .command(json!({"method":"previewInvite","text":"not an invitation"}))
            .is_err());
        // Custom relays require an explicit warning.
        e.script.borrow_mut().validate =
            json!({"relayHosts":["relay.example"],"defaultRelay":false,"serverKey":"k"});
        let preview = e
            .command(json!({"method":"previewInvite","text":invite}))
            .unwrap();
        assert!(preview["warnings"][0]
            .as_str()
            .unwrap()
            .contains("relay.example"));
        // Console-bridge invitations are for Android only.
        let bridge_invite = pure::dispatch(
            "invite.encode",
            json!({"name":"B","game":"minecraft-bedrock","proto":"udp","port":19132,"addr":"tcBridge1","consoleBridge":1}),
        )
        .unwrap();
        let error = e
            .command(json!({"method":"previewInvite","text":bridge_invite}))
            .unwrap_err();
        assert!(error.contains("Android Console Bridge"), "{error}");
        assert!(e
            .command(json!({"method":"importInvite","text":bridge_invite}))
            .is_err());
    }

    #[test]
    fn servers_overview_and_diagnostics_never_expose_the_address() {
        let mut e = env();
        e.mc("s1");
        e.connect("s1", 25565);
        let servers = e.command(json!({"method":"servers"})).unwrap();
        assert_eq!(servers[0]["connection"]["state"], "connected");
        assert_eq!(servers[0]["hasExecutable"], false);
        assert_eq!(servers[0]["defaultPort"], 25565);
        assert!(!servers.to_string().contains("synthetic-address"));
        let overview = e.command(json!({"method":"overview"})).unwrap();
        assert_eq!(
            (overview["servers"].as_i64(), overview["connected"].as_i64()),
            (Some(1), Some(1))
        );
        assert_eq!(overview["status"], "connected");
        let report = e
            .command(json!({"method":"diagnostics","id":"s1"}))
            .unwrap();
        let report = report.as_str().unwrap();
        assert!(report.starts_with(concat!(
            "GameLink ",
            env!("CARGO_PKG_VERSION"),
            " diagnostics\nServer: Server s1 (Minecraft: Java Edition)"
        )));
        assert!(report.contains("Local address: 127.0.0.1:25565"));
        assert!(report.contains("Path: direct"));
        assert!(report.contains("latency 3.0 ms"));
        assert!(report.contains("This device: nodekey:devicepublickey"));
        assert!(report.ends_with("No secrets are included in this report.\n"));
        assert!(!report.contains("synthetic-address"));
        assert_eq!(
            e.command(json!({"method":"diagnostics","id":"nope"}))
                .unwrap_err(),
            "server not found"
        );
    }

    #[test]
    fn view_marks_servers_with_a_configured_executable() {
        let mut e = env();
        e.mc("s1");
        let mut settings = e.app.cfg["settings"].clone();
        settings["gameExecutables"] = json!({"minecraft-java":"/bin/true"});
        e.app.mutate("settings", "", settings).unwrap();
        let servers = e.command(json!({"method":"servers"})).unwrap();
        assert_eq!(servers[0]["hasExecutable"], true);
    }

    #[test]
    fn launch_requires_a_connection_and_reports_unstartable_programs() {
        let mut e = env();
        e.add("s1", "factorio", "udp", 34197);
        assert_eq!(
            e.command(json!({"method":"launchGame","id":"s1"}))
                .unwrap_err(),
            "join the server first"
        );
        assert_eq!(
            e.command(json!({"method":"launchGame","id":"nope"}))
                .unwrap_err(),
            "server not found"
        );
        e.connect("s1", 34197);
        // Connected but nothing configured for this game.
        let error = e
            .command(json!({"method":"launchGame","id":"s1"}))
            .unwrap_err();
        assert!(error.starts_with("no executable is configured"), "{error}");
    }

    #[test]
    #[cfg(unix)]
    fn launch_runs_the_configured_program_with_the_expanded_local_address() {
        use std::os::unix::fs::PermissionsExt;
        let mut e = env();
        e.add("s1", "factorio", "udp", 34197);
        let exe = e.dir.path().join("factorio");
        fs::write(
            &exe,
            "#!/bin/sh\necho \"$@\" > \"$(dirname \"$0\")/args.txt\"\n",
        )
        .unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let mut settings = e.app.cfg["settings"].clone();
        settings["gameExecutables"] = json!({"factorio":exe});
        e.app.mutate("settings", "", settings).unwrap();
        e.connect("s1", 34197);
        let result = e.command(json!({"method":"launchGame","id":"s1"})).unwrap();
        assert_eq!(
            result,
            json!({"address":"127.0.0.1:34197","autoConnect":true})
        );
        assert_eq!(
            e.last_log()["message"],
            "Launched factorio and asked it to join 127.0.0.1:34197"
        );
        let out = e.dir.path().join("args.txt");
        for _ in 0..200 {
            if let Ok(text) = fs::read_to_string(&out) {
                if text.ends_with('\n') {
                    assert_eq!(text.trim(), "--mp-connect 127.0.0.1:34197");
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the game was not started with its connect arguments");
    }

    #[test]
    #[cfg(unix)]
    fn launch_failures_are_wrapped_for_the_user() {
        let mut e = env();
        e.add("s1", "factorio", "udp", 34197);
        // Exists, but is not executable.
        let exe = e.dir.path().join("not-executable");
        fs::write(&exe, "text").unwrap();
        let mut settings = e.app.cfg["settings"].clone();
        settings["gameExecutables"] = json!({"factorio":exe});
        e.app.mutate("settings", "", settings).unwrap();
        e.connect("s1", 34197);
        assert_eq!(
            e.command(json!({"method":"launchGame","id":"s1"}))
                .unwrap_err(),
            "could not start the game: could not open the configured program"
        );
    }

    // TestCheckAwaitsRetiringTunnelAfterDisconnect: the stop effect runs to
    // completion inside the same serialized command, so a probe can never overlap
    // the tunnel it follows.
    #[test]
    fn check_after_disconnect_starts_only_after_the_tunnel_was_stopped() {
        let mut e = env();
        e.mc("s1");
        e.connect("s1", 25565);
        e.command(json!({"method":"disconnect","id":"s1"})).unwrap();
        e.check("s1").unwrap();
        assert_eq!(e.lifecycle(), ["join:s1:1", "stop:s1:1", "check:s1:2"]);
        assert_eq!(e.app.resources["s1"], 2);
    }

    #[test]
    fn request_helpers() {
        assert_eq!(rows(&json!(null)).len(), 0);
        assert_eq!(text(&json!({"a":1}), "a"), "");
        assert_eq!(info(&json!("nope")), Value::Null);
        assert_eq!(demo_info("demo-factorio")["type"], "factorio");
        assert_eq!(demo_info("other"), Value::Null);
        assert_eq!(
            App::generation(&json!({"effects":[{"type":"a","generation":3}]}), "a"),
            Some(3)
        );
        assert_eq!(App::generation(&json!({}), "a"), None);
        assert!(now().ends_with('Z'));
    }

    #[test]
    fn request_struct_preserves_hosted_join_request_ids() {
        for method in ["approveHostedRequest", "dismissHostedRequest"] {
            let request: Request = serde_json::from_value(
                json!({"method":method,"id":"selected-game","requestId":42}),
            )
            .unwrap();
            let forwarded = serde_json::to_value(request).unwrap();
            assert_eq!(forwarded["id"], "selected-game");
            assert_eq!(forwarded["requestId"], 42);
        }
    }

    #[test]
    fn request_structs_reject_unknown_shapes_but_default_missing_fields() {
        let r: Request = serde_json::from_value(json!({"method":"join","id":"x"})).unwrap();
        assert_eq!(r.id, "x");
        assert_eq!(r.limit, 0);
        assert!(serde_json::from_value::<Request>(json!({"method":5})).is_err());
        let s: SettingsInput = serde_json::from_value(json!({"demoMode":true})).unwrap();
        assert!(s.demo_mode && !s.auto_reconnect);
    }
}
