<img src="assets/icon.svg" width="64" height="64" alt="">

# GameLink

**Private gaming, made simple.**

GameLink lets you host a game server on your own machine and let a few friends
join it **without opening a single port on your router**. There is no account,
no public server list and no cloud service of ours in the middle.

> **Status: working alpha (0.3.1).** The Go transport, access control,
> legacy TCP/UDP tunnels, and LAN-to-LAN Bedrock Console Bridge have automated
> coverage. Android builds for arm64 and x86_64 are available for local
> evaluation. Xbox and PlayStation hardware, screen-off play, and sustained
> thermal and battery behavior have **not** been validated. There is no
> app-store release; see [Alpha limitations](#alpha-limitations) and the
> [Console Bridge guide](docs/android-console-bridge.md).

## Goal

A safe and secure way to play with your friends without opening ports on your
router or setting up port forwarding.

The aim is to support pretty much any game you can play in multiplayer, from
dedicated servers to plain LAN sessions: a Minecraft world opened to LAN, a
Stronghold Crusader lobby, and so on.

GameLink starts with three games:

- Minecraft: Bedrock Edition
- Minecraft: Java Edition
- Factorio

Other games come later; see the [roadmap](docs/roadmap.md).

## How it works

```
 Friend's PC / Android phone                            Your hosting machine
┌────────────────────┐                                  ┌──────────────────────┐
│ Minecraft          │                                  │  game server         │
│  ↓ 127.0.0.1:25565 │                                  │  127.0.0.1:25565     │
│ GameLink (Windows) │  ── encrypted WireGuard (Tailcat) │        ↑             │
│ GameLink (Android)│ ═══════════════════════════════► │  GameLink host       │
└────────────────────┘   direct, or via a relay if the   └──────────────────────┘
                         NAT cannot be crossed
```

- **`gamelink-agent`** (Rust host with a Go Tailcat shim, Linux) runs next to your game server. For each
  game it creates its own [Tailcat](https://github.com/tailscale/tailcat)
  identity and forwards one tunnel port to the game. Only devices **you have
  approved** can reach it.
- **GameLink** (desktop app: Tauri, Rust, React, TypeScript) hosts games on
  the same PC and joins games hosted elsewhere. It uses its own device key
  to connect with an invitation, then offers a
  local `127.0.0.1` address that the game connects to. The Join button opens
  the tunnel; Disconnect closes it. With the game's program set in Settings,
  **Play** does both in one click: it connects, then starts the game pointed at
  the server (Factorio and Minecraft Bedrock join by themselves; see below).
  The **Host** tab can detect a Minecraft Java world opened to LAN on this PC,
  or share any local server that uses one TCP or UDP port. Use **People** to
  copy or replace private invitations, approve or dismiss join requests, rename
  or remove approved devices, and see who asked to join and played.
- **Tailcat** provides the encrypted transport: WireGuard, direct UDP
  hole-punching, and a DERP relay fallback when a direct path is impossible.
- **[Play on this phone](docs/android-beta.md#play-on-this-phone)** uses an
  ordinary Bedrock invitation. Enter the displayed loopback address and port
  in Minecraft on Android. Real phone gameplay still needs testing.
- **Android Console Bridge** is an explicit LAN-to-LAN extension for Bedrock
  consoles. The phone is approved for a game, then forwards console discovery
  and encrypted media over Tailcat to the configured Bedrock server. Consoles
  share that phone's per-game GameLink approval; they are not approved as
  separate GameLink devices.

The invitation contains the server's Tailcat address, which is a **secret
capability**. Treat it like a password and share it privately. A leaked
address alone is still not enough: the person must also hold a device key you
approved.

## Features

| | |
|---|---|
| Transport | Real Tailcat: WireGuard, hole-punching, relay fallback, no port forwarding |
| Access control | Per-game allowlist. **Only approved devices can reach game ports.** Both hosts can record join requests before the first approval. Revocation drops live sessions |
| Protocols | TCP (Minecraft Java), UDP (Factorio, legacy Bedrock), desktop Bedrock NetherNet signaling/media, and optional Console Bridge for Bedrock consoles |
| Identity | Windows device and hosted-game keys sealed with DPAPI; Android bridge key protected by Android Keystore; separate key per hosted game |
| Desktop app | Dashboard, Servers, Host, People, Host admin, Settings; connection status with the real network path (direct or relay) and latency |
| Resilience | Auto-reconnect with backoff, local port fallback if the preferred port is busy, diagnostics report with secrets redacted |
| Agent CLI | `init`, `games add/list/remove`, `requests list/approve/dismiss`, `devices approve/revoke/rename/list`, `invite`, `invite rotate`, `activity`, `serve`, `status`, `update check`, `update stage` |
| Multiple servers | Import several invitations; connect to several games at once |

See [docs/getting-started.md](docs/getting-started.md) for the full tutorial.
To have an AI coding agent set up your server, ask it to "set up GameLink on
my game server"; it follows [docs/agent-setup.md](docs/agent-setup.md).
For the Android LAN bridge, see [docs/android-console-bridge.md](docs/android-console-bridge.md).
For desktop Bedrock, update both app and agent and configure the BDS media range;
see [desktop NetherNet setup](docs/bedrock-research.md#desktop-manual-server-connections).
GameLink reports agent connectivity separately from game endpoint availability.

## Updates

New desktop installs check GitHub for signed releases at startup and every
four hours while GameLink is open. You can turn checks off under
**Settings → About → Check for updates**. When a release is available,
**Update** in the app header downloads, verifies and installs it, then
restarts GameLink. The Windows installer and Linux AppImage support this
flow. Keep the AppImage in a folder that only you can change. Other builds with a release verification key show a release notes link.
Checks use HTTPS GETs with a generic `GameLink` User-Agent.

On Linux, `gamelink-agent update check [--json]` checks for a release and
`status` can show the last verified check offline. The server's optional
[signed updater](docs/agent-setup.md#signed-agent-updates) installs a release
on explicit request. See the [release manifest guide](docs/release-manifest.md)
for feed and signing details.

## Quick start

On your Windows PC, open a Minecraft Java world to LAN and choose **Share world** when
GameLink detects it on **Dashboard**, or enter the local port under **Host a server on
this PC**. In **Dashboard** or **Servers**, choose **Copy invitation** on
the game's card and send it privately. Your friend imports it in **Servers**
and clicks **Join**. In **People**, review the join request, verify the public
key with your friend, and approve it. Your friend can retry **Join** and use
the local game address GameLink shows.
See [Host from your Windows PC](docs/getting-started.md#host-from-your-windows-pc).

On a Linux host running Minecraft Java, run these commands.

```sh
gamelink-agent init
gamelink-agent games add --type minecraft-java --name "Our Minecraft"
gamelink-agent invite --game our-minecraft      # prints a SECRET invitation; send it privately
gamelink-agent serve                            # or run it as a service (see docs)
```

On your friend's Windows PC, open GameLink → **Servers** → **Add server**,
paste the invitation, and click **Join**. The first attempt requests access.
On the host, verify your friend’s key and approve the listed request ID.

```sh
gamelink-agent requests list --game our-minecraft
gamelink-agent requests approve 1 --label "Sam's PC"
```

If the first attempt timed out, your friend clicks **Join** again. With
**Add GameLink servers to Minecraft's multiplayer list** enabled in Settings,
they then select **Our Minecraft (GameLink)** in Minecraft's multiplayer list;
with it off, they use the local address shown on the server card
(normally `127.0.0.1:25565`).

**One-click Play.** GameLink tries to use local Factorio and Minecraft icons
when it finds them. On Windows it tries the selected executable, standard
install paths, and Microsoft Store registrations; icon extraction has not been
tested on a running Windows system. On Linux it uses registered desktop icons
or the artwork from your selected Factorio install.
In Settings, under *Local game executables*, pick the
game's program. The server card then shows **Play**. It joins, waits until the
tunnel is up, and starts the game:

| Game | What Play does |
|---|---|
| Factorio | Starts `factorio.exe --mp-connect 127.0.0.1:<port>`; Factorio joins on start |
| Minecraft Bedrock | Needs no program: opens a `minecraft://connect` link that joins the server |
| Minecraft Java (official launcher) | Starts the launcher. With multiplayer list integration on, select `<server name> (GameLink)` in Multiplayer. Otherwise paste the address Play copies. |
| Minecraft Java (Prism Launcher) | Use `-l "<instance>" -s {address}` to join directly (keep the quotes if the name has spaces), or configure your Prism instances folder in Settings and select the named entry in Multiplayer. |
| Other | Your own connect arguments, with `{address}`, `{host}` or `{port}` |

GameLink gives each saved server a stable local port. If the port is busy,
the card shows the temporary address for that session. **Join only** opens
the tunnel without starting the game.

Friends can also enable **Notify me when servers come online**. GameLink checks
saved servers about every two minutes while the app is open and posts an OS
notification when a previously offline server answers. Each check reveals to
the host's agent that the player's device is online. Hosts are notified when
someone wants to join a game shared from their PC. **Notify me when someone
wants to join** turns that off.

To stop someone: `gamelink-agent devices revoke --game our-minecraft --key nodekey:...`

## Build from source

Requirements: Go 1.27+, Rust 1.100 with `llvm-tools`, Zig 0.15.1, Node 22+, and for the desktop app the
GTK 3/WebKitGTK 4.1 on Linux, or MinGW-w64 gcc/binutils and the WebView2 runtime
on Windows. See `scripts/build-desktop.sh` and the build guide.
For Android builds, use Go 1.27.5, Rust 1.100, JDK 21, Android SDK 37,
NDK 29.0.14206865, and the checked-in Gradle 9.9.1 wrapper; see
[docs/building.md](docs/building.md).

```sh
# Server agent (Linux, static binary, with the hardened tag set)
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
rustup component add llvm-tools
bash scripts/build-agent.sh amd64          # use arm64 for ARM servers

# Desktop app (on Windows): build Rust and configure Zig cgo first; see docs/building.md

# Tests (build the host Rust archive first)
bash scripts/build-rust-ffi.sh
go vet ./...
go test ./...                              # hermetic: spins up its own local relay, no internet needed
go test -tags external -run TestPublicRelay -v ./tests/integration   # optional: uses the real public relays
cd apps/desktop/frontend && npm ci && npm run lint && npm run typecheck && npm test && npm run build
```

**Important:** the tests must be built *without* the `build-tags.txt` tags;
those tags remove code the test relay needs. Production binaries must be built
*with* them (they also strip UPnP/NAT-PMP port mapping and the Tailcat SSH
server, neither of which GameLink wants). [docs/building.md](docs/building.md)
explains this.

## Security in one paragraph

The desktop tunnel listener is loopback-only. The optional Console Bridge
exposes only a constrained Bedrock discovery/media path to the selected Wi-Fi
subnet while its foreground service runs. GameLink has no SSH, shell, file
transfer, UPnP, NAT-PMP, or exit-node feature. Optional Pterodactyl host
administration uses a separate authenticated, loopback-only interface. Tailcat's SSH/SFTP
server and the UPnP/NAT-PMP port mapper are compiled out of the production
binaries, and CI fails if that code is linked back in; exit-node and routing
behaviour are covered by tests rather than by a build check. Secrets (device
key, game keys, invitations, Tailcat addresses) are written with owner-only
permissions, sealed with DPAPI on Windows, and redacted from logs and
diagnostics. GameLink is **not** "100% secure"; read the
[threat model and its limits](docs/security.md) before relying on it.

## Documentation

- [Getting started](docs/getting-started.md): the end-to-end tutorial
- [Pterodactyl host administration](docs/pterodactyl.md): manual discovery and registration
- [Server setup runbook for AI agents](docs/agent-setup.md)
- [Run your own relay](docs/self-hosted-relay.md)
- [Architecture](docs/architecture.md)
- [Security and threat model](docs/security.md)
- [Building and releasing](docs/building.md)
- [Android internal beta and Play setup](docs/android-beta.md)
- [Android Console Bridge](docs/android-console-bridge.md)
- [Roadmap](docs/roadmap.md)
- [Contributing](CONTRIBUTING.md), [Security policy](SECURITY.md),
  [Third-party notices](THIRD_PARTY_NOTICES.md)

## Alpha limitations

- Verified with automated TCP and UDP echo/protocol tests through a real
  Tailcat relay. The maintainer has set up and tested an earlier build with a
  Factorio server and a Minecraft Java server. **No run of the full checks with
  the real game clients is recorded yet.** See the [real-game validation matrix
  and test procedure](docs/validation.md).
- The Windows desktop and Linux host agent are for PC play. Desktop hosting
  has automated tunnel and announcement coverage. The Android app has
  experimental Bedrock phone and console modes. Xbox/PlayStation hardware,
  screen-off operation, revocation while consoles are active, Wi-Fi-loss
  recovery, battery use, and thermal behavior still need validation. No iOS
  client is supported; iOS has separate local-network and background-service
  requirements.
- A rejected (unapproved) device sees the same "no response" as an offline
  server. That is deliberate (it reveals nothing to strangers) but means
  GameLink can only say "offline, or not approved".
- Relays (DERP) can see that two keys talk and how much, though never the
  contents. Using the public relays is a trust decision; you can
  [run your own](docs/self-hosted-relay.md) with `--relay-host`.
- The legacy UDP tunnel drops datagrams over 1232 bytes. The opt-in console
  bridge fragments and reassembles Bedrock media datagrams up to 65,507 bytes;
  desktop NetherNet frames media over authenticated TCP streams. TCP may add
  head-of-line delay on lossy paths. Desktop NetherNet supports IPv4 candidates
  at the configured BDS address and permitted media range.
- Windows binaries are unsigned. SmartScreen will warn.
- The Tailcat wrapper has not been hardened against a hostile approved
  device. Only approve people you trust.

## License

Copyright (C) 2026 the GameLink authors.

GameLink is free software: you can redistribute it and/or modify it under the
terms of the GNU General Public License, version 3, as published by the Free
Software Foundation. It is distributed WITHOUT ANY WARRANTY; see
[LICENSE](LICENSE) for the full text. Third-party components keep their own
licenses and are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
