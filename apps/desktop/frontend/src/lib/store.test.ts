import { afterEach, describe, expect, it, vi } from "vitest";
import { conn } from "../test/utils";
import { createMockBackend } from "./mockBackend";
import { GameLinkStore } from "./store";
import { toast } from "./toast";

function setup() {
  const backend = createMockBackend({ delayMs: 0, joinMs: 0 });
  const copy = vi.spyOn(backend, "copyText");
  const store = new GameLinkStore(backend);
  const stop = store.start();
  return { backend, store, copy, stop };
}

const settle = () => vi.waitFor(() => new Promise((r) => setTimeout(r, 5)));

/** jsdom never hides the document, so say what the window would report. */
function setHidden(hidden: boolean) {
  vi.spyOn(document, "hidden", "get").mockReturnValue(hidden);
  document.dispatchEvent(new Event("visibilitychange"));
}

describe("While the window is hidden", () => {
  let stop: (() => void) | undefined;
  afterEach(() => stop?.());

  it("leaves the server list alone and catches up once when it is shown", async () => {
    const t = setup();
    stop = t.stop;
    await vi.waitFor(() => expect(t.store.getState().ready).toBe(true));
    const servers = vi.spyOn(t.backend, "servers");
    setHidden(true);
    t.backend.patchServer("mock-survival", { name: "Renamed" });
    await settle();
    expect(servers).not.toHaveBeenCalled();
    setHidden(false);
    await vi.waitFor(() => expect(t.store.getState().servers.find((s) => s.id === "mock-survival")?.name).toBe("Renamed"));
    expect(servers).toHaveBeenCalledOnce();
    setHidden(true);
    setHidden(false);
    await settle();
    expect(servers).toHaveBeenCalledOnce();
  });

  it("still starts the game that Play was pressed for", async () => {
    const t = setup();
    stop = t.stop;
    await vi.waitFor(() => expect(t.store.getState().ready).toBe(true));
    await t.store.play("mock-bedrock");
    setHidden(true);
    t.backend.patchServer("mock-bedrock", { connection: conn({ state: "connected", localPort: 19132 }) });
    await vi.waitFor(() => expect(t.backend.launches).toHaveLength(1));
  });
});

it("renders nothing for a refresh that changed nothing", async () => {
  const t = setup();
  await vi.waitFor(() => expect(t.store.getState().ready).toBe(true));
  await settle();
  const listener = vi.fn();
  t.store.subscribe(listener);
  await t.store.refreshServers();
  expect(listener).not.toHaveBeenCalled();
  t.stop();
});

describe("Play (one-click join and launch)", () => {
  let stop: (() => void) | undefined;
  afterEach(() => stop?.());

  it("joins, then starts the game once connected, and copies the address when the game cannot be told", async () => {
    const t = setup();
    stop = t.stop;
    await t.store.loadAll();
    await t.store.play("mock-survival");
    await vi.waitFor(() => expect(t.backend.launches).toHaveLength(1));
    // Minecraft's own launcher takes no server argument: started plainly, address copied.
    expect(t.backend.launches[0]).toEqual({ id: "mock-survival", target: "C:\\Games\\Minecraft\\Minecraft Launcher.exe" });
    expect(t.copy).toHaveBeenCalledWith("127.0.0.1:25565");
  });

  it("shows the saved Minecraft entry and leaves the clipboard alone", async () => {
    const t = setup();
    stop = t.stop;
    vi.spyOn(t.backend, "launchGame").mockResolvedValue({
      autoConnect: false,
      address: "127.0.0.1:25565",
      minecraftEntry: "Friends Survival (GameLink)",
    });
    await t.store.loadAll();
    await t.store.launch("mock-survival");
    expect(t.copy).not.toHaveBeenCalled();
  });

  it("waits through a failed attempt, launches after Retry connects, and never relaunches on reconnect", async () => {
    const t = setup();
    stop = t.stop;
    await t.store.loadAll();
    // The sample Bedrock server never answers.
    await t.store.play("mock-bedrock");
    await vi.waitFor(() => expect(t.store.getState().servers.find((s) => s.id === "mock-bedrock")?.connection.state).toBe("unreachable"));
    expect(t.backend.launches).toHaveLength(0);
    expect(t.store.isPlayPending("mock-bedrock")).toBe(true);

    // Retry connects this time.
    t.backend.patchServer("mock-bedrock", { connection: conn({ state: "connected", localAddr: "127.0.0.1:19133", localPort: 19133 }) });
    await vi.waitFor(() => expect(t.backend.launches).toHaveLength(1));
    expect(t.backend.launches[0].target).toBe("minecraft://connect?serverUrl=127.0.0.1&serverPort=19133");
    expect(t.copy).not.toHaveBeenCalled();

    t.backend.patchServer("mock-bedrock", { connection: conn({ state: "reconnecting", localPort: 19133 }) });
    t.backend.patchServer("mock-bedrock", { connection: conn({ state: "connected", localPort: 19133 }) });
    await settle();
    expect(t.backend.launches).toHaveLength(1);
  });

  it("Disconnect cancels a pending Play", async () => {
    const t = setup();
    stop = t.stop;
    await t.store.loadAll();
    await t.store.play("mock-bedrock");
    await t.store.disconnect("mock-bedrock");
    expect(t.store.isPlayPending("mock-bedrock")).toBe(false);
    t.backend.patchServer("mock-bedrock", { connection: conn({ state: "connected", localPort: 19132 }) });
    await settle();
    expect(t.backend.launches).toHaveLength(0);
  });

  it("plain Join never starts the game", async () => {
    const t = setup();
    stop = t.stop;
    await t.store.loadAll();
    await t.store.join("mock-survival");
    await vi.waitFor(() => expect(t.store.getState().servers.find((s) => s.id === "mock-survival")?.connection.state).toBe("connected"));
    await settle();
    expect(t.backend.launches).toHaveLength(0);
  });
});

