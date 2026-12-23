import { afterEach, describe, expect, it, vi } from "vitest";
import { conn } from "../test/utils";
import { createMockBackend } from "./mockBackend";
import { GameLinkStore } from "./store";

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
