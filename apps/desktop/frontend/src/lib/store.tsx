import { createContext, useContext, useEffect, useState, useSyncExternalStore, type ReactNode } from "react";
import { backend as defaultBackend, type Backend } from "./backend";
import { errorMessage, sameData } from "./format";
import { toast } from "./toast";
import type { ActivityEvent, CheckView, HostConnection, IdentityView, Overview, Paths, ServerView, SettingsView, Version } from "./types";
import { isVisible, onVisibilityChange } from "./useVisible";

export type BusyKind = "joining" | "checking";

export interface AppState {
  /** The first load has finished (successfully or not). */
  ready: boolean;
  loadError: string | null;
  servers: ServerView[];
  overview: Overview | null;
  identity: IdentityView | null;
  paths: Paths | null;
  settings: SettingsView | null;
  hostConnection: HostConnection | null;
  gameIcons: Record<string, string>;
  version: Version | null;
  activity: ActivityEvent[];
  /** Per-server optimistic "something is happening" markers. */
  busy: Record<string, BusyKind>;
}

const initial: AppState = {
  ready: false,
  loadError: null,
  servers: [],
  overview: null,
  identity: null,
  paths: null,
  settings: null,
  hostConnection: null,
  gameIcons: {},
  version: null,
  activity: [],
  busy: {},
};

const ACTIVITY_LIMIT = 30;
// Lifecycle/path changes already arrive through backend events. This is only
// a low-frequency refresh for byte/session counters and missed notifications.
const POLL_MS = 15_000;
const LIVE_STATES = new Set(["connecting", "connected", "reconnecting"]);

type SettingsChange = (current: SettingsView) => Partial<SettingsView>;

/**
 * Small external store: holds what the Go side told us and nothing else.
 * Business rules stay in Go; this only fetches, caches and relays actions.
 */
export class GameLinkStore {
  private state: AppState = initial;
  private listeners = new Set<() => void>();
  private poll: ReturnType<typeof setInterval> | null = null;
  private active = false;
  private refreshing = false;
  private refreshAgain = false;
  /** Servers changed while the window was hidden and nothing needed them. */
  private staleServers = false;
  private iconLookup: { executables: string } | null = null;
  private iconExecutables: Record<string, string | undefined> = {};
  /** Servers the player pressed Play on: launch the game once they connect. */
  private pendingPlay = new Set<string>();
  /** Join calls that the backend has not accepted yet, so that Cancel comes after them. */
  private joining = new Map<string, Promise<void>>();
  /** The settings the backend last confirmed. The state adds the changes that are still being saved. */
  private savedSettings: SettingsView | null = null;
  private settingsChanges: SettingsChange[] = [];
  private settingsQueue: Promise<unknown> = Promise.resolve();

  constructor(readonly backend: Backend) {}

  subscribe = (l: () => void): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  getState = (): AppState => this.state;

  private set(patch: Partial<AppState>) {
    this.state = { ...this.state, ...patch };
    for (const l of [...this.listeners]) l();
    this.syncPoll();
  }

  private syncPoll() {
    const needed = this.active && this.state.servers.some((s) => LIVE_STATES.has(s.connection.state));
    if (needed && !this.poll) {
      this.poll = setInterval(() => void this.refreshServers(), POLL_MS);
    } else if (!needed && this.poll) {
      clearInterval(this.poll);
      this.poll = null;
    }
  }

  /** Starts listening for backend updates and loads everything. Returns a stop function. */
  start(): () => void {
    this.active = true;
    const off = this.backend.onUpdate((topic) => {
      if (topic === "servers") void this.refreshServers();
      else if (topic === "activity") void this.refreshActivity();
      else if (topic === "settings") void this.refreshSettings();
    });
    const offVisible = onVisibilityChange(() => {
      if (isVisible() && this.staleServers) void this.refreshServers();
    });
    void this.loadAll();
    return () => {
      this.active = false;
      offVisible();
      this.iconLookup = null;
      off();
      if (this.poll) clearInterval(this.poll);
      this.poll = null;
    };
  }