describe("Settings that are changed while others are being saved", () => {
  it("takes back only the refused change", async () => {
    const t = setup();
    await vi.waitFor(() => expect(t.store.getState().ready).toBe(true));
    const save = t.backend.updateSettings.bind(t.backend);
    const update = vi.spyOn(t.backend, "updateSettings").mockImplementation(async (v) => {
      await new Promise((r) => setTimeout(r, 10));
      if (v.prismInstancesDir === "bad") throw new Error("use a full path to the Prism instances folder");
      return save(v);
    });
    const changes = [
      t.store.updateSettings({ prismInstancesDir: "bad" }),
      t.store.updateSettings({ autoReconnect: false }),
      t.store.setExecutable("factorio", "/games/factorio"),
      t.store.setExecutable("custom", "/games/other"),
    ];
    // Everything shows at once, before anything is saved.
    expect(t.store.getState().settings).toMatchObject({ prismInstancesDir: "bad", autoReconnect: false });
    expect(await Promise.all(changes)).toEqual([false, true, true, true]);
    await settle();
    const saved = await t.backend.settings();
    expect(saved).toMatchObject({ prismInstancesDir: "", autoReconnect: false });
    expect(saved.gameExecutables).toMatchObject({ factorio: "/games/factorio", custom: "/games/other" });
    expect(t.store.getState().settings).toEqual(saved);
    expect(update).toHaveBeenCalledTimes(4);
    t.stop();
  });
});

describe("Connection attempts", () => {
  it("Cancel stops an attempt that the backend has not accepted yet", async () => {
    const t = setup();
    await vi.waitFor(() => expect(t.store.getState().ready).toBe(true));
    const calls: string[] = [];
    let accept!: () => void;
    vi.spyOn(t.backend, "join").mockImplementation(() => new Promise((resolve) => { accept = () => { calls.push("join"); resolve(); }; }));
    vi.spyOn(t.backend, "disconnect").mockImplementation(async () => { calls.push("disconnect"); });
    const joining = t.store.play("mock-survival");
    const cancelling = t.store.disconnect("mock-survival");
    await settle();
    expect(calls).toEqual([]);
    accept();
    await Promise.all([joining, cancelling]);
    expect(calls).toEqual(["join", "disconnect"]);
    expect(t.store.isPlayPending("mock-survival")).toBe(false);
    t.stop();
  });

  it("Keep trying still starts the game that Play was pressed for", async () => {
    const t = setup();
    await vi.waitFor(() => expect(t.store.getState().ready).toBe(true));
    const bedrock = () => t.store.getState().servers.find((s) => s.id === "mock-bedrock")!.connection;
    await t.store.play("mock-bedrock");
    await vi.waitFor(() => expect(bedrock().state).toBe("unreachable"));
    await t.store.keepTrying("mock-bedrock");
    await vi.waitFor(() => expect(bedrock().keepTryingUntil).toBeTruthy());
    t.backend.patchServer("mock-bedrock", { connection: conn({ state: "connected", localPort: 19132 }) });
    await vi.waitFor(() => expect(t.backend.launches).toHaveLength(1));
    t.stop();
  });

  it("says why a check was skipped", async () => {
    const t = setup();
    await vi.waitFor(() => expect(t.store.getState().ready).toBe(true));
    const info = vi.spyOn(toast, "info");
    vi.spyOn(t.backend, "check").mockResolvedValue({ state: "unknown", message: "", latencyMs: null, path: "", checkedAt: "", skipped: "not now" });
    vi.spyOn(t.backend, "checkAll").mockResolvedValue("not all of them");
    await t.store.check("mock-survival");
    await t.store.checkAll();
    expect(info.mock.calls).toEqual([["not now"], ["not all of them"]]);
    t.stop();
  });
});
