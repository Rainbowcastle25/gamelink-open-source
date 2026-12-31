import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import App from "../App";
import { Toaster } from "../components/Toaster";
import { Type } from "../lib/types";
import { createMockBackend } from "../lib/mockBackend";
import { renderApp } from "../test/utils";
import { DashboardScreen } from "./DashboardScreen";
import { HostScreen } from "./HostScreen";
import { ServersScreen } from "./ServersScreen";
import { LocalHostScreen } from "./LocalHostScreen";
import { PeopleScreen } from "./PeopleScreen";

describe("Host on this PC", () => {
  it("shares a detected world, offers native copy and stops discovery on leaving", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const share = vi.spyOn(backend, "shareLanWorld");
    const copy = vi.spyOn(backend, "copyHostedInvitation");
    const stop = vi.spyOn(backend, "stopLanScan");
    const { user, unmount, container } = renderApp(<LocalHostScreen />, { backend });

    expect(await screen.findByText("Share “Demo: LAN Cabin”?")).toBeInTheDocument();
    expect(share).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Share world" }));
    await screen.findByRole("heading", { name: "Demo: LAN Cabin" });
    expect(share).toHaveBeenCalledWith({ name: "Demo: LAN Cabin", port: 51734 });
    await user.click(screen.getByRole("button", { name: "Copy invitation" }));
    await waitFor(() => expect(copy).toHaveBeenCalledWith("demo-hosted-1"));
    expect(await screen.findByText("Invitation copied. Share it privately.")).toBeInTheDocument();
    expect(container).not.toHaveTextContent("GameLink demo invitation (example only)");
    unmount();
    expect(stop).toHaveBeenCalledOnce();
  });

  it("offers the same hosted game for a reopened world on a different port", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const before = await backend.shareLanWorld({ name: "Demo: LAN Cabin", port: 51000 });
    const { user } = renderApp(<LocalHostScreen />, { backend });
    await user.click(await screen.findByRole("button", { name: "Update LAN port" }));
    await waitFor(async () => {
      const hosted = (await backend.hostedGames()).filter((game) => game.lan);
      expect(hosted).toMatchObject([{ id: before.id, port: 51734 }]);
    });
  });

  it("shows a closed shared LAN world as paused on Host and People", async () => {
    const backend = createMockBackend({ delayMs: 0, seed: false });
    const detail = "World closed or not announced; sharing resumes if it reopens on the same port";
    vi.spyOn(backend, "hostedGames").mockResolvedValue([{
      id: "demo-hosted-lan", game: Type.MinecraftJava, name: "Demo: Closed Cabin", port: 51000,
      lan: true, enabled: true, paused: true, state: "inactive", detail, approved: [], pending: [],
    }]);
    const host = renderApp(<LocalHostScreen />, { backend });
    const card = (await screen.findByRole("heading", { name: "Demo: Closed Cabin" })).closest("li")!;
    expect(card).toHaveTextContent("Sharing paused");
    expect(card).toHaveTextContent(detail);
    expect(within(card).getByRole("button", { name: "Stop sharing" })).toBeInTheDocument();
    host.unmount();
    renderApp(<PeopleScreen />, { backend });
    expect(await screen.findByRole("article", { name: "Demo: Closed Cabin" })).toHaveTextContent("Sharing paused");
  });

  it("creates a manual server when multicast is unavailable", async () => {
    const backend = createMockBackend({ delayMs: 0, seed: false });
    vi.spyOn(backend, "scanLanWorlds").mockRejectedValue("Could not join multicast");
    const create = vi.spyOn(backend, "createHostedGame");
    const { user } = renderApp(<LocalHostScreen />, { backend });

    expect(await screen.findByRole("alert")).toHaveTextContent("You can enter the port below.");
    await user.type(screen.getByLabelText("Server name"), "Weekend Bedrock");
    await user.selectOptions(screen.getByLabelText("Game"), "minecraft-bedrock");
    expect(screen.getByLabelText("Local port")).toHaveValue(19132);
    await user.clear(screen.getByLabelText("Local port"));
    await user.type(screen.getByLabelText("Local port"), "19000");
    await user.click(screen.getByRole("button", { name: "Host server" }));
    expect(await screen.findByRole("heading", { name: "Weekend Bedrock" })).toBeInTheDocument();
    expect(create).toHaveBeenCalledWith({ name: "Weekend Bedrock", game: "minecraft-bedrock", port: 19000 });
  });
});

