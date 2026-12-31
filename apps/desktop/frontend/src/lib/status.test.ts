import { describe, expect, it } from "vitest";
import { sv } from "../test/utils";
import { serverStatus } from "./status";

const now = Date.parse("2026-06-01T12:00:00Z");
const ago = (minutes: number) => new Date(now - minutes * 60_000).toISOString();
const status = (state: string, minutes: number, over = {}) =>
  serverStatus(sv({ check: { state, latencyMs: 28, checkedAt: ago(minutes), ...over } }), undefined, now);

describe("serverStatus", () => {
  it("keeps the age with a check result and stops claiming it after ten minutes", () => {
    expect(status("online", 3)).toEqual({ label: "Online", tone: "ok", detail: "28 ms · checked 3m ago", canCheck: true });
    expect(status("online", 120)).toEqual({ label: "Was online", tone: "neutral", detail: "checked 2h ago", canCheck: true });
    expect(status("offline", 120)).toMatchObject({ label: "Game server offline", tone: "neutral", detail: "checked 2h ago" });
  });

  it.each(["online", "offline", "unreachable", "network_error", "failed", "unknown"])("offers Check when the last result was %s", (state) => {
    expect(status(state, 1).canCheck).toBe(true);
  });

  it("says what a check found out, and never more", () => {
    expect(status("network_error", 1)).toMatchObject({ label: "No connection to the relay", help: expect.stringContaining("internet connection") });
    expect(status("failed", 1, { message: "Relay host is private" })).toMatchObject({ label: "Could not check", help: "Relay host is private" });
    expect(status("unknown", 1, { message: "Agent online, game status unknown" })).toMatchObject({ label: "Host online, game status unknown", tone: "neutral" });
    // The backend uses this time for "never".
    expect(status("unknown", 1, { message: "Not checked yet", checkedAt: "0001-01-01T00:00:00Z" })).toEqual({ label: "Not checked", tone: "neutral", canCheck: true });
  });

  it("shows an invitation as expired from the moment it ends", () => {
    const server = sv({ expiresAt: ago(0), check: { state: "online", checkedAt: ago(1) } });
    expect(serverStatus(server, undefined, now - 1).label).toBe("Online");
    expect(serverStatus(server, undefined, now)).toEqual({ label: "Invitation expired", tone: "warn" });
    const connected = { ...server, connection: { ...server.connection, state: "connected", gameReachable: "yes" } };
    expect(serverStatus(connected, undefined, now).label).toBe("Connected");
  });
});