  async loadAll(): Promise<void> {
    const b = this.backend;
    const [version, identity, paths, settings, serversRes, activity] = await Promise.allSettled([
      b.version(),
      b.identity(),
      b.paths(),
      b.settings(),
      Promise.all([b.servers(), b.overview()]),
      b.activity(ACTIVITY_LIMIT),
    ]);
    if (!this.active) return;
    const patch: Partial<AppState> = { ready: true, loadError: null };
    if (version.status === "fulfilled") patch.version = version.value;
    if (identity.status === "fulfilled") patch.identity = identity.value;
    if (paths.status === "fulfilled") patch.paths = paths.value;
    if (settings.status === "fulfilled") {
      this.savedSettings = settings.value;
      patch.settings = this.currentSettings();
    }
    if (activity.status === "fulfilled") patch.activity = activity.value;
    if (serversRes.status === "fulfilled") {
      patch.servers = serversRes.value[0];
      patch.overview = serversRes.value[1];
    } else {
      patch.loadError = errorMessage(serversRes.reason);
    }
    this.set(patch);
    if (patch.settings) void this.refreshGameIcons(patch.settings);
  }

  async retryLoad(): Promise<void> {
    this.set({ ready: false, loadError: null });
    await this.loadAll();
  }

  async configureHost(endpoint: string, token: string): Promise<HostConnection> {
    const hostConnection = await this.backend.configureHost(endpoint, token);
    this.set({ hostConnection });
    return hostConnection;
  }

  async removeHost(endpoint: string): Promise<HostConnection> {
    const hostConnection = await this.backend.removeHost(endpoint);
    this.set({ hostConnection });
    return hostConnection;
  }

  async refreshServers(): Promise<void> {
    // A connected game reports every few seconds. Nobody sees that while the
    // window is hidden, unless Play is waiting to start the game.
    this.staleServers = !isVisible() && this.pendingPlay.size === 0;
    if (this.staleServers) return;
    if (this.refreshing) {
      this.refreshAgain = true;
      return;
    }
    this.refreshing = true;
    try {
      do {
        this.refreshAgain = false;
        const [servers, overview] = await Promise.all([this.backend.servers(), this.backend.overview()]);
        if (!this.active) return;
        const { state } = this;
        if (state.loadError || !sameData(state.servers, servers) || !sameData(state.overview, overview)) {
          this.set({ servers, overview, loadError: null });
        }
        this.firePendingPlays();
      } while (this.refreshAgain);
    } catch {
      // A failed background refresh is not worth interrupting the user; the
      // next event or poll tick retries.
    } finally {
      this.refreshing = false;
    }
  }

  async refreshActivity(): Promise<void> {
    try {
      const activity = await this.backend.activity(ACTIVITY_LIMIT);
      if (this.active) this.set({ activity });
    } catch {
      /* ignore, see refreshServers */
    }
  }

  async refreshSettings(): Promise<void> {
    await this.inSettingsOrder(async () => {
      try {
        const settings = await this.backend.settings();
        if (this.active) this.confirmSettings(settings);
      } catch {
        /* ignore */
      }
    });
  }

  /** Runs reads and saves of the settings one after another, so that none overtakes another. */
  private inSettingsOrder<T>(run: () => Promise<T>): Promise<T> {
    const next = this.settingsQueue.then(run);
    this.settingsQueue = next.catch(() => {});
    return next;
  }

  private confirmSettings(settings: SettingsView) {
    this.savedSettings = settings;
    this.set({ settings: this.currentSettings() });
    void this.refreshGameIcons(settings);
  }

  /** What to show: the confirmed settings and the changes that are on their way. */
  private currentSettings(): SettingsView | null {
    const saved = this.savedSettings;
    if (!saved) return null;
    const next = this.settingsChanges.reduce((settings, change) => ({ ...settings, ...change(settings) }), saved);
    // An update check starts as soon as this becomes true. Wait for the host
    // to save the opt-in before the updater's first request.
    return { ...next, checkForUpdates: saved.checkForUpdates && next.checkForUpdates };
  }