describe("Someone is waiting for approval", () => {
  it("shows on the hosted game, on Host and on People, and every one leads there", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const user = userEvent.setup();
    render(<App backend={backend} />);
    const nav = within(screen.getByRole("navigation", { name: "Main" }));
    expect(await nav.findByRole("button", { name: "People, 1 join request" })).toBeInTheDocument();
    for (const page of ["Dashboard", "Host"]) {
      await user.click(nav.getByRole("button", { name: page }));
      const review = await screen.findByRole("button", { name: "Review join requests for Demo: Factory" });
      expect(screen.getByText("1 join request")).toBeInTheDocument();
      await user.click(review);
      expect(screen.getByRole("heading", { level: 1, name: "People" })).toBeInTheDocument();
    }
    await user.click(await screen.findByRole("button", { name: "Dismiss" }));
    expect(await nav.findByRole("button", { name: "People" })).toBeInTheDocument();
    await user.click(nav.getByRole("button", { name: "Host" }));
    await screen.findByRole("heading", { name: "Demo: Factory" });
    expect(screen.queryByText(/join request/)).not.toBeInTheDocument();
  });
});

describe("Hosting problems the host can fix", () => {
  it("warns about a silent port and still shares the game", async () => {
    const backend = createMockBackend({ delayMs: 0, seed: false });
    const { user } = renderApp(<LocalHostScreen />, { backend });
    await user.type(screen.getByLabelText("Server name"), "Cabin");
    await user.clear(screen.getByLabelText("Local port"));
    await user.type(screen.getByLabelText("Local port"), "25599");
    await user.click(screen.getByRole("button", { name: "Host server" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Nothing is answering on port 25599 yet. Start the game server");
    expect(await screen.findByRole("heading", { name: "Cabin" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Copy invitation" }));
    expect(await screen.findByText("Invitation copied. Share it privately.")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent("Nothing is answering on port 25599 yet");
  });

  it("says when a friend found the game not running, and forgets it later", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const [game] = await backend.hostedGames();
    const hosted = vi.spyOn(backend, "hostedGames");
    hosted.mockResolvedValue([{ ...game, dialFailed: new Date(Date.now() - 60_000).toISOString() }]);
    const recent = renderApp(<LocalHostScreen />, { backend });
    expect(await screen.findByText(/a friend’s GameLink reached this PC, but no game answered on port 34197/)).toBeInTheDocument();
    recent.unmount();
    hosted.mockResolvedValue([{ ...game, dialFailed: new Date(Date.now() - 3_600_000).toISOString() }]);
    renderApp(<LocalHostScreen />, { backend });
    await screen.findByRole("heading", { name: game.name });
    expect(screen.queryByText(/no game answered/)).not.toBeInTheDocument();
  });

  it("shows why removing a game failed inside the dialog", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    vi.spyOn(backend, "removeHostedGame").mockRejectedValueOnce(new Error("could not save the change"));
    const { user } = renderApp(<LocalHostScreen />, { backend });
    await user.click(await screen.findByRole("button", { name: "Remove" }));
    const dialog = screen.getByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: "Remove game" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("could not save the change");
    expect(screen.getAllByRole("alert")).toHaveLength(1);
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });
});

describe("Hosted game access", () => {
  it("shows labels, shortened keys and last connections, then revokes only after confirmation", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const revoke = vi.spyOn(backend, "revokeHostedDevice");
    const { user } = renderApp(<PeopleScreen />, { backend });
    const game = await screen.findByRole("article", { name: "Demo: Factory" });
    expect(game).toHaveTextContent("Demo: Alex · aaaaaaaaaaaa…");
    expect(game).toHaveTextContent("Last connected");
    expect(game.querySelector("time")).toHaveAttribute("datetime");
    expect(game).not.toHaveTextContent("a".repeat(64));
    await user.click(within(game).getByRole("button", { name: "Revoke Demo: Alex" }));
    expect(revoke).not.toHaveBeenCalled();
    await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Revoke device" }));
    expect(await within(game).findByText("No approved devices.")).toBeInTheDocument();
    expect(revoke).toHaveBeenCalledWith("demo-hosted-factory", "nodekey:" + "a".repeat(64));
  });

  it("requires explicit approval after reviewing a join request", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const approve = vi.spyOn(backend, "approveHostedRequest");
    const { user } = renderApp(<PeopleScreen />, { backend });
    await user.click(await screen.findByRole("button", { name: "Review request" }));
    const dialog = screen.getByRole("dialog", { name: "Approve a device for Demo: Factory" });
    const key = "nodekey:" + "b".repeat(64);
    expect(within(dialog).getByLabelText("Device public key")).toHaveValue(key);
    // A single-line field would cut the key off, and the host has to compare all of it.
    expect(within(dialog).getByLabelText("Device public key").tagName).toBe("TEXTAREA");
    expect(within(dialog).getByLabelText("Device public key")).toHaveAttribute("readonly");
    expect(approve).not.toHaveBeenCalled();
    await user.type(within(dialog).getByLabelText("Label (optional)"), "Demo: Morgan");
    await user.click(within(dialog).getByRole("button", { name: "Approve device" }));
    expect(await screen.findByText(/Demo: Morgan/)).toBeInTheDocument();
    expect(approve).toHaveBeenCalledWith("demo-hosted-factory", 1, "Demo: Morgan");
    expect(screen.queryByText("Incoming join requests")).not.toBeInTheDocument();
  });

  it("dismisses a join request without approving the device", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const dismiss = vi.spyOn(backend, "dismissHostedRequest");
    const approve = vi.spyOn(backend, "approveHostedRequest");
    const { user } = renderApp(<PeopleScreen />, { backend });
    const game = await screen.findByRole("article", { name: "Demo: Factory" });
    await user.click(within(game).getByRole("button", { name: "Dismiss" }));
    expect(await screen.findByText("Join request dismissed.")).toBeInTheDocument();
    expect(dismiss).toHaveBeenCalledWith("demo-hosted-factory", 1);
    expect(approve).not.toHaveBeenCalled();
    expect(within(game).queryByText("Incoming join requests")).not.toBeInTheDocument();
    expect(within(game).getAllByRole("button", { name: "Revoke Demo: Alex" })).toHaveLength(1);
  });

  it("copies the selected game's invitation via the native command", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const copy = vi.spyOn(backend, "copyHostedInvitation");
    const { user, container } = renderApp(<PeopleScreen />, { backend });
    await user.click(await screen.findByRole("button", { name: "Copy invitation" }));
    expect(await screen.findByText("Invitation copied. Share it privately.")).toBeInTheDocument();
    expect(copy).toHaveBeenCalledWith("demo-hosted-factory");
    expect(container).not.toHaveTextContent("GameLink demo invitation (example only)");
  });
});

describe.each([
  ["Dashboard", DashboardScreen],
  ["Servers", ServersScreen],
] as const)("%s hosted server cards", (_screen, Screen) => {
  it("copies the selected local and linked games and gives a saved game one card", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const factorioIcon = "data:image/png;base64,AA==";
    vi.spyOn(backend, "gameIcons").mockResolvedValue({ factorio: factorioIcon });
    const local = await backend.createHostedGame({ name: "Local Bedrock", game: Type.MinecraftBedrock, port: 19132 });
    await backend.configureHost("http://127.0.0.1:8467", "test");
    const snapshot = await backend.refreshHost();
    const linked = snapshot.games[1];
    await backend.importHostGame(linked.id, linked.serverFingerprint ?? "");
    const copyLocal = vi.spyOn(backend, "copyHostedInvitation");
    const copyLinked = vi.spyOn(backend, "copyLinkedInvitation");
    const { user } = renderApp(<><Screen /><Toaster /></>, { backend });

    const linkedCard = await screen.findByRole("article", { name: linked.name });
    await user.click(within(linkedCard).getByRole("button", { name: "Copy invitation" }));
    expect(await screen.findByText(`Invitation copied for ${linked.name}. Share it privately.`)).toBeInTheDocument();
    expect(copyLinked.mock.calls).toEqual([[linked.id, linked.serverFingerprint]]);
    expect(await navigator.clipboard.readText()).toBe(`GameLink demo invitation for ${linked.name} (example only)`);
    expect(within(linkedCard).getByRole("button", { name: "Join" })).toBeInTheDocument();
    expect(copyLocal).not.toHaveBeenCalled();

    const localCard = await screen.findByRole("article", { name: "Local Bedrock" });
    await user.click(within(localCard).getByRole("button", { name: "Copy invitation" }));
    expect(await screen.findByText("Invitation copied for Local Bedrock. Share it privately.")).toBeInTheDocument();
    expect(copyLocal.mock.calls).toEqual([[local.id]]);
    const factoryCard = await screen.findByRole("article", { name: "Demo: Factory" });
    const factoryTile = within(factoryCard).getByRole("img", { name: "Factorio" });
    await waitFor(() => expect(factoryTile.querySelector("img")).toHaveAttribute("src", factorioIcon));
    const guestCard = screen.getByRole("article", { name: "Friends Survival" });
    expect(within(guestCard).queryByRole("button", { name: "Copy invitation" })).not.toBeInTheDocument();
  });
});

