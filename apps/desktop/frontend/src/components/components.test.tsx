import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { createMockBackend } from "../lib/mockBackend";
import { type GameLinkStore, useStore } from "../lib/store";
import { conn, renderApp, sv } from "../test/utils";
import { ConnectionPanel } from "./ConnectionPanel";
import { ServerCard } from "./ServerCard";
import { ServerList, useServerList } from "./ServerList";
import { StatusIndicator } from "./StatusIndicator";

const noop = () => {};
const handlers = { onJoin: noop, onDisconnect: noop, onCheck: noop, onLaunch: noop, onKeepTrying: noop, onOpenRequests: noop, onImport: noop };

describe("StatusIndicator", () => {
  it.each([
    ["idle", "Ready"],
    ["connecting", "Connecting"],
    ["connected", "Connected"],
    ["problem", "Problem"],
  ])("shows %s as %s", (status, label) => {
    render(<StatusIndicator status={status} />);
    expect(screen.getByRole("status")).toHaveTextContent(label);
  });

  it("falls back to Ready for unknown values instead of showing a green dot", () => {
    render(<StatusIndicator status="online" />);
    expect(screen.getByRole("status")).toHaveTextContent("Ready");
  });
});

function TestServerList() {
  return <ServerList list={useServerList()} />;
}

describe("ServerList", () => {
  it("shows the installed game icon and falls back if it cannot be displayed", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const src = "data:image/png;base64,AA==";
    let finishIcons!: (icons: Record<string, string>) => void;
    vi.spyOn(backend, "gameIcons").mockReturnValue(new Promise((resolve) => { finishIcons = resolve; }));
    vi.spyOn(backend, "servers").mockResolvedValue([sv({ game: "factorio" })]);
    renderApp(<TestServerList />, { backend });

    const card = await screen.findByRole("article", { name: "Test Server" });
    const tile = within(card).getByRole("img", { name: "Factorio" });
    expect(tile.querySelector("svg")).toBeInTheDocument();
    finishIcons({ factorio: src });
    await waitFor(() => expect(tile.querySelector("img")).toHaveAttribute("src", src));
    fireEvent.error(tile.querySelector("img")!);
    expect(tile.querySelector("img")).toBeNull();
    expect(tile.querySelector("svg")).toBeInTheDocument();
  });

  it("drops a game's icon when its executable changes and the new lookup fails", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const src = "data:image/png;base64,AA==";
    const icons = vi.spyOn(backend, "gameIcons").mockResolvedValue({ factorio: src });
    vi.spyOn(backend, "servers").mockResolvedValue([sv({ game: "factorio" })]);
    let store!: GameLinkStore;
    function Grab() {
      store = useStore();
      return null;
    }
    renderApp(<><Grab /><TestServerList /></>, { backend });

    const card = await screen.findByRole("article", { name: "Test Server" });
    const tile = within(card).getByRole("img", { name: "Factorio" });
    await waitFor(() => expect(tile.querySelector("img")).toHaveAttribute("src", src));
    icons.mockRejectedValue(new Error("lookup failed"));
    await act(() => store.setExecutable("factorio", "/games/other/bin/x64/factorio"));
    await waitFor(() => expect(tile.querySelector("img")).toBeNull());
    expect(tile.querySelector("svg")).toBeInTheDocument();
  });
});

