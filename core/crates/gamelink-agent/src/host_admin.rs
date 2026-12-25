//! Opt-in administration inside the existing node agent. Panel requests are
//! exclusively user-triggered; the socket sleeps in accept between requests.
use crate::{
    bridge, config, invitations, json, now, pterodactyl, pure, redact, requests, rows, s,
    self_update, Cli, Result, VERSION,
};
use gamelink_core::{
    history::{self, History},
    requests::{server_fingerprint, Scope},
    update::valid_release_version,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub(crate) fn private_file(path: &Path, max: usize) -> Result<Vec<u8>> {
    let file = fs::File::open(path).map_err(|e| {
        format!("could not open private host configuration or credential file: {e}")
    })?;
    let meta = file
        .metadata()
        .map_err(|_| "could not inspect private host file")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(
                "host configuration and credential files require owner-only permissions (0600)"
                    .into(),
            );
        }
    }
    if !meta.is_file() || meta.len() > max as u64 {
        return Err("invalid or oversized private host file".into());
    }
    let mut data = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| "could not read private host file")?;
    if data.len() > max {
        return Err("oversized private host file".into());
    }
    Ok(data)
}
pub(crate) fn load(path: &Path) -> Result<(Value, String)> {
    let settings = private_file(path, 65536).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut cfg: Value =
        serde_json::from_slice(&settings).map_err(|_| "invalid host configuration JSON")?;
    let token_file = |name: &str| -> Result<String> {
        if name.is_empty() {
            return Err("missing host credential file".into());
        }
        let file = Path::new(name);
        let resolved = if file.is_absolute() {
            file.to_owned()
        } else {
            path.parent().unwrap_or(Path::new(".")).join(file)
        };
        let token = String::from_utf8(private_file(&resolved, 8192)?)
            .map_err(|_| "invalid host credential file")?;
        let token = token.trim();
        if token.is_empty() || token.chars().any(char::is_whitespace) {
            return Err("invalid host credential file".into());
        }
        Ok(token.to_owned())
    };
    // Name the setting to fix, never the contents of a file.
    let read_token = |cfg: &Value, setting: &str| {
        token_file(s(cfg, setting)).map_err(|e| format!("{setting}: {e}"))
    };
    let admin = read_token(&cfg, "adminTokenFile")?;
    if admin.len() < 32 {
        return Err("host admin token must have at least 32 characters".into());
    }
    cfg["applicationToken"] = json!(read_token(&cfg, "applicationTokenFile")?);
    cfg["clientToken"] = if s(&cfg, "clientTokenFile").is_empty() {
        json!("")
    } else {
        json!(read_token(&cfg, "clientTokenFile")?)
    };
    if admin == s(&cfg, "applicationToken") || admin == s(&cfg, "clientToken") {
        return Err("host admin token must differ from Panel credentials".into());
    }
    Ok((cfg, admin))
}

pub fn refresh(dir: &Path, path: &Path, adopt_origin: bool) -> Result<Value> {
    let (settings, _) = load(path)?;
    let cfg = config::dispatch("config.agent_load", json!({"path":dir.join("agent.json")}))?;
    let mut region = Value::Null;
    for game in rows(&cfg["games"]) {
        if let Ok(keys) = config::dispatch(
            "config.keys_load",
            json!({"id":game["id"],"path":dir.join("keys").join(format!("{}.json",s(game,"id")))}),
        ) {
            if keys["missing"] != true {
                region = keys["keys"]["region"].clone();
                break;
            }
        }
    }
    if region.is_null() {
        region = bridge::call(
            json!({"method":"resolve","regionID":settings["relayRegion"].as_i64().unwrap_or(0)}),
        )
        .map_err(|_| "could not resolve relay region for registration")?;
    }
    pterodactyl::refresh(
        dir,
        &settings,
        &bridge::call,
        &|| bridge::call(json!({"method":"generate"})),
        &region,
        adopt_origin,
    )
}