it("puts hosting controls on the current saved entry when a linked game's tunnel settings change", async () => {
  const backend = createMockBackend({ delayMs: 0, seed: false });
  await backend.configureHost("http://127.0.0.1:8467", "test");
  const snapshot = await backend.refreshHost();
  const game = snapshot.games[0];
  const stale = await backend.importHostGame(game.id, game.serverFingerprint ?? "");
  game.port = 25570;
  vi.spyOn(backend, "hostStatus").mockResolvedValue(snapshot);
  vi.spyOn(backend, "servers").mockResolvedValue([
    { ...stale, name: "Old connection" },
    { ...stale, id: "current", port: game.port, name: "Current connection" },
  ]);
  renderApp(<ServersScreen />, { backend });

  const oldCard = await screen.findByRole("article", { name: "Old connection" });
  const newCard = await screen.findByRole("article", { name: "Current connection" });
  expect(await within(oldCard).findByText(/Saved connection settings are out of date/)).toBeInTheDocument();
  expect(within(oldCard).queryByRole("button", { name: "Copy invitation" })).not.toBeInTheDocument();
  expect(within(newCard).getByRole("button", { name: "Copy invitation" })).toBeInTheDocument();
  expect(screen.queryByRole("article", { name: game.name })).not.toBeInTheDocument();
});

