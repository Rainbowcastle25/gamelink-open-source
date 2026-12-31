// JSON views and inputs for the Rust desktop host. No runtime bindings.
/**
 * CheckView is the result of the most recent reachability check.
 */
export interface CheckView {
    /**
     * unknown, checking, online, offline, unreachable, expired, network_error, failed
     */
    "state": string;
    "message": string;
    "latencyMs": number | null;
    "path": string;
    "checkedAt": string;

    /**
     * Only in the answer to a check by hand: why nothing was checked
     */
    "skipped"?: string;
}

/**
 * ConnectionView is the live connection state of a server.
 */
export interface ConnectionView {
    /**
     * disconnected, connecting, connected, reconnecting, unreachable, error
     */
    "state": string;
    "message": string;
    "localAddr": string;
    "localPort": number;
    "portFallback": boolean;

    /**
     * direct, relay, unknown
     */
    "path": string;
    "relay": string;
    "latencyMs": number | null;

    /**
     * yes, no, unknown
     */
    "gameReachable": string;
    "since": string;
    "activeConns": number;
    "udpFlows": number;
    "reconnects": number;
    "oversizeDrops": number;
    "bytesToServer": number;
    "bytesFromServer": number;

    /**
     * demo mode only
     */
    "simulated": boolean;

    /**
     * unreachable only: it was connected before, and reconnects by itself
     */
    "retrying"?: boolean;

    /**
     * When "Keep trying" stops, while it is on
     */
    "keepTryingUntil"?: string | null;
}

/**
 * IdentityView describes this device's identity.
 */
export interface IdentityView {
    "publicKey": string;
    "created": string;
    "configDir": string;
    "protection": string;
}

/**
 * SavedServer names a saved server that an invitation may belong to.
 */
export interface SavedServer {
    "id": string;
    "name": string;
    "addedAt": string;
}

/**
 * InvitePreview describes an invitation before it is saved.
 */
export interface InvitePreview {
    "name": string;
    "game": GameId | "";
    "gameName": string;
    "proto": Proto | "";
    "port": number;
    "note": string;
    "relayHosts": string[] | null;
    "relayRegion": string;
    "defaultRelay": boolean;
    "serverKey": string;
    "warnings": string[] | null;
    "expiresAt"?: string | null;

    /**
     * The saved server this invitation leads to, which importing updates
     */
    "saved"?: SavedServer | null;

    /**
     * Saved servers with this name and game, but another key
     */
    "similar"?: SavedServer[];
}

/**
 * LaunchResult says what starting a game did.
 */
export interface LaunchResult {
    /**
     * AutoConnect is true when the game was told to join the server itself.
     * When false the player chooses a saved entry or enters the address.
     */
    "autoConnect": boolean;
    "minecraftEntry"?: string;

    /**
     * Address is the local address the game connects to (127.0.0.1:port).
     */
    "address": string;
}

/**
 * NewServerForm is the manual "Add server" form.
 */
export interface NewServerForm {
    "name": string;
    "description": string;
    "game": string;
    "proto": string;
    "port": number;
    "localPort": number;
    "address": string;
}

/**
 * Overview feeds the dashboard summary cards.
 */
export interface Overview {
    "servers": number;
    "connected": number;
    "online": number;

    "publicKeyShort": string;

    /**
     * one-line honest summary
     */
    "security": string;

    /**
     * idle, connected, connecting, problem
     */
    "status": string;

    /**
     * Who would be disconnected if GameLink closed or restarted now
     */
    "closingWarning"?: string | null;

    /**
     * Devices waiting for approval on games hosted on this PC
     */
    "joinRequests"?: number;
}

/**
 * Paths lists where GameLink stores things.
 */
export interface Paths {
    "configDir": string;
    "configFile": string;
    "identityFile": string;
    "activityFile": string;
    "logFile": string;
}

/**
 * ServerView is one saved server as shown in the UI.
 */
export interface ServerView {
    "stablePort"?: number;
    "minecraftListed"?: boolean;
    "launchConnects"?: boolean;
    "id": string;
    "name": string;
    "serverFingerprint"?: string | null;
    "description": string;
    "game": GameId | "";
    "gameName": string;
    "proto": Proto | "";
    "port": number;
    "localPort": number;
    "defaultPort": number;
    "addedAt": string;
    "expiresAt"?: string | null;
    "relayHosts": string[] | null;
    "defaultRelay": boolean;
    "serverKey": string;
    "hint": string;
    "hasExecutable": boolean;
    "demo": boolean;
    "connection": ConnectionView;
    "check": CheckView;

    /**
     * Only in the answer to adding a server: it was saved already
     */
    "updated"?: boolean;
}

/**
 * SettingsView is the editable preferences.
 */