pub struct Admin {
    stop: Arc<AtomicBool>,
    address: SocketAddr,
    worker: Option<JoinHandle<()>>,
}
impl Drop for Admin {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub fn listen_address(address: &str) -> Result<SocketAddr> {
    let address: SocketAddr = address
        .parse()
        .map_err(|_| "host administration requires a literal loopback address")?;
    if !address.ip().is_loopback() {
        return Err("host administration must bind to loopback; use an authenticated local forwarding session for remote access".into());
    }
    Ok(address)
}
pub fn start(dir: &Path, path: &Path, address: SocketAddr) -> Result<Admin> {
    let (_, token) = load(path)?;
    let listener = TcpListener::bind(address)
        .map_err(|e| format!("could not listen on {address} (--host-listen): {e}"))?;
    let address = listener
        .local_addr()
        .map_err(|_| "could not inspect host listener")?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let dir = dir.to_owned();
    let path = path.to_owned();
    let worker = std::thread::spawn(move || {
        let mut state = Host {
            dir,
            path,
            token,
            checked_at: String::new(),
            statuses: json!([]),
        };
        for connection in listener.incoming() {
            if stopping.load(Ordering::Acquire) {
                break;
            }
            if let Ok(mut stream) = connection {
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let request = read_request(Timed {
                    stream: &stream,
                    deadline: Instant::now() + REQUEST_TIME,
                });
                let response = request.and_then(|request| state.handle(request));
                let (code, value) =
                    response.unwrap_or_else(|(code, message)| (code, json!({"error":message})));
                let _ = respond(&mut stream, code, &value);
            }
        }
    });
    Ok(Admin {
        stop,
        address,
        worker: Some(worker),
    })
}
struct Host {
    dir: PathBuf,
    path: PathBuf,
    token: String,
    checked_at: String,
    statuses: Value,
}
type ApiResult<T> = std::result::Result<T, (u16, String)>;
struct Request {
    method: String,
    path: String,
    authorization: String,
    origin: bool,
    body: Vec<u8>,
}
/// Limits a whole request, so a client that trickles bytes cannot hold the
/// single worker, and with it the agent's shutdown.
const REQUEST_TIME: Duration = Duration::from_secs(5);
struct Timed<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
}
impl Read for Timed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}
fn read_request(stream: impl Read) -> ApiResult<Request> {
    let invalid = || (400, "Invalid host request".to_owned());
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    (&mut reader)
        .take(8193)
        .read_until(b'\n', &mut line)
        .map_err(|_| invalid())?;
    let first = String::from_utf8(line.clone()).map_err(|_| invalid())?;
    let parts: Vec<_> = first.split_whitespace().collect();
    if parts.len() != 3 || parts[2] != "HTTP/1.1" {
        return Err(invalid());
    }
    let mut request = Request {
        method: parts[0].into(),
        path: parts[1].into(),
        authorization: String::new(),
        origin: false,
        body: vec![],
    };
    let mut total = line.len();
    let mut length = None;
    loop {
        line.clear();
        (&mut reader)
            .take(8193)
            .read_until(b'\n', &mut line)
            .map_err(|_| invalid())?;
        total += line.len();
        if total > 8192 || line.is_empty() {
            return Err(invalid());
        }
        if line == b"\r\n" {
            break;
        }
        let header = std::str::from_utf8(&line).map_err(|_| invalid())?;
        let (name, value) = header.split_once(':').ok_or_else(invalid)?;
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "authorization" => {
                if !request.authorization.is_empty() {
                    return Err(invalid());
                }
                request.authorization = value.into();
            }
            "origin" => request.origin = true,
            "content-length" => {
                if length.is_some() {
                    return Err(invalid());
                }
                length = Some(value.parse::<usize>().map_err(|_| invalid())?);
            }
            "transfer-encoding" => return Err(invalid()),
            _ => {}
        }
    }
    let length = length.unwrap_or(0);
    if length > 4096 {
        return Err((413, "Host request too large".into()));
    }
    request.body.resize(length, 0);
    reader
        .read_exact(&mut request.body)
        .map_err(|_| invalid())?;
    Ok(request)
}
fn equal_secret(left: &str, right: &str) -> bool {
    let mut difference = left.len() ^ right.len();
    for (index, byte) in right.bytes().enumerate() {
        difference |= usize::from(byte ^ left.as_bytes().get(index).copied().unwrap_or(0));
    }
    difference == 0
}
fn managed(game: &Value) -> bool {
    !s(game, "origin").is_empty()
}

// The full server key is enough to knock, so only its fingerprint leaves.
fn game_fingerprint(keys: &Value) -> Result<String> {
    let key = bridge::call(json!({"method":"server_public_key","keys":keys}))?;
    let key = pure::dispatch("identity.public_key", json!({"text":key}))?;
    Ok(server_fingerprint(
        key.as_str().ok_or("invalid server key")?,
    ))
}

pub const LEFT_BEHIND: &str =
    "Still shared, but registered from another Panel URL or node ID, so this Refresh did not check them";
const UNKNOWN_GAME: &str = "unknown or disabled managed game";
const CHANGED_GAME: &str = "the selected game identity has changed";
const NOT_PENDING: &str = "request is no longer pending for that device and game";
const NOT_APPROVED: &str = "that device is not approved for this game";

/// Devices named in one status answer. The desktop reads at most 1 MiB, so a
/// node with more than this shows counts and is managed from the command line.
const MAX_LISTED_DEVICES: usize = 1024;
const MAX_ACTIVITY: usize = 100;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRequest {
    #[serde(default, deserialize_with = "read_version")]
    version: Option<String>,
}

fn read_version<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(decoder).map(Some)
}

pub(super) fn request_update(
    body: &[u8],
    queue: impl FnOnce(Option<String>) -> std::result::Result<String, self_update::QueueError>,
) -> ApiResult<(u16, Value)> {
    let request = if body.is_empty() {
        UpdateRequest::default()
    } else {
        if body
            .iter()
            .copied()
            .find(|byte| !byte.is_ascii_whitespace())
            != Some(b'{')
        {
            return Err((400, "Invalid agent update request".into()));
        }
        serde_json::from_slice::<UpdateRequest>(body)
            .map_err(|_| (400, "Invalid agent update request".into()))?
    };
    if request
        .version
        .as_deref()
        .is_some_and(|version| !valid_release_version(version))
    {
        return Err((400, "Invalid agent release version".into()));
    }
    let attempt_id = queue(request.version).map_err(|error| match error {
        self_update::QueueError::Busy => {
            (409, "An agent update is already staged or running".into())
        }
        self_update::QueueError::Cooldown => (
            429,
            "Agent updates are limited to one attempt every five minutes".into(),
        ),
        self_update::QueueError::Unavailable => (
            503,
            "Agent updates are unavailable on this installation".into(),
        ),
    })?;
    Ok((202, json!({"accepted":true,"attemptId":attempt_id})))
}