it("retries loading linked games when the host connection becomes available", async () => {
  const backend = createMockBackend({ delayMs: 0, seed: false });
  await backend.configureHost("http://127.0.0.1:8467", "test");
  const snapshot = await backend.refreshHost();
  vi.spyOn(backend, "hostStatus").mockRejectedValueOnce(new Error("HTTP transport request failed"));
  const { user } = renderApp(<ServersScreen />, { backend });

  expect(await screen.findByRole("alert")).toHaveTextContent("Could not load games on your linked node");
  await user.click(screen.getByRole("button", { name: "Retry linked node" }));
  const game = await screen.findByRole("article", { name: snapshot.games[0].name });
  expect(within(game).getByRole("button", { name: "Copy invitation" })).toBeInTheDocument();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("shows a LAN world on both screens after sharing and tracks pause, port changes and removal", async () => {
  const backend = createMockBackend({ delayMs: 0 });
  const copy = vi.spyOn(backend, "copyHostedInvitation");
  const scan = vi.spyOn(backend, "scanLanWorlds").mockResolvedValue([]);
  const share = vi.spyOn(backend, "shareLanWorld");
  const user = userEvent.setup();
  render(<App backend={backend} mock />);
  const nav = within(screen.getByRole("navigation", { name: "Main" }));
  const world = "Demo: LAN Cabin";
  const card = () => screen.findByRole("article", { name: world });

  await screen.findByRole("article", { name: "Friends Survival" });
  expect(screen.queryByRole("article", { name: world })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Share world" })).not.toBeInTheDocument();
  scan.mockResolvedValue([{ name: world, port: 51734 }]);
  const shareButton = await screen.findByRole("button", { name: "Share world" }, { timeout: 2500 });
  expect(share).not.toHaveBeenCalled();
  await user.click(shareButton);
  expect(await card()).toHaveTextContent("Hosted on this PC · Port 51734");
  expect(within(screen.getByRole("region", { name: "Servers" })).getByText("6")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Share world" })).not.toBeInTheDocument();

  for (const page of ["Dashboard", "Servers"]) {
    await user.click(nav.getByRole("button", { name: page }));
    const worldCard = await card();
    expect(worldCard).toHaveTextContent("Hosted on this PC · Port 51734");
    expect(within(worldCard).getByRole("button", { name: "Copy invitation" })).toBeInTheDocument();
  }
  await user.click(within(await card()).getByRole("button", { name: "Copy invitation" }));
  expect(await screen.findByText(`Invitation copied for ${world}. Share it privately.`)).toBeInTheDocument();
  expect(copy).toHaveBeenCalledWith("demo-hosted-1");

  await user.click(nav.getByRole("button", { name: "Host" }));
  const hostedWorld = async () => within((await screen.findByRole("heading", { name: world, level: 3 })).closest("li")!);
  await user.click((await hostedWorld()).getByRole("button", { name: "Stop sharing" }));
  await (await hostedWorld()).findByText(/Sharing paused/);
  await user.click(nav.getByRole("button", { name: "Dashboard" }));
  const paused = await card();
  expect(paused).toHaveTextContent("Sharing paused");
  await user.click(within(paused).getByRole("button", { name: "Copy invitation" }));
  await waitFor(() => expect(copy).toHaveBeenCalledTimes(2));

  scan.mockResolvedValue([{ name: world, port: 51800 }]);
  await user.click(await screen.findByRole("button", { name: "Update LAN port" }, { timeout: 2500 }));
  await waitFor(async () => expect(await card()).toHaveTextContent("Port 51800"));
  await user.click(nav.getByRole("button", { name: "Servers" }));
  const updated = await card();
  expect(updated).toHaveTextContent("Port 51800");
  await user.click(within(updated).getByRole("button", { name: "Copy invitation" }));
  expect(copy.mock.calls).toEqual([["demo-hosted-1"], ["demo-hosted-1"], ["demo-hosted-1"]]);

  await user.click(nav.getByRole("button", { name: "Host" }));
  await user.click((await hostedWorld()).getByRole("button", { name: "Remove" }));
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Remove game" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  for (const page of ["Dashboard", "Servers"]) {
    await user.click(nav.getByRole("button", { name: page }));
    await screen.findByRole("article", { name: "Demo: Factory" });
    expect(screen.queryByRole("article", { name: world })).not.toBeInTheDocument();
  }
});

it("shows a linked node with no cached games as refreshing in People", async () => {
  const backend = createMockBackend({ delayMs: 0 });
  const refreshing = { games: [], refreshedAt: "", refreshing: true };
  vi.spyOn(backend, "hostStatus").mockResolvedValue(refreshing);
  renderApp(<PeopleScreen />, { backend });

  const linked = await screen.findByRole("region", { name: "Access to games on your linked node" });
  expect(within(linked).getByRole("status")).toHaveTextContent("Refreshing…");
  expect(within(linked).queryByRole("alert")).not.toBeInTheDocument();
});

it("shows legacy linked games with an update message and no available access actions", async () => {
  const backend = createMockBackend({ delayMs: 0, seed: false });
  await backend.configureHost("http://127.0.0.1:8467", "test");
  const snapshot = await backend.refreshHost();
  const game = {
    ...snapshot.games[0],
    legacyAgent: true,
    pending: [{ id: 21, publicKey: "nodekey:" + "e".repeat(64), lastSeen: new Date().toISOString() }],
  };
  const legacy = { ...snapshot, games: [game] };
  vi.spyOn(backend, "hostStatus").mockResolvedValue(legacy);
  vi.spyOn(backend, "refreshHost").mockResolvedValue(legacy);
  const message = "Update the GameLink agent on this node to manage access from the desktop app.";

  const people = renderApp(<PeopleScreen />, { backend });
  const accessCard = await screen.findByRole("article", { name: game.name });
  expect.soft(accessCard).toHaveTextContent(message);
  expect.soft(within(accessCard).getByRole("button", { name: "Review request" })).toBeDisabled();
  expect.soft(within(accessCard).getByRole("button", { name: "Dismiss" })).toBeDisabled();
  people.unmount();

  const servers = renderApp(<ServersScreen />, { backend });
  const hostedCard = await screen.findByRole("article", { name: game.name });
  expect.soft(hostedCard).toHaveTextContent(message);
  expect.soft(within(hostedCard).queryByRole("button", { name: "Copy invitation" })).not.toBeInTheDocument();
  servers.unmount();

  const { user } = renderApp(<HostScreen />, { backend });
  const refresh = screen.getByRole("button", { name: "Refresh games" });
  await waitFor(() => expect(refresh).toBeEnabled());
  await user.click(refresh);
  const importCard = (await screen.findByRole("heading", { name: game.name })).closest("article")!;
  expect.soft(importCard).toHaveTextContent(message);
  expect(within(importCard).getByRole("button", { name: "Add to GameLink" })).toBeDisabled();
});

it("reviews and explicitly approves the selected device for a linked game in People", async () => {
  const backend = createMockBackend({ delayMs: 0 });
  await backend.configureHost("http://127.0.0.1:8467", "test");
  const snapshot = await backend.refreshHost();
  const game = snapshot.games[1];
  const request = { id: 21, publicKey: "nodekey:" + "e".repeat(64), lastSeen: new Date().toISOString() };
  game.pending = [request];
  vi.spyOn(backend, "hostStatus").mockResolvedValue(snapshot);
  const approve = vi.spyOn(backend, "approveLinkedRequest").mockResolvedValue();
  const approveLocal = vi.spyOn(backend, "approveHostedRequest");
  const { user } = renderApp(<PeopleScreen />, { backend });

  const card = await screen.findByRole("article", { name: game.name });
  await user.click(within(card).getByRole("button", { name: "Review request" }));
  const dialog = screen.getByRole("dialog", { name: `Approve a device for ${game.name}` });
  expect(within(dialog).getByLabelText("Device public key")).toHaveValue(request.publicKey);
  expect(approve).not.toHaveBeenCalled();
  await user.click(within(dialog).getByRole("button", { name: "Approve device" }));
  expect(await screen.findByText(`Device approved for ${game.name}. Your friend can join now. If GameLink does not connect them by itself, ask them to press Join again.`)).toBeInTheDocument();
  expect(approve.mock.calls).toEqual([[game.id, game.serverFingerprint, request, ""]]);
  expect(approveLocal).not.toHaveBeenCalled();
});

it("dismisses a linked game's join request on the node without approving it", async () => {
  const backend = createMockBackend({ delayMs: 0 });
  await backend.configureHost("http://127.0.0.1:8467", "test");
  const snapshot = await backend.refreshHost();
  const game = snapshot.games[1];
  const request = { id: 22, publicKey: "nodekey:" + "a".repeat(64), lastSeen: new Date().toISOString() };
  game.pending = [request];
  const status = vi.spyOn(backend, "hostStatus").mockResolvedValue(snapshot);
  const dismiss = vi.spyOn(backend, "dismissLinkedRequest").mockImplementation(async () => {
    status.mockResolvedValue({ ...snapshot, games: snapshot.games.map((g) => (g.id === game.id ? { ...g, pending: [] } : g)) });
  });
  const approve = vi.spyOn(backend, "approveLinkedRequest");
  const { user } = renderApp(<PeopleScreen />, { backend });

  const card = await screen.findByRole("article", { name: game.name });
  await user.click(within(card).getByRole("button", { name: "Dismiss" }));
  expect(await screen.findByText("Join request dismissed.")).toBeInTheDocument();
  expect(dismiss.mock.calls).toEqual([[game.id, game.serverFingerprint, request]]);
  expect(approve).not.toHaveBeenCalled();
  expect(within(card).queryByText("Incoming join requests")).not.toBeInTheDocument();
});

it("stops looking for worlds and games while the window is hidden", async () => {
  vi.useFakeTimers();
  try {
    const backend = createMockBackend({ delayMs: 0 });
    const scan = vi.spyOn(backend, "scanLanWorlds");
    const hosted = vi.spyOn(backend, "hostedGames");
    const stop = vi.spyOn(backend, "stopLanScan");
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false);
    const change = (value: boolean) => act(async () => {
      hidden.mockReturnValue(value);
      document.dispatchEvent(new Event("visibilitychange"));
      await vi.advanceTimersByTimeAsync(0);
    });
    renderApp(<DashboardScreen />, { backend });
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(scan.mock.calls.length).toBeGreaterThan(3);
    expect(hosted.mock.calls.length).toBeGreaterThan(1);

    await change(true);
    expect(stop).toHaveBeenCalledOnce();
    scan.mockClear();
    hosted.mockClear();
    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(scan).not.toHaveBeenCalled();
    expect(hosted).not.toHaveBeenCalled();
    // The last known games stay on screen meanwhile.
    expect(screen.getByText("Share “Demo: LAN Cabin”?")).toBeInTheDocument();

    await change(false);
    expect(scan).toHaveBeenCalledOnce();
    expect(hosted).toHaveBeenCalledOnce();
  } finally {
    vi.useRealTimers();
  }
});

describe("Managing who can play", () => {
  /** A linked node with two games, as its agent reports them. */
  async function linkedBackend() {
    const backend = createMockBackend({ delayMs: 0, seed: false });
    await backend.configureHost("https://node.example", "token");
    await backend.refreshHost();
    return backend;
  }

  it("renames a device without touching its access", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const { user } = renderApp(<PeopleScreen />, { backend });
    await user.click(await screen.findByRole("button", { name: "Rename Demo: Alex" }));
    const dialog = screen.getByRole("dialog", { name: "Rename device" });
    const name = within(dialog).getByLabelText("Name");
    expect(name).toHaveValue("Demo: Alex");
    await user.clear(name);
    await user.type(name, "Alex laptop{Enter}");
    expect(await screen.findByText("Device renamed to Alex laptop.")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Revoke Alex laptop" })).toBeInTheDocument();
    expect((await backend.hostedGames())[0].approved).toHaveLength(1);
  });

  it("keeps the dialog open and explains why a change failed", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    vi.spyOn(backend, "renameHostedDevice").mockRejectedValueOnce("could not save the change");
    const { user } = renderApp(<PeopleScreen />, { backend });
    await user.click(await screen.findByRole("button", { name: "Rename Demo: Alex" }));
    await user.click(screen.getByRole("button", { name: "Save name" }));
    const dialog = screen.getByRole("dialog");
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("could not save the change");
    expect(screen.getAllByRole("alert")).toHaveLength(1);
  });

  it("replaces an invitation with one that ends, and says what that means", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const replace = vi.spyOn(backend, "replaceHostedInvitation");
    const { user } = renderApp(<PeopleScreen />, { backend });
    const game = await screen.findByRole("article", { name: "Demo: Factory" });
    await user.click(within(game).getByRole("button", { name: "Replace invitation" }));
    const dialog = screen.getByRole("dialog", { name: "Replace the invitation for Demo: Factory" });
    expect(dialog).toHaveTextContent("anyone who is playing is disconnected");
    expect(dialog).not.toHaveTextContent("When that time is over");
    await user.selectOptions(within(dialog).getByLabelText("The new invitation works"), "For 7 days");
    expect(dialog).toHaveTextContent("When that time is over, nobody can play until you replace the invitation again.");
    expect(replace).not.toHaveBeenCalled();
    await user.click(within(dialog).getByRole("button", { name: "Replace invitation" }));
    expect(await screen.findByText(/^Invitation replaced for Demo: Factory\. Copy the new one/)).toBeInTheDocument();
    expect(replace).toHaveBeenCalledExactlyOnceWith("demo-hosted-factory", 168);
    expect(game).toHaveTextContent(/The invitation works until/);
  });

  it("points out an invitation that has expired", async () => {
    const backend = createMockBackend({ delayMs: 0 });
    const [game] = await backend.hostedGames();
    vi.spyOn(backend, "hostedGames").mockResolvedValue([{ ...game, expiresAt: new Date(Date.now() - 1000).toISOString() }]);
    renderApp(<PeopleScreen />, { backend });
    expect(await screen.findByText(/The invitation expired .* Replace it so that friends can play again\./)).toBeInTheDocument();
  });

  it("renames and removes devices on the chosen game of a linked node", async () => {
    const backend = await linkedBackend();
    const rename = vi.spyOn(backend, "renameLinkedDevice");
    const revoke = vi.spyOn(backend, "revokeLinkedDevice");
    const local = vi.spyOn(backend, "revokeHostedDevice");
    const { user } = renderApp(<PeopleScreen />, { backend });
    const game = await screen.findByRole("article", { name: "Friends Minecraft" });
    await user.click(within(game).getByRole("button", { name: "Rename 222222222222…" }));
    await user.type(screen.getByLabelText("Name"), "Kim");
    await user.click(screen.getByRole("button", { name: "Save name" }));
    expect(await within(game).findByRole("button", { name: "Rename Kim" })).toBeInTheDocument();
    expect(rename).toHaveBeenCalledExactlyOnceWith("mock-host-minecraft", "c".repeat(64), "nodekey:" + "2".repeat(64), "Kim");

    await user.click(within(game).getByRole("button", { name: "Revoke Demo: Sam" }));
    expect(revoke).not.toHaveBeenCalled();
    await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Revoke device" }));
    const node = within(screen.getByRole("region", { name: "Access to games on your linked node" }));
    expect(await node.findByText("Device revoked from Friends Minecraft. Its sessions end within a few seconds.")).toBeInTheDocument();
    expect(revoke).toHaveBeenCalledExactlyOnceWith("mock-host-minecraft", "c".repeat(64), "nodekey:" + "1".repeat(64));
    expect(within(game).queryByText(/Demo: Sam/)).not.toBeInTheDocument();
    expect(local).not.toHaveBeenCalled();
  });

  it("uses the new identity after replacing a linked game's invitation", async () => {
    const backend = await linkedBackend();
    const replace = vi.spyOn(backend, "replaceLinkedInvitation");
    const copy = vi.spyOn(backend, "copyLinkedInvitation");
    const { user } = renderApp(<PeopleScreen />, { backend });
    const game = await screen.findByRole("article", { name: "Weekend Factorio" });
    await user.click(within(game).getByRole("button", { name: "Replace invitation" }));
    await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Replace invitation" }));
    await screen.findByText(/^Invitation replaced for Weekend Factorio/);
    expect(replace).toHaveBeenCalledExactlyOnceWith("mock-host-factorio", "d".repeat(64), null);
    await user.click(within(game).getByRole("button", { name: "Copy invitation" }));
    const current = (await backend.hostStatus()).games[1].serverFingerprint;
    expect(current).not.toBe("d".repeat(64));
    expect(copy).toHaveBeenCalledExactlyOnceWith("mock-host-factorio", current);
  });

  it("explains a node whose agent only reports the number of devices", async () => {
    const backend = await linkedBackend();
    const status = await backend.hostStatus();
    vi.spyOn(backend, "hostStatus").mockResolvedValue({ ...status, games: [{ ...status.games[0], devices: undefined, manageable: undefined }] });
    renderApp(<PeopleScreen />, { backend });
    const game = await screen.findByRole("article", { name: "Friends Minecraft" });
    expect(game).toHaveTextContent("2 approved devices. To rename or remove devices here, update the GameLink agent on this node.");
    expect(within(game).queryByRole("button")).not.toBeInTheDocument();
  });

  it("still replaces invitations on a node with too many devices to list", async () => {
    const backend = await linkedBackend();
    const status = await backend.hostStatus();
    vi.spyOn(backend, "hostStatus").mockResolvedValue({ ...status, games: [{ ...status.games[0], devices: null, approvedDevices: 1025 }] });
    renderApp(<PeopleScreen />, { backend });
    const game = await screen.findByRole("article", { name: "Friends Minecraft" });
    expect(game).toHaveTextContent("1025 approved devices. This node has too many to list here.");
    expect(game).not.toHaveTextContent("update the GameLink agent");
    expect(within(game).getByRole("button", { name: "Replace invitation" })).toBeEnabled();
  });

  it("lists what happened on both hosts, newest first", async () => {
    const backend = createMockBackend({ delayMs: 0, seed: false });
    const entry = (kind: string, message: string, day: number) => ({ kind, message, time: `2026-12-${String(day).padStart(2, "0")}T10:00:00Z` });
    vi.spyOn(backend, "hostedActivity").mockResolvedValue([entry("connected", "Local", 5), ...Array.from({ length: 9 }, () => entry("approved", "Old", 1))]);
    vi.spyOn(backend, "linkedActivity").mockResolvedValue([entry("revoked", "Newest", 9), entry("something-new", "Node", 3)]);
    const { user } = renderApp(<PeopleScreen />, { backend });
    const history = within(await screen.findByRole("region", { name: "Hosting history" }));
    await waitFor(() => expect(history.getAllByRole("listitem")).toHaveLength(8));
    expect(history.getAllByRole("listitem").slice(0, 3).map((item) => item.querySelector("p")?.textContent)).toEqual(["Newest", "Local", "Node"]);
    await user.click(history.getByRole("button", { name: "Show all 12" }));
    expect(history.getAllByRole("listitem")).toHaveLength(12);
  });
});

