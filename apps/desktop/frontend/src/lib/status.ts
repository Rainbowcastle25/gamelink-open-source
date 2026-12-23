import type { BusyKind } from "./store";
import { formatMs, relativeTime } from "./format";
import type { ServerView } from "./types";

export type StatusTone = "neutral" | "ok" | "warn" | "danger" | "busy";

export interface StatusInfo {
  label: string;
  /** Secondary text, e.g. "34 ms". Only present when the backend measured it. */
  detail?: string;
  tone: StatusTone;
  /** Offer a small "Check" action. */
  canCheck?: boolean;
  /** Longer explanation, shown as a tooltip. */
  help?: string;
}

export const NO_RESPONSE_HELP =
  "The server did not answer. It may be offline, or its host has not approved this device yet. GameLink cannot tell which. Ask the host to start the server and to look for your request in People.";
const UNKNOWN_HELP = "The host's GameLink answered, but this game does not say whether it is running. You can still join and try.";
const NETWORK_HELP = "GameLink could not reach the relay server that leads to this game. Check your internet connection, then check again.";

/** A result older than this no longer describes the server. */
const FRESH_MS = 10 * 60_000;

export function isExpired(s: Pick<ServerView, "expiresAt" | "check">, now: number): boolean {
  return s.check.state === "expired" || (!!s.expiresAt && Date.parse(s.expiresAt) <= now);
}

/** The result of the last check with its age, because the server may have changed since. */
function checked(s: ServerView, now: number, fresh: StatusInfo, staleLabel = fresh.label): StatusInfo {
  const at = Date.parse(s.check.checkedAt);
  if (Number.isNaN(at) || at <= 0) return { ...fresh, canCheck: true };
  const age = `checked ${relativeTime(s.check.checkedAt, now).toLowerCase()}`;
  if (now - at >= FRESH_MS) return { ...fresh, label: staleLabel, detail: age, tone: "neutral", canCheck: true };
  return { ...fresh, detail: fresh.detail ? `${fresh.detail} · ${age}` : age, canCheck: true };
}

/**
 * The one-line status of a server. A live connection state always wins over the
 * last reachability check; nothing is invented (no player counts, no guessed latency).
 */
export function serverStatus(s: ServerView, busy?: BusyKind, now: number = Date.now()): StatusInfo {
  const c = s.connection;
  const latency = c.latencyMs != null ? formatMs(c.latencyMs) : undefined;
  if (c.keepTryingUntil && (c.state === "connecting" || c.state === "unreachable")) {
    return { label: "Waiting for an answer", tone: "busy" };
  }
  switch (c.state) {
    case "connecting":
      return { label: "Connecting...", tone: "busy" };
    case "connected":
      if (c.gameReachable === "no") return { label: "Game server offline", tone: "warn", detail: latency };
      if (c.gameReachable !== "yes") return { label: "Connected, game status unknown", tone: "neutral", detail: latency };
      return { label: "Connected", tone: "ok", detail: latency };
    case "reconnecting":
      return { label: "Reconnecting...", tone: "busy" };
    case "unreachable":
      if (c.retrying) return { label: "Connection lost, reconnecting...", tone: "warn" };
      return { label: "No response", tone: "warn", help: NO_RESPONSE_HELP };
    case "error":
      return { label: "Connection failed", tone: "danger" };
  }
  if (busy === "joining") return { label: "Connecting...", tone: "busy" };
  if (busy === "checking" || s.check.state === "checking") return { label: "Checking...", tone: "busy" };
  if (s.demo) return { label: "Sample server", tone: "neutral", detail: "simulated" };
  if (isExpired(s, now)) return { label: "Invitation expired", tone: "warn" };
  switch (s.check.state) {
    case "online":
      return checked(s, now, { label: "Online", tone: "ok", detail: s.check.latencyMs != null ? formatMs(s.check.latencyMs) : undefined }, "Was online");
    case "offline":
      return checked(s, now, { label: "Game server offline", tone: "warn" });
    case "unreachable":
      return checked(s, now, { label: "No response", tone: "warn", help: NO_RESPONSE_HELP });
    case "network_error":
      return checked(s, now, { label: "No connection to the relay", tone: "warn", help: NETWORK_HELP });
    case "failed":
      return checked(s, now, { label: "Could not check", tone: "warn", help: s.check.message });
    case "unknown":
      if (s.check.message === "Agent online, game status unknown") {
        return checked(s, now, { label: "Host online, game status unknown", tone: "neutral", help: UNKNOWN_HELP });
      }
  }
  return { label: "Not checked", tone: "neutral", canCheck: true };
}

/** Connection states that show the expanded panel under a card. */
export function hasPanel(s: ServerView, busy?: BusyKind, now: number = Date.now()): boolean {
  if (busy === "joining" || ["connecting", "connected", "reconnecting", "unreachable", "error"].includes(s.connection.state)) return true;
  return !s.demo && isExpired(s, now);
}