impl Host {
    fn handle(&mut self, request: Request) -> ApiResult<(u16, Value)> {
        if request.origin
            || !equal_secret(&request.authorization, &format!("Bearer {}", self.token))
        {
            return Err((401, "Host authentication failed".into()));
        }
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/v1/host/status") => {}
            ("GET", "/v2/host/activity") => {
                return self
                    .activity()
                    .map(|value| (200, value))
                    .map_err(|_| (500, "Could not read the activity history".into()))
            }
            ("POST", "/v2/host/update") => {
                return request_update(&request.body, self_update::queue)
            }
            ("POST", "/v1/host/refresh") => {
                let result = refresh(&self.dir, &self.path, false)
                    .map_err(|error| (502, self.refresh_error(&error)))?;
                self.refreshed(&result);
            }
            (
                "POST",
                "/v2/host/import"
                | "/v2/host/invitation"
                | "/v2/host/invitation/replace"
                | "/v2/host/devices/revoke"
                | "/v2/host/devices/rename"
                | "/v2/host/requests/approve"
                | "/v2/host/requests/dismiss",
            ) => {
                let body: Value = serde_json::from_slice(&request.body)
                    .map_err(|_| (400, "Invalid game request".into()))?;
                let result = match request.path.as_str() {
                    "/v2/host/import" => self.import(&body),
                    "/v2/host/invitation" => self.invitation(&body),
                    "/v2/host/invitation/replace" => self.replace_invitation(&body),
                    "/v2/host/devices/revoke" => self.change_device(&body, "revoke"),
                    "/v2/host/devices/rename" => self.change_device(&body, "rename"),
                    "/v2/host/requests/approve" => self.resolve_request(&body, true),
                    _ => self.resolve_request(&body, false),
                };
                // Only fixed selection errors are specific; others stay generic.
                return result.map(|value| (200, value)).map_err(|error| {
                    let message = if [UNKNOWN_GAME, CHANGED_GAME, NOT_PENDING, NOT_APPROVED]
                        .contains(&error.as_str())
                    {
                        error
                    } else {
                        "Could not complete the action for the selected enabled game".into()
                    };
                    (400, message)
                });
            }
            (
                _,
                "/v1/host/status"
                | "/v1/host/refresh"
                | "/v2/host/import"
                | "/v2/host/update"
                | "/v2/host/activity"
                | "/v2/host/invitation"
                | "/v2/host/invitation/replace"
                | "/v2/host/devices/revoke"
                | "/v2/host/devices/rename"
                | "/v2/host/requests/approve"
                | "/v2/host/requests/dismiss",
            ) => return Err((405, "Unsupported host request method".into())),
            _ => return Err((404, "Unknown host operation".into())),
        }
        self.snapshot()
            .map(|value| (200, value))
            .map_err(|_| (500, "Could not read host registrations".into()))
    }
    fn refreshed(&mut self, result: &Value) {
        self.statuses = result["statuses"].clone();
        self.checked_at = now();
        let left = rows(&result["leftBehind"]);
        if left.is_empty() {
            return;
        }
        crate::log(&format!("{LEFT_BEHIND}: {}", json!(left)));
        // The Host screen shows this next to the game.
        if let Some(statuses) = self.statuses.as_array_mut() {
            statuses.extend(left.iter().map(|id| {
                json!({"gameId":id,"state":"unknown",
                    "detail":"Registered from another Panel URL or node ID; not checked by Refresh"})
            }));
        }
    }
    // The causes are already free of URLs and credentials; redact them anyway,
    // because this text reaches the journal and the desktop.
    fn refresh_error(&self, error: &str) -> String {
        let cause = redact(error, &[&self.token]);
        crate::log(&format!("Refresh failed: {cause}"));
        let cause: String = cause.chars().take(500).collect();
        format!("Refresh failed: {cause}. Previous registrations were kept.")
    }
    fn cli(&self) -> Cli {
        Cli {
            dir: self.dir.clone(),
        }
    }

    fn snapshot(&self) -> Result<Value> {
        let cfg = self.cli().load()?;
        let games = || rows(&cfg["games"]).iter().filter(|game| managed(game));
        let scopes = requests::scopes(&self.dir, games());
        let pending = requests::load(&self.dir)
            .map(|store| store.list(&scopes, chrono::Utc::now()))
            .unwrap_or_default();
        // Without a readable history only the times are missing.
        let history = self.history().unwrap_or_default();
        let time = chrono::Utc::now();
        let list_devices = games()
            .map(|game| rows(&game["devices"]).len())
            .sum::<usize>()
            <= MAX_LISTED_DEVICES;
        let games: Vec<_> = games().map(|game| {
            let id = s(game, "id");
            let status = rows(&self.statuses).iter().find(|v| v["gameId"] == game["id"]);
            let (state, detail) = if game["disabled"] == true {
                ("disabled", "Suspended, removed, or no longer mapped at the last refresh")
            } else if let Some(status) = status {
                (s(status, "state"), s(status, "detail"))
            } else {
                ("unknown", "Click Refresh to check the Panel")
            };
            let keys = invitations::load_keys(&self.dir, id);
            let expires_at = keys.as_ref().map_or(Value::Null, |keys| keys["expiresAt"].clone());
            let key = keys.and_then(|keys| game_fingerprint(&keys)).map_or(Value::Null, Value::from);
            let devices = list_devices.then(|| rows(&game["devices"]).iter().map(|device| {
                let key = s(device, "publicKey");
                json!({"publicKey":key,"label":s(device, "label"),"lastConnected":history.last_connected(id, key, time)})
            }).collect::<Vec<_>>());
            let pending: Vec<_> = pending.iter().filter(|request| request["game"] == id)
                .map(|request| json!({"id":request["id"],"publicKey":request["publicKey"],"lastSeen":request["lastSeen"]}))
                .collect();
            json!({
                "id":id,"name":game["name"],"type":game["type"],"proto":game["protocol"],"port":game["tunnelPort"],
                "disabled":game["disabled"]==true,"approvedDevices":rows(&game["devices"]).len(),
                // Says that this agent has the routes below, even for a node
                // with too many devices to list.
                "manageable":true,"devices":devices,"expiresAt":expires_at,
                "state":state,"detail":detail,"serverFingerprint":key,
                "canCopyInvitation":scopes.contains_key(id) && !key.is_null(),"pending":pending
            })
        }).collect();
        Ok(json!({
            "games":games,"refreshedAt":self.checked_at,
            "agentVersion":VERSION,"installMethod":self_update::install_method(),"update":self_update::status()
        }))
    }

    fn history(&self) -> Result<History> {
        History::load(&self.dir.join(history::FILE))
    }

    /// What happened to the games this API manages, newest first.
    fn activity(&self) -> Result<Value> {
        let cfg = self.cli().load()?;
        let ids: Vec<_> = rows(&cfg["games"])
            .iter()
            .filter(|game| managed(game))
            .map(|game| s(game, "id"))
            .collect();
        let history = self.history()?;
        Ok(json!({"activity":history.newest(MAX_ACTIVITY, |id| ids.contains(&id))}))
    }

    fn managed_game(&self, body: &Value) -> Result<Value> {
        rows(&self.cli().load()?["games"])
            .iter()
            .find(|game| game["id"] == body["gameId"] && managed(game))
            .cloned()
            .ok_or_else(|| UNKNOWN_GAME.into())
    }

    fn enabled_game(&self, body: &Value) -> Result<(Value, Value)> {
        let game = self.managed_game(body)?;
        if game["disabled"] == true {
            return Err(UNKNOWN_GAME.into());
        }
        let keys = invitations::load_keys(&self.dir, s(&game, "id"))?;
        Ok((game, keys))
    }

    fn selected_game(&self, body: &Value) -> Result<(Value, Value)> {
        let (game, keys) = self.enabled_game(body)?;
        pure::check_invite_expiry(&keys["expiresAt"])?;
        Ok((game, keys))
    }

    /// Unlike a grant, this also works on a disabled or expired game: taking
    /// access away must not depend on whether the game can be played right now.
    fn change_device(&self, body: &Value, action: &str) -> Result<Value> {
        let game = self.managed_game(body)?;
        // The fingerprint shows that the owner chose this game on this node.
        Self::check_selection(&invitations::load_keys(&self.dir, s(&game, "id"))?, body)?;
        if !rows(&game["devices"])
            .iter()
            .any(|device| device["publicKey"] == body["publicKey"])
        {
            return Err(NOT_APPROVED.into());
        }
        if action == "rename" && !body["label"].is_string() {
            return Err("missing device name".into()); // an empty one removes it
        }
        self.cli().mutate(
            action,
            json!({"id":game["id"],"publicKey":body["publicKey"],"label":body["label"]}),
        )?;
        Ok(json!({}))
    }

    /// Works after expiry too, because that is when a new one is needed most.
    fn replace_invitation(&self, body: &Value) -> Result<Value> {
        let (game, keys) = self.enabled_game(body)?;
        Self::check_selection(&keys, body)?;
        let expires_at = pure::invite_expiry(&body["expiresInHours"])?;
        let new = invitations::replacement(&keys, expires_at)?;
        // Fail before anything changed if the new identity cannot be shared.
        invitations::encode(&game, &new, s(&game, "name"), "", false)?;
        self.cli().mutate(
            "invite",
            json!({"id":game["id"],"expectedGame":game,"expectedKeys":keys,"keys":new}),
        )?;
        Ok(json!({}))
    }

    fn check_selection(keys: &Value, body: &Value) -> Result<()> {
        if body["serverFingerprint"] != game_fingerprint(keys)? {
            return Err(CHANGED_GAME.into());
        }
        Ok(())
    }

    fn import(&self, body: &Value) -> Result<Value> {
        let (game, keys) = self.selected_game(body)?;
        Self::check_selection(&keys, body)?;
        let invitation = invitations::encode(&game, &keys, s(&game, "name"), "", false)?;
        self.cli().approve_device(
            s(&game, "id"),
            s(body, "publicKey"),
            "Host admin device",
            &keys,
        )?;
        Ok(json!({"invitation":invitation}))
    }

    fn invitation(&self, body: &Value) -> Result<Value> {
        let (game, keys) = self.selected_game(body)?;
        Self::check_selection(&keys, body)?;
        let invitation = invitations::encode(&game, &keys, s(&game, "name"), "", false)?;
        self.cli().mutate(
            "invite",
            json!({"id":game["id"],"expectedGame":game,"expectedKeys":keys,"keys":keys}),
        )?;
        Ok(json!({"invitation":invitation}))
    }

    fn resolve_request(&self, body: &Value, approve: bool) -> Result<Value> {
        let _lock = requests::lock(&self.dir)?;
        let (game, keys) = self.selected_game(body)?;
        Self::check_selection(&keys, body)?;
        let id = s(&game, "id");
        let scope = Scope::new(&game, keys);
        let scopes = [(id.to_owned(), scope)].into_iter().collect();
        let now = chrono::Utc::now();
        let mut store = requests::load(&self.dir)?;
        let request = store
            .list(&scopes, now)
            .into_iter()
            .find(|request| {
                request["id"] == body["requestId"] && request["publicKey"] == body["publicKey"]
            })
            .ok_or(NOT_PENDING)?;
        let request_id = request["id"].as_u64().ok_or("invalid request ID")?;
        if !approve {
            store.dismiss(id, request_id, now);
            requests::save(&store, &self.dir)?;
            return Ok(json!({}));
        }
        self.cli().approve_device(
            id,
            s(&request, "publicKey"),
            s(body, "label"),
            &scopes[id].keys,
        )?;
        store.remove(id, request_id);
        if requests::save(&store, &self.dir).is_err() {
            crate::log("The approval was saved, but the request store could not be updated.");
        }
        Ok(json!({}))
    }
}