it("never lets join requests hide who was approved or played", async () => {
  const backend = createMockBackend({ delayMs: 0, seed: false });
  const entry = (kind: string, message: string, minute: number) => ({ kind, message, time: `2026-12-01T10:${String(minute).padStart(2, "0")}:00Z` });
  const requests = Array.from({ length: 30 }, (_, i) => entry(i % 2 ? "requested" : "dismissed", "Stranger", 59 - i));
  vi.spyOn(backend, "hostedActivity").mockResolvedValue([...requests, entry("connected", "Played", 3), entry("revoked", "Removed", 2), entry("approved", "Approved", 1), entry("added", "Added", 0)]);
  const { user } = renderApp(<PeopleScreen />, { backend });
  const history = within(await screen.findByRole("region", { name: "Hosting history" }));
  const shown = () => history.getAllByRole("listitem").map((item) => item.querySelector("p")?.textContent);
  await waitFor(() => expect(shown()).toEqual([...Array(5).fill("Stranger"), "Played", "Removed", "Approved"]));
  await user.click(history.getByRole("button", { name: "Show all 34" }));
  expect(shown()).toHaveLength(34);
});

it("hosts any other game by its port and protocol", async () => {
  const backend = createMockBackend({ delayMs: 0, seed: false });
  const create = vi.spyOn(backend, "createHostedGame");
  const { user } = renderApp(<LocalHostScreen />, { backend });
  await user.type(await screen.findByLabelText("Server name"), "Terraria");
  expect(screen.queryByLabelText("Protocol")).not.toBeInTheDocument();
  await user.selectOptions(screen.getByLabelText("Game"), "Other");
  expect(screen.getByLabelText("Local port")).toHaveValue(null);
  expect(screen.getByText(/GameLink shares this one port/)).toBeInTheDocument();
  await user.type(screen.getByLabelText("Local port"), "7777");
  await user.selectOptions(screen.getByLabelText("Protocol"), "UDP");
  await user.click(screen.getByRole("button", { name: "Host server" }));
  expect(await screen.findByRole("heading", { name: "Terraria" })).toBeInTheDocument();
  expect(create).toHaveBeenCalledExactlyOnceWith({ name: "Terraria", game: "custom", port: 7777, proto: "udp" });
});