  private async refreshGameIcons(settings: SettingsView): Promise<void> {
    if (!this.active) return;
    const current: Record<string, string | undefined> = settings.gameExecutables ?? {};
    const executables = JSON.stringify(current);
    if (this.iconLookup?.executables === executables) return;
    // Drop icons whose executable changed, so a failed lookup falls back to the tile.
    const previous = this.iconExecutables;
    this.iconExecutables = current;
    const stale = Object.keys(this.state.gameIcons).filter((game) => previous[game] !== current[game]);
    if (stale.length) {
      const gameIcons = { ...this.state.gameIcons };
      for (const game of stale) delete gameIcons[game];
      this.set({ gameIcons });
    }
    const lookup = { executables };
    this.iconLookup = lookup;
    try {
      const gameIcons = await this.backend.gameIcons();
      if (this.iconLookup === lookup) this.set({ gameIcons });
    } catch {
      if (this.iconLookup === lookup) this.iconLookup = null;
    }
  }

  private setBusy(id: string, kind: BusyKind | null) {
    const busy = { ...this.state.busy };
    if (kind) busy[id] = kind;
    else delete busy[id];
    this.set({ busy });
  }

  // ---- server actions -------------------------------------------------------

  async join(id: string): Promise<void> {
    this.setBusy(id, "joining");
    const attempt = this.backend.join(id);
    this.joining.set(id, attempt.catch(() => {}));
    try {
      await attempt;
    } catch (e) {
      // A refused join cancels a pending Play: nothing is going to connect.
      this.pendingPlay.delete(id);
      toast.error(errorMessage(e));
    }
    await this.refreshServers();
    this.setBusy(id, null);
  }

  /**
   * One-click play: join, and start the game as soon as the connection is up.
   * A connection that fails keeps the request, so Retry still starts the game
   * once it connects; Disconnect or Dismiss cancels it. Auto-reconnects never
   * start the game a second time.
   */
  async play(id: string): Promise<void> {
    this.pendingPlay.add(id);
    await this.join(id);
  }

  /** Whether Play was pressed for this server and the game has not started yet. */
  isPlayPending(id: string): boolean {
    return this.pendingPlay.has(id);
  }

  // Only explicit signals cancel a pending Play (a refused join, Disconnect or
  // Dismiss, the server being removed): a "disconnected" snapshot can be stale.
  private firePendingPlays() {
    for (const id of [...this.pendingPlay]) {
      const s = this.state.servers.find((x) => x.id === id);
      if (!s) {
        this.pendingPlay.delete(id);
      } else if (s.connection.state === "connected") {
        this.pendingPlay.delete(id);
        void this.launch(id);
      }
    }
  }

  /** Also cancels a connection attempt, and "Keep trying". */
  async disconnect(id: string): Promise<void> {
    this.pendingPlay.delete(id);
    try {
      await this.joining.get(id);
      await this.backend.disconnect(id);
    } catch (e) {
      toast.error(errorMessage(e));
    }
    await this.refreshServers();
  }

  async keepTrying(id: string): Promise<void> {
    try {
      await this.backend.keepTrying(id);
    } catch (e) {
      toast.error(errorMessage(e));
    }
    await this.refreshServers();
  }

  async check(id: string): Promise<void> {
    this.setBusy(id, "checking");
    try {
      const result: CheckView = await this.backend.check(id);
      if (result.skipped) toast.info(result.skipped);
    } catch (e) {
      toast.error(errorMessage(e));
    }
    await this.refreshServers();
    this.setBusy(id, null);
  }

  async checkAll(): Promise<void> {
    try {
      const skipped = await this.backend.checkAll();
      if (skipped) toast.info(skipped);
    } catch (e) {
      toast.error(errorMessage(e));
    }
    await this.refreshServers();
  }

