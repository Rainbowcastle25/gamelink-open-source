//! Resolve the player's Minecraft directories and keep ownership across saves
//! by Minecraft, including when the configured Prism folder changes.
use gamelink_core::{minecraft, storage};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::JoinHandle,
    time::{Duration, Instant},
};

type Ownership = BTreeMap<PathBuf, minecraft::Entries>;

/// How long quitting or starting Minecraft waits for its list, which can be on
/// a slow network drive.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// Keeps the lists up to date on a thread of its own, always from the newest
/// settings, so that a slow Minecraft folder holds up nothing else.
pub struct ListSync {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
pub struct Shared {
    state: Mutex<Queue>,
    changed: Condvar,
}

#[derive(Default)]
struct Queue {
    next: Option<Value>,
    working: bool,
    closing: bool,
    /// Something finished that the app has not looked at yet.
    finished: bool,
    /// What `lists` was made from. Null if a different sync is due.
    synced: Value,
    lists: MinecraftLists,
    /// Tests use this instead of the player's real default Minecraft folder.
    #[cfg(test)]
    default_dir: Option<PathBuf>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until the lists match the last `refresh`, but not forever.
    pub fn wait(&self) {
        let deadline = Instant::now() + PATIENCE;
        let mut queue = self.lock();
        while queue.next.is_some() || queue.working {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return;
            };
            queue = self
                .changed
                .wait_timeout(queue, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Keeps a sync from finishing, like a folder that does not answer.
    #[cfg(test)]
    pub fn hold(&self) -> impl Sized + '_ {
        self.lock()
    }

    fn run(&self, state_dir: &Path) {
        loop {
            let mut queue = self.lock();
            while queue.next.is_none() && !queue.closing {
                queue = self
                    .changed
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            let Some(cfg) = queue.next.take() else {
                return;
            };
            queue.working = true;
            #[cfg(not(test))]
            let default = default_minecraft_dir();
            #[cfg(test)]
            let default = queue.default_dir.clone();
            drop(queue);

            let mut lists = MinecraftLists::default();
            lists.refresh_from(state_dir, &cfg, default);

            let mut queue = self.lock();
            queue.working = false;
            if queue.next.is_none() {
                queue.lists = lists;
                queue.synced = cfg;
                queue.finished = true;
            }
            drop(queue);
            self.changed.notify_all();
            crate::host::wake_worker();
        }
    }
}

impl ListSync {
    pub fn new(state_dir: PathBuf) -> Self {
        let shared = Arc::new(Shared::default());
        let worker = shared.clone();
        Self {
            shared,
            thread: Some(std::thread::spawn(move || worker.run(&state_dir))),
        }
    }

    /// Asks for a sync. A list that has to change is not ready until then.
    pub fn refresh(&self, cfg: &Value) {
        let servers: Vec<_> = cfg["servers"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| json!({"id":s["id"],"name":s["name"],"game":s["game"],"stablePort":s["stablePort"]}))
            .collect();
        let settings = &cfg["settings"];
        let wanted = json!({"servers":servers,"settings":{
            "minecraftServerList":settings["minecraftServerList"],"prismInstancesDir":settings["prismInstancesDir"]
        }});
        let mut queue = self.shared.lock();
        if queue.synced != wanted {
            queue.synced = Value::Null;
            queue.lists.default_ready = false;
            queue.lists.prism_ready = false;
        }
        queue.next = Some(wanted);
        drop(queue);
        self.shared.changed.notify_all();
    }

    pub fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    pub fn listed(&self, launcher: &str) -> bool {
        self.shared.lock().lists.listed(launcher)
    }

    pub fn error(&self) -> String {
        self.shared.lock().lists.error.clone()
    }

    /// Whether a sync has finished since the last time this was asked.
    pub fn take_finished(&self) -> bool {
        std::mem::take(&mut self.shared.lock().finished)
    }

    #[cfg(test)]
    pub fn set_default_dir(&self, dir: PathBuf) {
        self.shared.lock().default_dir = Some(dir);
    }
}

impl Drop for ListSync {
    /// Finishes the last sync first, so that no change is lost.
    fn drop(&mut self) {
        self.shared.lock().closing = true;
        self.shared.changed.notify_all();
        self.shared.wait();
        let queue = self.shared.lock();
        let idle = queue.next.is_none() && !queue.working;
        drop(queue);
        if let Some(thread) = self.thread.take().filter(|_| idle) {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
struct MinecraftLists {
    default_ready: bool,
    prism_ready: bool,
    error: String,
}

impl MinecraftLists {
    fn refresh_from(&mut self, state_dir: &Path, cfg: &Value, default: Option<PathBuf>) {
        self.error.clear();
        self.default_ready = false;
        self.prism_ready = false;
        if let Err(error) = self.sync(state_dir, cfg, default) {
            self.error = error;
        }
    }

    fn listed(&self, launcher: &str) -> bool {
        let prism = Path::new(launcher)
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("prismlauncher"));
        if prism {
            self.prism_ready
        } else {
            self.default_ready
        }
    }

    fn sync(
        &mut self,
        state_dir: &Path,
        cfg: &Value,
        default: Option<PathBuf>,
    ) -> Result<(), String> {
        let ledger = state_dir.join("minecraft-lists.json");
        let mut tracked: Ownership = match storage::read_bounded(&ledger) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| "GameLink could not read its Minecraft list history")?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(_) => return Err("GameLink could not open its Minecraft list history".into()),
        };
        let empty = minecraft::Entries::new();
        let mut desired = minecraft::Entries::new();
        let mut default_dir = None;
        let mut prism = BTreeSet::new();
        let mut errors = Vec::new();
        if cfg["settings"]["minecraftServerList"] == true {
            for server in cfg["servers"].as_array().into_iter().flatten() {
                if server["game"] != "minecraft-java" {
                    continue;
                }
                if let (Some(id), Some(name), Some(port)) = (
                    server["id"].as_str(),
                    server["name"].as_str(),
                    server["stablePort"]
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .filter(|&n| n != 0),
                ) {
                    desired.insert(id.to_owned(), minecraft::Entry::new(name, port));
                }
            }
            if let Some(dir) = default {
                let default = if desired.is_empty() {
                    dir.canonicalize()
                } else {
                    fs::create_dir_all(&dir).and_then(|()| dir.canonicalize())
                };
                match default {
                    Ok(dir) => default_dir = Some(dir),
                    Err(err)
                        if desired.is_empty() && err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => errors.push(format!("Default Minecraft folder ({err})")),
                }
            } else {
                errors.push("Could not locate the default Minecraft folder".into());
            }

            if let Some(root) = cfg["settings"]["prismInstancesDir"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                match prism_dirs(Path::new(root)) {
                    Ok(dirs) => prism = dirs,
                    Err(err) => errors.push(format!("Prism instances folder ({err})")),
                }
            }
        }

        let targets = default_dir
            .iter()
            .chain(&prism)
            .cloned()
            .collect::<BTreeSet<_>>();
        // Register new targets before file replacement so a failed ownership
        // save still leaves a path for recovering marker tags at next startup.
        let mut new_targets = false;
        if !desired.is_empty() {
            for dir in &targets {
                if !tracked.contains_key(dir) {
                    tracked.insert(dir.clone(), minecraft::Entries::new());
                    new_targets = true;
                }
            }
        }
        if new_targets {
            save_ownership(&ledger, &tracked)?;
        }

        let discovery_failed = !errors.is_empty();
        let dirs = targets
            .iter()
            .chain(tracked.keys())
            .cloned()
            .collect::<BTreeSet<_>>();
        let mut ready = BTreeSet::new();
        for dir in dirs {
            let wanted = if targets.contains(&dir) {
                &desired
            } else if discovery_failed {
                // Keep history for a target that may be temporarily unavailable.
                continue;
            } else {
                &empty
            };
            match minecraft::sync(&dir, tracked.get(&dir).unwrap_or(&empty), wanted) {
                Ok(owned) => {
                    if owned.is_empty() && wanted.is_empty() {
                        if tracked.remove(&dir).is_some() {
                            save_ownership(&ledger, &tracked)?;
                        }
                    } else if tracked.get(&dir) != Some(&owned) {
                        tracked.insert(dir.clone(), owned);
                        save_ownership(&ledger, &tracked)?;
                    }
                    if !wanted.is_empty() {
                        ready.insert(dir);
                    }
                }
                Err(err) => errors.push(format!("{} ({err})", dir.display())),
            }
        }
        self.default_ready = default_dir.as_ref().is_some_and(|dir| ready.contains(dir));
        self.prism_ready = !prism.is_empty() && prism.is_subset(&ready);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(". "))
        }
    }
}

#[cfg_attr(test, allow(dead_code))]
fn default_minecraft_dir() -> Option<PathBuf> {
    let base = std::env::var_os(if cfg!(windows) { "APPDATA" } else { "HOME" })?;
    (!base.is_empty()).then(|| PathBuf::from(base).join(".minecraft"))
}

fn save_ownership(ledger: &Path, tracked: &Ownership) -> Result<(), String> {
    let bytes = serde_json::to_vec(tracked).map_err(|_| "could not save Minecraft list history")?;
    storage::write_atomic(ledger, &bytes)
}

fn prism_dirs(root: &Path) -> std::io::Result<BTreeSet<PathBuf>> {
    let mut dirs = BTreeSet::new();
    for entry in fs::read_dir(root)? {
        let instance = entry?.path();
        if !instance.join("instance.cfg").is_file() {
            continue;
        }
        for name in [".minecraft", "minecraft"] {
            let dir = instance.join(name);
            if dir.is_dir() {
                dirs.insert(dir.canonicalize()?);
            }
        }
    }
    Ok(dirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syncs_run_apart_from_the_app_in_order_and_finish_before_it_closes() {
        let tmp = tempfile::tempdir().unwrap();
        let default = tmp.path().join(".minecraft");
        let cfg = |name: &str| {
            json!({"settings":{"minecraftServerList":true},"servers":[
                {"id":"012345abcdef","name":name,"game":"minecraft-java","stablePort":20000,"addr":"secret"}
            ]})
        };
        let sync = ListSync::new(tmp.path().join("GameLink"));
        sync.set_default_dir(default.clone());
        let shared = sync.shared();
        sync.refresh(&cfg("World 0"));
        shared.wait();
        assert!(sync.listed("") && sync.take_finished());
        assert!(!sync.take_finished());
        sync.refresh(&cfg("World 0"));
        assert!(sync.listed(""), "an unchanged entry stays usable meanwhile");

        for n in 1..=20 {
            sync.refresh(&cfg(&format!("World {n}")));
        }
        assert!(sync.error().is_empty());
        drop(sync);
        let saved = fs::read(default.join("servers.dat")).unwrap();
        assert!(saved.windows(8).any(|w| w == b"World 20"));
        assert!(!saved.windows(8).any(|w| w == b"World 19"));
    }

    #[test]
    fn finds_only_existing_game_dirs_in_prism_instances() {
        let tmp = tempfile::tempdir().unwrap();
        let prism = tmp.path();
        let instance = prism.join("Modded");
        let game_dir = instance.join(".minecraft");
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(instance.join("instance.cfg"), "").unwrap();
        fs::create_dir_all(prism.join("Other/minecraft")).unwrap();
        assert_eq!(
            prism_dirs(prism).unwrap(),
            BTreeSet::from([game_dir.canonicalize().unwrap()])
        );
    }

    #[test]
    fn syncs_default_and_prism_and_removes_entries_even_after_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("GameLink");
        let default = tmp.path().join(".minecraft");
        let prism = tmp.path().join("instances");
        let instance = prism.join("Test");
        let game = instance.join("minecraft");
        fs::create_dir_all(&game).unwrap();
        fs::write(instance.join("instance.cfg"), "").unwrap();
        let mut cfg = json!({"settings":{"minecraftServerList":false,"prismInstancesDir":prism},
        "servers":[
            {"id":"012345abcdef","name":"Java World","game":"minecraft-java","stablePort":20000,"addr":"unrelated"},
            {"id":"abcdef012345","name":"Factory","game":"factorio","stablePort":20001}
        ]});
        let mut lists = MinecraftLists::default();
        lists.refresh_from(&state_dir, &cfg, Some(default.clone()));
        assert!(!default.exists() && !game.join("servers.dat").exists());

        cfg["settings"]["minecraftServerList"] = json!(true);
        fs::write(game.join("servers.dat"), b"malformed").unwrap();
        lists.refresh_from(&state_dir, &cfg, Some(default.clone()));
        assert!(lists.error.contains("servers.dat"));
        assert!(lists.listed(""));
        assert!(!lists.listed("prismlauncher.exe"));
        assert_eq!(fs::read(game.join("servers.dat")).unwrap(), b"malformed");
        fs::remove_file(game.join("servers.dat")).unwrap();

        lists.refresh_from(&state_dir, &cfg, Some(default.clone()));
        assert!(lists.listed("prismlauncher.exe"));
        assert!(lists.error.is_empty());
        let initial = fs::read(default.join("servers.dat")).unwrap();
        assert_eq!(fs::read(game.join("servers.dat")).unwrap(), initial);
        assert!(initial.windows(15).any(|x| x == b"127.0.0.1:20000"));
        assert!(!initial.windows(7).any(|x| x == b"Factory"));
        assert!(!initial.windows(9).any(|x| x == b"unrelated"));

        cfg["settings"]["minecraftServerList"] = json!(false);
        let mut reopened = MinecraftLists::default();
        reopened.refresh_from(&state_dir, &cfg, Some(default.clone()));
        assert!(!reopened.listed("") && !reopened.listed("prismlauncher.exe"));
        let disabled = fs::read(default.join("servers.dat")).unwrap();
        assert_eq!(fs::read(game.join("servers.dat")).unwrap(), disabled);
        assert!(!disabled.windows(10).any(|x| x == b"Java World"));

        cfg["settings"]["minecraftServerList"] = json!(true);
        reopened.refresh_from(&state_dir, &cfg, Some(default.clone()));
        assert_eq!(fs::read(default.join("servers.dat")).unwrap(), initial);
        cfg["servers"].as_array_mut().unwrap().remove(0);
        reopened.refresh_from(&state_dir, &cfg, Some(default.clone()));
        assert_eq!(fs::read(default.join("servers.dat")).unwrap(), disabled);
        assert_eq!(fs::read(game.join("servers.dat")).unwrap(), disabled);
    }
}