export interface SettingsView {
    "demoMode": boolean;
    "autoReconnect": boolean;
    "checkOnStartup": boolean;
    "checkForUpdates": boolean;
    /** Read-only: false when this build has no release verification key. */
    "canCheckForUpdates": boolean;
    "verboseLogging": boolean;
    "allowLocalRelay": boolean;
    "minecraftServerList": boolean;
    "prismInstancesDir": string;
    "presenceNotifications": boolean;
    "joinRequestNotifications": boolean;
    "minecraftSyncError": string;
    "gameExecutables": { [_ in string]?: string } | null;

    /**
     * GameLaunchArgs is the launch template in effect for every game type,
     * with {host}, {port} and {address} placeholders.
     */
    "gameLaunchArgs": { [_ in string]?: string } | null;
}

/**
 * Version describes the build.
 */
export interface Version {
    "app": string;
    "version": string;
    "transport": string;
}

export interface ReleaseNotice {
  version: string;
  severity: "normal" | "security";
  releaseNotesUrl: string;
  summary: string | null;
  canInstall: boolean;
  installerError: string | null;
  linkedAgent: LinkedAgentNotice | null;
}

export type LinkedAgentNotice =
  | { kind: "available"; nodeName: string; offerId: string }
  | { kind: "manual" }
  | { kind: "manualApt" }
  | { kind: "unreachable" };

export type AgentUpdateProgress = "preparing" | "installing" | "restarting" | "checkingHealth";

export type UpdateProgress =
  | { stage: "downloading"; downloaded: number; total: number | null }
  | { stage: "verifying" }
  | { stage: "installing" };

/**
 * Event is one entry of the activity history.
 */
export interface ActivityEvent {
    "time": string;
    "kind": "" | "info" | "connect" | "disconnect" | "warning" | "error" | "security";
    "serverId"?: string;
    "message": string;
}


export interface HostConnection {
  endpoint: string;
  configured: boolean;
  savedHosts?: { endpoint: string; name: string }[];
}

export interface PanelConnection {
  endpoint: string;
  nodeIds: number[];
}

export interface PanelServer {
  id: number;
  name: string;
  nodeId: number;
  suspended: boolean;
}

export interface PanelInventorySnapshot {
  connection: PanelConnection;
  servers: PanelServer[];
}

export interface HostGame {
  id: string;
  name: string;
  type: string;
  disabled: boolean;
  approvedDevices: number;
  proto?: Proto;
  port?: number;
  serverFingerprint?: string | null;
  legacyAgent?: boolean;
  canCopyInvitation?: boolean;
  pending?: PendingDevice[];
  /** Whether the node's agent can change devices and invitations for this app. */
  manageable?: boolean;
  /** Missing or null if the node reports only how many there are. */
  devices?: HostedDevice[] | null;
  /** When the current invitation stops working. */
  expiresAt?: string | null;
  state: string;
  detail: string;
}

export interface HostSnapshot {
  games: HostGame[];
  refreshedAt: string;
  refreshing?: boolean;
}

export interface HostedGameForm {
  name: string;
  game: GameId;
  port: number;
  /** Only for "custom". Every other game has its own. */
  proto?: Proto;
}

export interface LanWorld {
  name: string;
  port: number;
}

export interface HostedDevice {
  publicKey: string;
  label: string;
  lastConnected: string | null;
}

/** One entry of what happened to the games shared from here. */
export interface HostActivity {
  time: string;
  /** added, removed, rotated, requested, dismissed, approved, renamed, revoked, connected */
  kind: string;
  message: string;
}

export interface PendingDevice {
  id: number;
  publicKey: string;
  lastSeen: string;
}

export interface HostedGame extends HostedGameForm {
  id: string;
  serverFingerprint?: string | null;
  /** When the current invitation stops working. */
  expiresAt?: string | null;
  lan: boolean;
  enabled: boolean;
  /** A shared LAN world stopped announcing; the tunnel waits for it on the same port. */
  paused?: boolean;
  state: "inactive" | "serving" | "error";
  detail: string;
  approved: HostedDevice[];
  pending: PendingDevice[];
  /** When a check or player from an approved device last found the game not answering (TCP games). */
  dialFailed?: string | null;
}

export interface CreatedGame {
  id: string;
  /** The game was added, but the host should look at something. */
  warning?: string;
}

export type Screen = "dashboard" | "servers" | "people" | "host" | "host-admin" | "settings";

export type UpdateTopic = "servers" | "activity" | "settings";

/** Game ids as the Go side spells them (games.Type). */
export type GameId = "minecraft-java" | "minecraft-bedrock" | "factorio" | "custom";
export type Proto = "tcp" | "udp";

/** Wire constants shared by browser fixtures and the mock backend. */
export enum Type {
  $zero = "",
  MinecraftJava = "minecraft-java",
  MinecraftBedrock = "minecraft-bedrock",
  Factorio = "factorio",
  Custom = "custom",
}
export enum Protocol { $zero = "", TCP = "tcp", UDP = "udp" }
export enum Kind {
  $zero = "", KindInfo = "info", KindConnect = "connect",
  KindDisconnect = "disconnect", KindWarning = "warning",
  KindError = "error", KindSecurity = "security",
}
