import { describe, expect, it } from "vitest";
import backendFields from "../test/backend-fields.json";
import { createMockBackend } from "./mockBackend";

/** Fields the interface does not use, so the mock leaves them out. */
const UNUSED = ["hostedGames.pending.attempts", "hostedGames.pending.firstSeen", "hostedGames.pending.game", "previewInvite.v"];

function fieldNames(value: unknown, path: string, names = new Set<string>()): Set<string> {
  if (Array.isArray(value)) for (const item of value) fieldNames(item, path, names);
  else if (value && typeof value === "object") {
    for (const [name, field] of Object.entries(value)) {
      names.add(`${path}.${name}`);
      if (name !== "gameExecutables" && name !== "gameLaunchArgs") fieldNames(field, `${path}.${name}`, names);
    }
  }
  return names;
}

describe("Mock backend", () => {
  // The other side of this test is in apps/desktop-tauri/src/host.rs.
  it("answers with the same fields as the real backend", async () => {
    const mock = createMockBackend({ delayMs: 0 });
    await mock.importInvite("glink1.survival-invite-0001", 0);
    const answers = {
      servers: await mock.servers(),
      overview: await mock.overview(),
      settings: await mock.settings(),
      hostedGames: await mock.hostedGames(),
      hostedActivity: await mock.hostedActivity(),
      previewInvite: await mock.previewInvite("glink1.survival-rotated-0002"),
    };
    for (const [method, answer] of Object.entries(answers)) {
      const real = backendFields[method as keyof typeof backendFields];
      expect([...fieldNames(answer, method)].sort()).toEqual(real.filter((name) => !UNUSED.includes(name)).sort());
    }
  });

  it("refuses what the real backend refuses", async () => {
    const mock = createMockBackend({ delayMs: 0, joinMs: 0 });
    mock.patchServer("mock-survival", { connection: { ...(await mock.servers())[0].connection, state: "reconnecting" } });
    await expect(mock.join("mock-survival")).rejects.toThrow("already connecting or connected");
    await mock.configureHost("https://one.example", "token");
    await expect(mock.configureHost("https://two.example", "")).rejects.toThrow("administrator token");
    await expect(mock.configureHost("https://one.example", "")).resolves.toMatchObject({ configured: true });
    expect((await mock.check("mock-survival")).state).not.toBe("checking");
  });
});