  async launch(id: string): Promise<void> {
    try {
      const r = await this.backend.launchGame(id);
      if (r.autoConnect) {
        toast.success("Starting the game. It will join the server by itself.");
        return;
      }
      if (r.minecraftEntry) {
        toast.info(`Starting Minecraft. In Multiplayer, select “${r.minecraftEntry}”.`);
        return;
      }
      // The game cannot be told where to go (e.g. Minecraft's own launcher):
      // put the address on the clipboard so it is one paste away.
      let copied = false;
      try {
        await this.backend.copyText(r.address);
        copied = true;
      } catch {
        /* the toast still shows the address */
      }
      toast.info(`Starting the game. In it, join ${r.address}${copied ? " (copied, just paste it)" : ""}.`);
    } catch (e) {
      toast.error(errorMessage(e));
    }
  }

  async remove(id: string, name: string): Promise<boolean> {
    try {
      await this.backend.removeServer(id);
      toast.success(`Removed “${name}”`);
      await this.refreshServers();
      return true;
    } catch (e) {
      toast.error(errorMessage(e));
      return false;
    }
  }

  /** Callers show errors inline, so these throw. */
  async importInvite(text: string, localPort: number, replace?: string): Promise<ServerView> {
    const s = await this.backend.importInvite(text, localPort, replace);
    await this.refreshServers();
    return s;
  }

  async addServer(form: Parameters<Backend["addServer"]>[0]): Promise<ServerView> {
    const s = await this.backend.addServer(form);
    await this.refreshServers();
    return s;
  }

  async updateServer(id: string, name: string, description: string, localPort: number): Promise<ServerView> {
    const s = await this.backend.updateServer(id, name, description, localPort);
    await this.refreshServers();
    return s;
  }

  // ---- settings & activity --------------------------------------------------

  /**
   * Shows a settings change immediately, and takes back only this change if it
   * is refused. A change that depends on the current value is a function.
   */
  async updateSettings(patch: Partial<SettingsView> | SettingsChange): Promise<boolean> {
    if (!this.savedSettings) return false;
    const change: SettingsChange = typeof patch === "function" ? patch : () => patch;
    this.settingsChanges.push(change);
    this.set({ settings: this.currentSettings() });
    const saved = await this.inSettingsOrder(async () => {
      try {
        const current = this.savedSettings!;
        const settings = await this.backend.updateSettings({ ...current, ...change(current) });
        this.settingsChanges = this.settingsChanges.filter((c) => c !== change);
        this.confirmSettings(settings);
        return true;
      } catch (e) {
        this.settingsChanges = this.settingsChanges.filter((c) => c !== change);
        this.set({ settings: this.currentSettings() });
        toast.error(errorMessage(e));
        return false;
      }
    });
    if (saved) await this.refreshServers();
    return saved;
  }

  async setExecutable(game: string, path: string): Promise<boolean> {
    return this.updateSettings((current) => {
      const gameExecutables = { ...current.gameExecutables };
      if (path) gameExecutables[game] = path;
      else delete gameExecutables[game];
      return { gameExecutables };
    });
  }

  /** Sets the arguments a game is started with ({host}, {port}, {address} are filled in). */
  async setLaunchArgs(game: string, args: string): Promise<boolean> {
    if ((this.state.settings?.gameLaunchArgs?.[game] ?? "") === args) return true;
    return this.updateSettings((current) => ({ gameLaunchArgs: { ...current.gameLaunchArgs, [game]: args } }));
  }

  async clearActivity(): Promise<void> {
    try {
      await this.backend.clearActivity();
      this.set({ activity: [] });
    } catch (e) {
      toast.error(errorMessage(e));
    }
  }
}

const StoreContext = createContext<GameLinkStore | null>(null);

export function GameLinkProvider({ backend, children }: { backend?: Backend; children: ReactNode }) {
  const [store] = useState(() => new GameLinkStore(backend ?? defaultBackend));
  useEffect(() => store.start(), [store]);
  return <StoreContext.Provider value={store}>{children}</StoreContext.Provider>;
}

export function useStore(): GameLinkStore {
  const s = useContext(StoreContext);
  if (!s) throw new Error("GameLinkProvider is missing");
  return s;
}

export function useAppState(): AppState {
  const store = useStore();
  return useSyncExternalStore(store.subscribe, store.getState, store.getState);
}