describe("ServerCard", () => {
  it("disconnected and not checked: shows Not checked, a Check action and an enabled Join", async () => {
    const onJoin = vi.fn();
    const onCheck = vi.fn();
    const { user } = renderApp(<ServerCard server={sv()} {...handlers} onJoin={onJoin} onCheck={onCheck} />);
    expect(screen.getByText("Not checked")).toBeInTheDocument();
    const join = screen.getByRole("button", { name: "Join" });
    expect(join).toBeEnabled();
    await user.click(join);
    expect(onJoin).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("button", { name: "Check" }));
    expect(onCheck).toHaveBeenCalledTimes(1);
  });

  it("a launchable game gets Play (join and start) plus Join only; demo servers keep plain Join", async () => {
    const onJoin = vi.fn();
    const onPlay = vi.fn();
    const { user, unmount } = renderApp(<ServerCard server={sv({ hasExecutable: true })} {...handlers} onJoin={onJoin} onPlay={onPlay} />);
    await user.click(screen.getByRole("button", { name: "Play" }));
    expect(onPlay).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("button", { name: "Join only" }));
    expect(onJoin).toHaveBeenCalledTimes(1);
    unmount();

    renderApp(<ServerCard server={sv({ hasExecutable: true, demo: true })} {...handlers} onPlay={onPlay} />);
    expect(screen.queryByRole("button", { name: "Play" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Join" })).toBeInTheDocument();
  });

  it("online with a measured latency shows the milliseconds", () => {
    renderApp(<ServerCard server={sv({ check: { state: "online", latencyMs: 42.4, checkedAt: new Date().toISOString() } })} {...handlers} />);
    expect(screen.getByText("Online")).toBeInTheDocument();
    expect(screen.getByText("42 ms · checked just now")).toBeInTheDocument();
  });

  it("online without a latency does not invent one", () => {
    renderApp(<ServerCard server={sv({ check: { state: "online", latencyMs: null } })} {...handlers} />);
    expect(screen.getByText("Online")).toBeInTheDocument();
    expect(screen.queryByText(/\bms\b/)).not.toBeInTheDocument();
  });

  it("checking shows Checking...", () => {
    renderApp(<ServerCard server={sv({ check: { state: "checking" } })} {...handlers} />);
    expect(screen.getByText("Checking...")).toBeInTheDocument();
  });

  it("connecting can be cancelled, also before the backend reports it", async () => {
    const onDisconnect = vi.fn();
    const { user, unmount } = renderApp(<ServerCard server={sv({ connection: { state: "connecting" } })} {...handlers} onDisconnect={onDisconnect} />);
    expect(screen.getByText("Connecting...")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Join" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onDisconnect).toHaveBeenCalledOnce();
    // The second half of a double click on Join.
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }), { detail: 2 });
    expect(onDisconnect).toHaveBeenCalledOnce();
    unmount();
    renderApp(<ServerCard server={sv()} busy="joining" {...handlers} />);
    expect(screen.getByRole("button", { name: "Cancel" })).toBeEnabled();
  });

  it("connected shows the local address, Copy Address and Disconnect", async () => {
    const onDisconnect = vi.fn();
    const { user } = renderApp(
      <ServerCard
        server={sv({ connection: { state: "connected", localAddr: "127.0.0.1:25565", localPort: 25565, path: "direct", latencyMs: 34 } })}
        {...handlers}
        onDisconnect={onDisconnect}
      />,
    );
    expect(screen.getByText("127.0.0.1:25565")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Copy Address" })).toBeInTheDocument();
    expect(screen.getByText("Direct connection")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Disconnect" }));
    expect(onDisconnect).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["yes", "Connected"],
    ["no", "Game server offline"],
    ["unknown", "Connected, game status unknown"],
  ])("live reachability %s is shown as %s", (gameReachable, label) => {
    const { rerender } = renderApp(<ServerCard server={sv({ connection: { state: "connected", gameReachable } })} {...handlers} />);
    expect(screen.getByText(label)).toBeInTheDocument();
    // Status callbacks replace the live reachability fact while the tunnel stays connected.
    rerender(<ServerCard server={sv({ connection: { state: "connected", gameReachable: "yes" } })} {...handlers} />);
    expect(screen.getByText("Connected")).toBeInTheDocument();
  });

  it("copies the local address to the clipboard and confirms", async () => {
    const { user } = renderApp(<ServerCard server={sv({ connection: { state: "connected", localAddr: "127.0.0.1:25565", localPort: 25565 } })} {...handlers} />);
    const write = vi.spyOn(navigator.clipboard, "writeText");
    await user.click(screen.getByRole("button", { name: "Copy Address" }));
    expect(write).toHaveBeenCalledWith("127.0.0.1:25565");
    expect(await screen.findByRole("button", { name: "Copied" })).toBeInTheDocument();
  });

  it("no response explains the likely causes and offers every next step", async () => {
    const onJoin = vi.fn();
    const onKeepTrying = vi.fn();
    const onOpenRequests = vi.fn();
    const { user } = renderApp(
      <ServerCard server={sv({ connection: { state: "unreachable", message: "No response" } })} {...handlers} onJoin={onJoin} onKeepTrying={onKeepTrying} onOpenRequests={onOpenRequests} />,
    );
    expect(screen.getByText(/host has not approved you yet, or the server is offline/i)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(onJoin).toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Keep trying" }));
    expect(onKeepTrying).toHaveBeenCalled();
    const write = vi.spyOn(navigator.clipboard, "writeText");
    await user.click(await screen.findByRole("button", { name: "Copy your key" }));
    expect(write).toHaveBeenCalledWith(expect.stringMatching(/^nodekey:/));
    await user.click(screen.getByRole("button", { name: "Open People" }));
    expect(onOpenRequests).toHaveBeenCalled();
  });

  it.each(["connecting", "unreachable"])("keeps one calm message while it keeps trying (%s)", async (state) => {
    const onDisconnect = vi.fn();
    const keepTryingUntil = new Date(Date.now() + 240_000).toISOString();
    const { user } = renderApp(<ServerCard server={sv({ connection: { state, keepTryingUntil } })} {...handlers} onDisconnect={onDisconnect} />);
    expect(screen.getByText("Waiting for an answer")).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent(/keeps trying until .* and connects as soon as the server answers/);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Stop trying" }));
    expect(onDisconnect).toHaveBeenCalledOnce();
  });

  it("a lost connection says that it comes back by itself and does not mention approval", () => {
    renderApp(<ServerCard server={sv({ connection: { state: "unreachable", retrying: true } })} {...handlers} />);
    expect(screen.getByRole("alert")).toHaveTextContent(/First check your own internet connection.*GameLink keeps trying and reconnects by itself/);
    expect(screen.getByRole("alert")).not.toHaveTextContent(/approve/);
    expect(screen.getByRole("button", { name: "Disconnect" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Try again" })).not.toBeInTheDocument();
  });

  it.each([
    ["by its date", { expiresAt: "2026-01-01T00:00:00Z" }],
    ["by the last check", { check: { state: "expired" } }],
  ])("an expired invitation, known %s, asks for a new one", async (_how, over) => {
    const onImport = vi.fn();
    const { user } = renderApp(<ServerCard server={sv(over)} {...handlers} onImport={onImport} />);
    expect(screen.getAllByText("Invitation expired")).toHaveLength(2);
    expect(screen.getByRole("alert")).toHaveTextContent("Ask the host for a new one");
    expect(screen.queryByRole("button", { name: "Join" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Import invitation" }));
    expect(onImport).toHaveBeenCalledOnce();
  });

  it("error shows the backend message", () => {
    renderApp(<ServerCard server={sv({ connection: { state: "error", message: "Relay handshake failed" } })} {...handlers} />);
    expect(screen.getByText("Relay handshake failed")).toBeInTheDocument();
  });

  it("an unreachable check says No response and explains why in a tooltip", () => {
    renderApp(<ServerCard server={sv({ check: { state: "unreachable" } })} {...handlers} />);
    expect(screen.getByText("No response")).toBeInTheDocument();
    expect(screen.getByRole("img", { name: /cannot tell which/i })).toBeInTheDocument();
  });

  it("demo servers carry a Demo tag and no Check action", () => {
    renderApp(<ServerCard server={sv({ demo: true, name: "Demo: Survival World", check: { message: "Demo servers are not real" } })} {...handlers} />);
    expect(screen.getByText("Demo")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Check" })).not.toBeInTheDocument();
  });

  it("never renders a player count", () => {
    const states = [
      sv({ check: { state: "online", latencyMs: 20 } }),
      sv({ connection: { state: "connected", localAddr: "127.0.0.1:25565", localPort: 25565, latencyMs: 20, path: "direct" } }),
      sv({ connection: { state: "unreachable" } }),
      sv({ demo: true }),
    ];
    for (const s of states) {
      const { container, unmount } = renderApp(<ServerCard server={s} {...handlers} />);
      expect(container.textContent ?? "").not.toMatch(/\bplayers?\b/i);
      unmount();
    }
  });

  it("manage mode exposes Edit, Diagnostics, Remove behind the details toggle", async () => {
    const onRemove = vi.fn();
    const { user } = renderApp(<ServerCard server={sv()} {...handlers} manage={{ onEdit: noop, onDiagnostics: noop, onRemove }} />);
    expect(screen.queryByRole("button", { name: "Remove" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /show details/i }));
    expect(screen.getByText(/tunnel port 25565/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Remove" }));
    expect(onRemove).toHaveBeenCalled();
  });
});

describe("ConnectionPanel", () => {
  const connected = (over = {}) => sv({ connection: { state: "connected", localAddr: "127.0.0.1:34197", localPort: 34197, path: "relay", ...over } });

  it("warns when the game server is not accepting connections", () => {
    renderApp(<ConnectionPanel server={connected({ gameReachable: "no" })} />);
    expect(screen.getByText(/connected to the host, but the game server is not running. Ask the host to start it/)).toBeInTheDocument();
  });

  it("warns about dropped oversized UDP packets and states the limit", () => {
    renderApp(<ConnectionPanel server={connected({ oversizeDrops: 3 })} />);
    const note = screen.getByText(/3 oversized UDP packets were dropped/);
    expect(note).toHaveTextContent("1232 bytes");
  });

  it("explains a port fallback", () => {
    renderApp(<ConnectionPanel server={{ ...connected({ portFallback: true, localPort: 34198, localAddr: "127.0.0.1:34198" }), stablePort: 25565 }} />);
    expect(screen.getByText(/Stable port 25565 was unavailable. Using temporary port 34198/)).toBeVisible();
    expect(screen.getByRole("button", { name: "Copy Address" })).toBeVisible();
  });

  it("keeps the synced Minecraft entry during a port fallback", () => {
    const server = { ...connected({ portFallback: true, localPort: 34198, localAddr: "127.0.0.1:34198" }), stablePort: 25565, minecraftListed: true };
    renderApp(<ConnectionPanel server={server} />);
    expect(screen.getByText(/Using temporary port 34198/)).toBeVisible();
    expect(screen.getByText(`In Minecraft Multiplayer, select “${server.name} (GameLink)”.`)).toBeVisible();
  });

  it("guides Minecraft players to the saved entry with the address collapsed", () => {
    const server = { ...connected(), minecraftListed: true };
    renderApp(<ConnectionPanel server={server} />);
    expect(screen.getByText(`In Minecraft Multiplayer, select “${server.name} (GameLink)”.`)).toBeVisible();
    expect(screen.getByText("Show local address").closest("details")).not.toHaveAttribute("open");
  });

  it("shows path and latency only when known", () => {
    const { unmount } = renderApp(<ConnectionPanel server={connected({ path: "unknown", latencyMs: null })} />);
    expect(screen.getByText("Path not measured")).toBeInTheDocument();
    expect(screen.queryByText(/\bms\b/)).not.toBeInTheDocument();
    unmount();
    renderApp(<ConnectionPanel server={connected({ path: "relay", latencyMs: 71 })} />);
    expect(screen.getByText("Relayed")).toBeInTheDocument();
    expect(screen.getByText("71 ms")).toBeInTheDocument();
  });

  it("shows no warnings on a healthy connection", () => {
    renderApp(<ConnectionPanel server={connected({ gameReachable: "yes" })} />);
    expect(screen.queryByText(/connected to the host/)).not.toBeInTheDocument();
    expect(screen.queryByText(/oversized/)).not.toBeInTheDocument();
  });

  it("warns about a silent game only if it normally answers", () => {
    const silent = { ...connected({ gameReachable: "unknown" }) };
    const { unmount } = renderApp(<ConnectionPanel server={{ ...silent, game: "custom" }} />);
    const hint = screen.getByText(/does not tell GameLink whether it is running, so just try to join/);
    expect(hint.closest(".border-warn\\/25")).toBeNull();
    unmount();
    renderApp(<ConnectionPanel server={{ ...silent, game: "factorio" }} />);
    expect(screen.getByText(/the game has not answered yet/).closest(".border-warn\\/25")).not.toBeNull();
  });

  it("Launch Game only appears when an executable is configured", async () => {
    const onLaunch = vi.fn();
    const { unmount } = renderApp(<ConnectionPanel server={connected()} onLaunch={onLaunch} />);
    expect(screen.queryByRole("button", { name: "Launch Game" })).not.toBeInTheDocument();
    unmount();
    const r = renderApp(<ConnectionPanel server={{ ...connected(), hasExecutable: true }} onLaunch={onLaunch} />);
    await r.user.click(screen.getByRole("button", { name: "Launch Game" }));
    expect(onLaunch).toHaveBeenCalled();
  });

  it("reconnecting shows a calm Reconnecting... message", () => {
    renderApp(<ConnectionPanel server={sv({ connection: conn({ state: "reconnecting", localAddr: "127.0.0.1:25565" }) })} />);
    const status = screen.getByRole("status");
    expect(within(status).getByText(/Reconnecting\.\.\./)).toBeInTheDocument();
  });
});