fn respond(stream: &mut TcpStream, code: u16, value: &Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    write!(stream,"HTTP/1.1 {code} Result\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",bytes.len())?;
    stream.write_all(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamelink_core::storage;
    #[test]
    fn cached_status_and_auth_never_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.json");
        config::dispatch("config.agent_mutate", json!({"path":path,"action":"init"})).unwrap();
        let mut host = Host {
            dir: dir.path().to_owned(),
            path: dir.path().join("missing-host.json"),
            token: "test-token".repeat(8),
            checked_at: String::new(),
            statuses: json!([]),
        };
        let request = |method: &str, path: &str, token: &str| Request {
            method: method.into(),
            path: path.into(),
            authorization: format!("Bearer {token}"),
            origin: false,
            body: vec![],
        };
        assert_eq!(
            host.handle(request("POST", "/v1/host/refresh", "wrong"))
                .unwrap_err()
                .0,
            401
        );
        assert_eq!(
            host.handle(request("GET", "/v1/host/refresh", &host.token.clone()))
                .unwrap_err()
                .0,
            405
        );
        let (_, value) = host
            .handle(request("GET", "/v1/host/status", &host.token.clone()))
            .unwrap();
        assert_eq!(value["games"], json!([]));
        assert_eq!(value["refreshedAt"], "");
        assert_eq!(value["agentVersion"], VERSION);
        assert!(value["update"]["state"].is_string());
        let token = host.token.clone();
        let error = host
            .handle(request("POST", "/v1/host/refresh", &token))
            .unwrap_err();
        assert_eq!(error.0, 502);
        assert!(error.1.starts_with("Refresh failed: "), "{}", error.1);
        assert!(
            error.1.contains("missing-host.json: could not open"),
            "{}",
            error.1
        );
        assert!(!error.1.contains(&token));
        let echoed = host.refresh_error(&format!("bad token {token}"));
        assert!(!echoed.contains(&token), "{echoed}");
        assert_eq!(host.checked_at, "");
    }
    const KEY_A: &str = "nodekey:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const KEY_B: &str = "nodekey:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    /// Two managed games and one added by hand, with a scripted bridge.
    fn managed_host() -> (tempfile::TempDir, Host, bridge::fake::Installed) {
        let fake = bridge::fake::install(|request| match s(request, "method") {
            // Stands in for deriving the public key, so that a new private key
            // has a new fingerprint.
            "server_public_key" => {
                let hash = gamelink_core::requests::identity(&request["keys"]);
                Ok(json!(format!("nodekey:{hash}")))
            }
            "generate" => Ok(json!({"privateKey":"privkey:new","presharedKey":"new"})),
            "address" => Ok(json!("tcAddress")),
            method => Err(format!("unexpected {method}")),
        });
        let dir = tempfile::tempdir().unwrap();
        let device = |key: &str, label: &str| json!({"publicKey":key,"label":label,"approvedAt":"2026-01-01T00:00:00Z"});
        let game = |id: &str, origin: &str| {
            json!({"id":id,"name":format!("{id} name"),"type":"minecraft-java","protocol":"tcp",
                "tunnelPort":25565,"dest":"127.0.0.1:25565","origin":origin,
                "devices":[device(KEY_A, "Sam"), device(KEY_B, "Kim")]})
        };
        let games = [game("one", "panel"), game("two", "panel"), game("mine", "")];
        let config = json!({"version":1,"games":games});
        storage::write_atomic(
            &dir.path().join("agent.json"),
            config.to_string().as_bytes(),
        )
        .unwrap();
        for game in &games {
            write_game_keys(dir.path(), s(game, "id"), Value::Null);
        }
        let host = Host {
            dir: dir.path().to_owned(),
            path: dir.path().join("host.json"),
            token: "test-token".repeat(8),
            checked_at: String::new(),
            statuses: json!([]),
        };
        (dir, host, fake)
    }

    fn write_game_keys(dir: &Path, id: &str, expires_at: Value) {
        let region = json!({"RegionID":900,"RegionCode":"custom","RegionName":"Custom",
            "Nodes":[{"Name":"900a","RegionID":900,"HostName":"derp.example.com"}]});
        let keys = json!({"privateKey":format!("privkey:{id}"),"presharedKey":"psk","region":region,
            "created":"2026-01-01T00:00:00Z","expiresAt":expires_at});
        let path = dir.join("keys").join(format!("{id}.json"));
        storage::write_atomic(&path, keys.to_string().as_bytes()).unwrap();
    }

    fn ask(host: &mut Host, method: &str, path: &str, body: Value) -> ApiResult<Value> {
        let request = Request {
            method: method.into(),
            path: path.into(),
            authorization: format!("Bearer {}", host.token),
            origin: false,
            body: body.to_string().into_bytes(),
        };
        host.handle(request).map(|(code, value)| {
            assert_eq!(code, 200);
            value
        })
    }

    fn status(host: &mut Host, id: &str) -> Value {
        let snapshot = ask(host, "GET", "/v1/host/status", Value::Null).unwrap();
        let game = rows(&snapshot["games"]).iter().find(|g| g["id"] == id);
        game.cloned().unwrap_or_default()
    }

    #[test]
    fn devices_are_listed_renamed_and_removed_on_the_chosen_game_only() {
        let (dir, mut host, _fake) = managed_host();
        let game = status(&mut host, "one");
        assert_eq!(game["approvedDevices"], 2);
        assert_eq!(
            game["devices"][0],
            json!({"publicKey":KEY_A,"label":"Sam","lastConnected":null})
        );
        let print = &game["serverFingerprint"];
        let body =
            json!({"gameId":"one","serverFingerprint":print,"publicKey":KEY_A,"label":"Sam's PC"});
        ask(&mut host, "POST", "/v2/host/devices/rename", body.clone()).unwrap();
        assert_eq!(status(&mut host, "one")["devices"][0]["label"], "Sam's PC");
        ask(&mut host, "POST", "/v2/host/devices/revoke", body.clone()).unwrap();
        let left = status(&mut host, "one")["devices"].clone();
        assert_eq!(rows(&left).len(), 1);
        assert_eq!(left[0]["publicKey"], KEY_B);
        assert_eq!(status(&mut host, "two")["approvedDevices"], 2);

        let unnamed = json!({"gameId":"one","serverFingerprint":print,"publicKey":KEY_B});
        let error = ask(&mut host, "POST", "/v2/host/devices/rename", unnamed).unwrap_err();
        assert_eq!(error.0, 400);
        assert_eq!(status(&mut host, "one")["devices"][0]["label"], "Kim");

        for path in ["/v2/host/devices/rename", "/v2/host/devices/revoke"] {
            let error = ask(&mut host, "POST", path, body.clone()).unwrap_err();
            assert_eq!(error, (400, NOT_APPROVED.into()));
            // Chosen from a list that is out of date or belongs to another node.
            let mut stale = body.clone();
            stale["publicKey"] = json!(KEY_B);
            stale["serverFingerprint"] = json!("0".repeat(64));
            let error = ask(&mut host, "POST", path, stale.clone()).unwrap_err();
            assert_eq!(error, (400, CHANGED_GAME.into()));
            // Games that Refresh did not register stay out of reach.
            stale["gameId"] = json!("mine");
            let error = ask(&mut host, "POST", path, stale).unwrap_err();
            assert_eq!(error, (400, UNKNOWN_GAME.into()));
            assert_eq!(ask(&mut host, "GET", path, Value::Null).unwrap_err().0, 405);
        }
        let cfg = host.cli().load().unwrap();
        assert_eq!(rows(&cfg["games"][2]["devices"]).len(), 2);
        drop(dir);
    }

    #[test]
    fn access_can_be_removed_from_a_disabled_or_expired_game() {
        let (dir, mut host, _fake) = managed_host();
        write_game_keys(dir.path(), "one", json!("2026-01-02T00:00:00Z"));
        host.cli()
            .mutate(
                "set_disabled",
                json!({"id":"one","value":{"disabled":true}}),
            )
            .unwrap();
        let game = status(&mut host, "one");
        assert_eq!(game["expiresAt"], "2026-01-02T00:00:00Z");
        let body =
            json!({"gameId":"one","serverFingerprint":game["serverFingerprint"],"publicKey":KEY_A});
        ask(&mut host, "POST", "/v2/host/devices/revoke", body).unwrap();
        assert_eq!(status(&mut host, "one")["approvedDevices"], 1);
    }

    #[test]
    fn replacing_an_invitation_keeps_approvals_and_ends_the_old_identity() {
        let (dir, mut host, _fake) = managed_host();
        write_game_keys(dir.path(), "one", json!("2026-01-02T00:00:00Z"));
        let game = status(&mut host, "one");
        let path = "/v2/host/invitation/replace";
        let mut body = json!({"gameId":"one","serverFingerprint":game["serverFingerprint"]});
        for hours in [json!(0), json!("24"), json!(1_000_000)] {
            body["expiresInHours"] = hours;
            assert_eq!(
                ask(&mut host, "POST", path, body.clone()).unwrap_err().0,
                400
            );
        }
        assert_eq!(status(&mut host, "one"), game, "nothing changed");

        body["expiresInHours"] = json!(24);
        // The invitation itself is only ever returned by the copy request.
        assert_eq!(
            ask(&mut host, "POST", path, body.clone()).unwrap(),
            json!({})
        );
        let new = status(&mut host, "one");
        assert_ne!(new["serverFingerprint"], game["serverFingerprint"]);
        assert_eq!(new["devices"], game["devices"]);
        assert!(pure::check_invite_expiry(&new["expiresAt"]).is_ok());
        assert_eq!(new["canCopyInvitation"], true);
        // A second press on the old button must not replace it again.
        let error = ask(&mut host, "POST", path, body.clone()).unwrap_err();
        assert_eq!(error, (400, CHANGED_GAME.into()));

        body["serverFingerprint"] = new["serverFingerprint"].clone();
        body["expiresInHours"] = Value::Null;
        ask(&mut host, "POST", path, body.clone()).unwrap();
        assert_eq!(status(&mut host, "one")["expiresAt"], Value::Null);
        body["gameId"] = json!("mine");
        assert_eq!(
            ask(&mut host, "POST", path, body).unwrap_err(),
            (400, UNKNOWN_GAME.into())
        );
    }

    #[test]
    fn activity_covers_only_managed_games() {
        let (dir, mut host, _fake) = managed_host();
        let empty = ask(&mut host, "GET", "/v2/host/activity", Value::Null).unwrap();
        assert_eq!(empty, json!({"activity":[]}));
        let mut history = History::default();
        let (none, store) = Default::default();
        let sessions = [(
            "one".to_owned(),
            [(KEY_A.to_owned(), chrono::Utc::now())].into(),
        )]
        .into();
        history.observe(&[], &none, &store, &Default::default(), chrono::Utc::now());
        let cfg = host.cli().load().unwrap();
        let games = rows(&cfg["games"]);
        history.observe(games, &none, &store, &sessions, chrono::Utc::now());
        history.save(&dir.path().join(history::FILE)).unwrap();

        let answer = ask(&mut host, "GET", "/v2/host/activity", Value::Null).unwrap();
        let entries = rows(&answer["activity"]);
        assert_eq!(entries.len(), 7, "{answer}");
        assert!(entries.iter().all(|entry| entry["game"] != "mine"));
        assert!(entries.iter().any(|entry| entry["kind"] == "connected"));
        let devices = status(&mut host, "one")["devices"].clone();
        assert!(devices[0]["lastConnected"].is_string());
        assert!(devices[1]["lastConnected"].is_null());
        assert_eq!(
            ask(&mut host, "POST", "/v2/host/activity", json!({}))
                .unwrap_err()
                .0,
            405
        );
    }

    #[test]
    fn a_node_with_very_many_devices_reports_only_their_number() {
        let (dir, mut host, _fake) = managed_host();
        let mut cfg = host.cli().load().unwrap();
        for game in cfg["games"].as_array_mut().unwrap() {
            for n in 0..510 {
                let device = json!({"publicKey":format!("nodekey:{n:064x}"),"label":""});
                game["devices"].as_array_mut().unwrap().push(device);
            }
        }
        storage::write_atomic(&dir.path().join("agent.json"), cfg.to_string().as_bytes()).unwrap();
        assert!(status(&mut host, "one")["devices"].is_array());
        cfg["games"][0]["devices"]
            .as_array_mut()
            .unwrap()
            .push(json!({"publicKey":KEY_A,"label":""}));
        storage::write_atomic(&dir.path().join("agent.json"), cfg.to_string().as_bytes()).unwrap();
        let game = status(&mut host, "one");
        assert_eq!(game["devices"], Value::Null);
        assert_eq!(game["manageable"], true);
        assert_eq!(game["approvedDevices"], 513);
    }

    #[test]
    fn games_left_at_another_panel_address_are_logged_and_shown() {
        let dir = tempfile::tempdir().unwrap();
        storage::write_atomic(
            &dir.path().join("agent.json"),
            json!({"version":1,"games":[{"id":"old","name":"Old","origin":"old-panel"}]})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        let mut host = Host {
            dir: dir.path().to_owned(),
            path: dir.path().join("host.json"),
            token: String::new(),
            checked_at: String::new(),
            statuses: json!([]),
        };
        crate::LOGGED.take();
        host.refreshed(&json!({"statuses":[],"leftBehind":["old"]}));
        let logged = crate::LOGGED.take();
        assert!(logged[0].starts_with(LEFT_BEHIND) && logged[0].contains("old"));
        let detail = host.snapshot().unwrap()["games"][0]["detail"].clone();
        assert!(detail.as_str().unwrap().contains("another Panel URL"));
        host.refreshed(&json!({"statuses":[],"leftBehind":[]}));
        assert!(crate::LOGGED.take().is_empty());
    }
    #[test]
    fn update_requires_bearer_and_rejects_browser_origins_and_extra_parameters() {
        let dir = tempfile::tempdir().unwrap();
        let token = "test-token".repeat(8);
        let mut host = Host {
            dir: dir.path().to_owned(),
            path: dir.path().join("host.json"),
            token: token.clone(),
            checked_at: String::new(),
            statuses: json!([]),
        };
        let request = |path: &str, authorization, origin, body: &[u8]| Request {
            method: "POST".into(),
            path: path.into(),
            authorization,
            origin,
            body: body.to_vec(),
        };
        let path = "/v2/host/update";
        let bearer = || format!("Bearer {token}");
        assert_eq!(
            host.handle(request(path, String::new(), false, b"{}"))
                .unwrap_err()
                .0,
            401
        );
        assert_eq!(
            host.handle(request(path, bearer(), true, b"{}"))
                .unwrap_err()
                .0,
            401
        );
        for body in [
            br#"{"url":"https://example.com"}"#.as_slice(),
            br#"{"version":"9.0.0","path":"/tmp/agent"}"#,
            br#"{"command":"start"}"#,
            br#"{"version":null}"#,
            br#"{"version":"not-a-version"}"#,
            br#"{"version":"1.0.0","version":"2.0.0"}"#,
            br#"["1.0.0"]"#,
        ] {
            assert_eq!(
                host.handle(request(path, bearer(), false, body))
                    .unwrap_err()
                    .0,
                400
            );
        }
        assert_eq!(
            host.handle(request(
                "/v2/host/update?url=https://example.com",
                bearer(),
                false,
                b"{}"
            ))
            .unwrap_err()
            .0,
            404
        );
    }
    #[test]
    fn a_trickling_client_cannot_block_the_api_or_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let admin = "x".repeat(40);
        let cfg = dir.path().join("host.json");
        storage::write_atomic(&dir.path().join("app.token"), b"test-panel-token").unwrap();
        storage::write_atomic(&dir.path().join("admin.token"), admin.as_bytes()).unwrap();
        storage::write_atomic(
            &cfg,
            br#"{"applicationTokenFile":"app.token","adminTokenFile":"admin.token"}"#,
        )
        .unwrap();
        let api = start(dir.path(), &cfg, "127.0.0.1:0".parse().unwrap()).unwrap();
        let address = api.address;
        let trickle = |started: std::sync::mpsc::Sender<()>| {
            std::thread::spawn(move || {
                let mut stream = TcpStream::connect(address).unwrap();
                stream.write_all(b"GET ").unwrap();
                started.send(()).unwrap();
                for _ in 0..20 {
                    std::thread::sleep(Duration::from_millis(500));
                    if stream.write_all(b"x").is_err() {
                        break;
                    }
                }
            })
        };
        let (started, wait) = std::sync::mpsc::channel();
        let first = trickle(started.clone());
        wait.recv().unwrap();
        let begun = Instant::now();
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(7)))
            .unwrap();
        // An unknown path shows the request was read and authenticated.
        write!(
            stream,
            "GET /nothing HTTP/1.1\r\nAuthorization: Bearer {admin}\r\n\r\n"
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 404 "), "{reply}");
        assert!(begun.elapsed() < Duration::from_secs(7));

        let second = trickle(started);
        wait.recv().unwrap();
        let begun = Instant::now();
        drop(api);
        assert!(begun.elapsed() < Duration::from_secs(7));
        first.join().unwrap();
        second.join().unwrap();
    }
    #[test]
    fn load_errors_name_the_setting_and_never_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("host.json");
        let admin = "x".repeat(40);
        storage::write_atomic(&dir.path().join("app.token"), b"test-panel-token").unwrap();
        storage::write_atomic(&dir.path().join("admin.token"), admin.as_bytes()).unwrap();
        storage::write_atomic(&dir.path().join("bad.token"), b"two words").unwrap();
        for (settings, setting) in [
            (
                json!({"applicationTokenFile":"app.token"}),
                "adminTokenFile: ",
            ),
            (
                json!({"adminTokenFile":"admin.token"}),
                "applicationTokenFile: ",
            ),
            (
                json!({"adminTokenFile":"admin.token","applicationTokenFile":"app.token","clientTokenFile":"gone"}),
                "clientTokenFile: ",
            ),
            (
                json!({"adminTokenFile":"admin.token","applicationTokenFile":"bad.token"}),
                "applicationTokenFile: ",
            ),
        ] {
            storage::write_atomic(&cfg, settings.to_string().as_bytes()).unwrap();
            let error = load(&cfg).unwrap_err();
            assert!(error.starts_with(setting), "{error}");
            assert!(
                !error.contains("two words") && !error.contains(&admin),
                "{error}"
            );
        }
    }
    #[test]
    fn configuration_files_are_private_and_admin_binds_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("host.json");
        storage::write_atomic(&dir.path().join("app.token"), b"test-panel-token").unwrap();
        storage::write_atomic(&dir.path().join("admin.token"), "x".repeat(40).as_bytes()).unwrap();
        storage::write_atomic(
            &cfg,
            br#"{"applicationTokenFile":"app.token","adminTokenFile":"admin.token"}"#,
        )
        .unwrap();
        assert!(load(&cfg).is_ok());
        for address in [
            "0.0.0.0:8467",
            "192.168.1.1:8467",
            "localhost:8467",
            "[::]:8467",
        ] {
            assert!(listen_address(address).is_err());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&cfg, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(load(&cfg).is_err());
        }
    }
}
