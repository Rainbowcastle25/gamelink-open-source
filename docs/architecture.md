# Architecture

GameLink has a Linux Rust host agent with a Go Tailcat shim, a Windows desktop client and host, and an Android
app for the Bedrock console bridge. Rust owns shared validation, invitation
and configuration policy, private storage, console protocol codecs, and the
Android, desktop client, and supervisor lifecycle reducers.
Go supplies Tailcat transport through cgo adapters; Kotlin owns Android UI and
service code.

```
core/crates/gamelink-agent/ Rust CLI, file observer, effect loop and runtime publication
apps/desktop-tauri/         Rust desktop application host and Tauri native shell
apps/desktop/frontend/      React/TypeScript frontend
apps/android/              Kotlin UI, Keystore and foreground service
mobile/                    Stable public gomobile API (compatibility facade)
core/                      Rust validation, storage, policy, codecs and reducers
shim/agent/                Generation-scoped Tailcat server C archive + musl startup
shim/desktop/              Generation-scoped tunnel/probe C archive + callback mailbox
shim/transport/            Tailcat clients/servers, handles and forwarding loops
shim/consolebridge/        Network sessions, discovery sockets, framing/reassembly
shim/{invite,identity,security,games,rustcore}/  Typed Tailcat/Rust compatibility adapters
tests/integration/         End-to-end tests: shipped Rust agent (subprocess) + real Tailcat + local DERP
```

## Tailcat transport

[Tailcat](https://github.com/tailscale/tailcat) (v0.8.0) supplies encrypted,
authenticated WireGuard tunnels, direct UDP traversal and DERP relay fallback.
The server's Tailcat address contains its public key, pre-shared key and home
relay region. Treat the address as a secret capability. A peer must also hold a
device key in that game's allowlist.

Each hosted game has its own Tailcat identity. A game with zero approvals can
run in knock-only mode. The Linux agent enables it when it issues an invitation
and the desktop enables it for each active share. The approved set is empty, so
the server admits no devices, sends no handshake reply and serves no game
ports.

Revoking a device takes its key out of the approved set first, so it can open
nothing new. The server then closes that device's sessions, waits until their
handlers have finished and makes Tailcat forget the device. Other devices keep
their sessions. New TCP connections from any device wait until this is done,
about a third of a second, because a handshake does not say who is calling and
the revoked device must not see one succeed. If any step fails, and when the last device is removed, the
supervisor closes the whole server and starts a replacement with the remaining
keys, or in knock-only mode.

Tailcat asks the shared Go game server about each device before it answers
(`Server.AllowClient`). Tailcat admits everyone when that hook is missing, so
the server refuses to start without it. The hook also collects the keys it
refuses, with a rate limit on new keys. Both
hosts drain the same bounded batches and use the Rust core request store to
deduplicate by game identity and key, cap pending requests at 32 per game, and
expire them 24 hours after first sighting. The Linux CLI and desktop People
screen approve or dismiss a specific pending request. Dismissal leaves access
unchanged, and later attempts from that key are ignored until the game's
invitation is rotated.

The supervisor checks config once per second by default. Rust serializes
observations and effects, and waits for old Go resources to close before
starting replacements. Invalid config stops running game servers. The ordinary
TCP and UDP forwarders carry only the configured tunnel port to one destination.
The Linux agent defaults to `127.0.0.1:<port>` and desktop hosting requires it.
Legacy UDP drops and counts datagrams above Tailcat's 1232-byte packet limit.

## Optional Bedrock Console Bridge

`gamelink-agent games add --type minecraft-bedrock --console-bridge ...`
explicitly enables the bridge. The default Bedrock configuration remains the
legacy single UDP tunnel. With the bridge enabled, the server handles both
authenticated TCP control and UDP media on that game's tunnel port.

The Android phone has one GameLink identity and approval per game. Every
console using that phone inherits the same approved-device access; consoles do
not receive separate GameLink approvals. Minecraft account identity and player
admission stay end-to-end with Minecraft/BDS. GameLink forwards native LAN
discovery/signaling and rewrites only candidate endpoints. It does not
translate LAN signaling into Mojang's HTTP join API, synthesize an identity,
or terminate the encrypted game transport.

The phone binds discovery to the selected active Wi-Fi IPv4 interface and
prefix. It rejects traffic outside that subnet and filters candidates to the
selected interface. The agent sends discovery only to the configured BDS
IPv4 address on UDP 7551, and accepts server media candidates only for that
same configured IP and the inclusive configured media-port range. The range is
limited to 256 ports. No general LAN forwarding or exit-node routing is
created.

Bridge limits are 8 phone peers, 32 sessions per phone, and 256 sessions total
on the host. Control frames are limited to 128 KiB and control data/SDP to
64 KiB. Reassembly allows 64 incomplete datagrams per peer for up to one
second, and the oldest makes room for a new one. IPv4 UDP datagrams up to
65,507 bytes are split into at most 55 Tailcat packets of 1,208 payload bytes
each. These bridge limits do not change the legacy UDP 1232-byte drop behavior.

The host asks the server for its advertisement every 30 seconds. After about
two minutes without an answer or any game media it closes the phone's
connection. The phone reconnects and stops offering the world to consoles until
the server answers again. If the server answers in a format this version cannot
read, the host logs one warning per phone connection. A new control connection
from the same phone replaces its old one.

The Android app requires explicit user action and LAN consent to start a
`connectedDevice` foreground service with a persistent notification and Stop
action. The service is non-sticky: process death does not silently restart the
bridge. Tailcat connection loss retries with exponential backoff. Loss or
change of the selected Wi-Fi network/interface stops the bridge; the user must
select a network and start it again. A partial wake lock, Wi-Fi lock and
multicast lock are held while active, so battery and thermal effects need
hardware measurement.

## Linux host agent

```
gamelink-agent serve
  └─ Rust host runtime (one-second config poll)
       └─ each game with an active identity and approvals or an invitation:
            transport.StartGameServer
              ├─ refused DERP handshakes → private join request store
              ├─ TCP: accept → dial configured destination → proxy
              ├─ UDP: one connected socket per client flow → destination
              └─ optional Console Bridge: TCP control + UDP discovery/media
```

There are up to 32 enabled games and 256 approved devices per game. A normal game
server permits up to 256 TCP sessions. The bridge has the additional limits
listed above. `runtime.json` is a five-second heartbeat plus immediate state
changes and is considered fresh for 20 seconds. It is not synced to disk, and
failing to write it is logged without affecting games. The agent collects bounded
request batches from Go during reconciliation and persists them separately
from status. Rotation or expiry discards requests for the retired identity.

Both hosts keep an [activity history](security.md#activity-history). The
running host is its only writer. After each pass over a valid configuration it
compares the games, devices, identities and requests with the ones it saw last
and records the differences. Changes made by the command line, the admin API or
a text editor, or while the host was stopped, are therefore recorded the same
way. While the configuration is unusable, only play is recorded. The Linux agent
compares with each heartbeat and state change, the desktop once a second. A
problem with the file never affects a game.

## Optional Pterodactyl host administration

The [Host screen](pterodactyl.md) triggers discovery, registration, and power
snapshots only on explicit Refresh. An opt-in bearer-authenticated HTTP listener
runs on loopback inside the existing Rust agent. Panel credentials stay on the
node. Rust owns inventory reconciliation and approvals; `shim/hosthttp` supplies
bounded HTTP I/O without holding Tailcat resource locks. Registration preserves
game keys and device approvals. Missing/suspended games are disabled on the next
successful Refresh. Explicit per-game import approves the current device and
passes a private invitation between native hosts without exposing it to the UI.
No recurring Panel scan or additional daemon is introduced.

## Windows desktop app

```
React UI ⇄ Rust desktop host + core policy ⇄ bounded Go resource API ⇄ Tailcat
```

The Rust desktop host opens private storage, imports invitations, validates
settings and executable paths, runs launch effects and projects server views,
activity and diagnostics. It owns reducer state, check scheduling, demo timers,
update notifications and shutdown. An application mutex serializes reducer
transitions and effect registration. Slow work happens without it: waiting for
a check, closing a connection, starting a game and trying the port of a new
hosted game. Minecraft server lists are synced on a separate thread, always
from the latest settings, and quitting waits up to ten seconds for that.

Every connection and check uses the one device key, and a relay sends replies
for a key to whichever connection wrote last. Checks that GameLink starts by
itself therefore skip servers that share the relay of a relayed game in
progress. **Keep trying** repeats an unanswered attempt every 20 seconds for up
to five minutes and ends with any other action.

Go owns generation-indexed tunnels, bounded probes and their cancellation/
closure barriers. Callback producers write into a coalesced mailbox, never call
back into Rust, and retain a terminal result separately from latest status.
Rust drains statuses before completions, every 100 ms while a connection or
check is pending and otherwise once a second. It rejects stale generations,
and explicitly releases each completed probe. A stop removes the generation's
mailbox slot, cancels and joins an outstanding start, then closes its returned
tunnel. Other commands continue while a connection closes, and a new attempt
for the same server waits for it. Stopping a hosted game or revoking a device
does hold up the desktop's other commands, because neither may report success
before access has ended. Quitting closes everything at once and waits for all
of it. A stale stop cannot touch another generation. No application mutex is needed
by Go callbacks. Replacement starts occur only after the old resource closes.
A 15-second frontend poll remains for counters and missed events. Frontend
polling stops while the window is hidden; hosting and shared LAN worlds do not
depend on it. The
five-second tunnel health check and reconnect behavior remain in the Go
network runtime. Every game session lives inside one Tailcat client. After two
missed checks the runtime gives that client up to 30 seconds to recover while a
session is open, so a short network drop does not end the game. If it stays
silent, or nothing is open, the runtime closes it and connects a new one. Two
clients never run with the same device key for one tunnel. The runtime also asks
the game itself for an answer: once a minute while all is well, not while a TCP
session is open, and on every check while the game is down. Disconnecting waits
up to a second for open connections to end on the host.
Sample servers use only Rust timers and never open sockets.

With verbose logging on, Go keeps up to 200 redacted lines per connection, check
or hosted game between two drains and counts what it drops. Rust appends them to
`gamelink.log`, which moves to `gamelink.log.1` at 2 MiB.

The desktop host stores games in a private `hosting` directory under the app
data directory. It uses the core agent config mutations and supervisor reducer
to reconcile per-game servers, using a separate generation map in the desktop
Go shim. Pausing, changing a destination and removing the last device close
superseded generations before new servers start. Hosting and its in-memory request store
run until the app exits. The Host view receives bounded Minecraft Java
multicast announcements from this PC's interface addresses. Updating a LAN destination
requires confirmation and preserves the game's key, tunnel port and approvals.

## Android app

```
Compose UI ⇄ Android foreground service ⇄ Rust lifecycle reducer
                                  ⇄ Go mobile API ⇄ Tailcat + Console Bridge
```

Kotlin owns Android permissions, selected Wi-Fi, notifications, foreground
service lifecycle and secure storage. Rust reduces lifecycle events and
generation tokens and owns invitation/device-key format validation. Go parses
Tailcat address internals and owns discovery, signaling and media sockets.
Secrets cross the C ABI only for their Rust-owned operations and never enter
lifecycle events, intents, logs or diagnostics. Android Keystore AES-GCM protects the
identity and invitations in `noBackupFilesDir`; backup and device transfer are
disabled. See [the Android Console Bridge guide](android-console-bridge.md)
and [the Rust/Go boundary](core-boundary.md).

The supported Android LAN mode is Wi-Fi with a private IPv4 address and an
active selected network. Android API 37 requires runtime `ACCESS_LOCAL_NETWORK`
permission. There is no iOS client: local-network consent, multicast access,
background networking and lifecycle policy require a separate iOS design and
validation.

## Invitations and storage

Invitations use `glink1.` plus base64url JSON. Parsing validates game, protocol,
port, relay, optional expiry and optional Console Bridge v1 capability. The
host applies expiry to the game identity, so it also applies to saved
addresses and live sessions. A bridge invitation
does not approve a phone by itself; the host must approve its public key.

| Item | Location | Protection |
|---|---|---|
| Windows private device key | `%AppData%\GameLink\identity.json` | DPAPI-sealed, atomic write |
| Windows hosted identity and PSK | `%AppData%\GameLink\hosting\keys\<id>.json` | DPAPI-sealed, atomic write |
| Windows saved server address | `%AppData%\GameLink\config.json` | DPAPI-sealed |
| Android identity and invitations | app `noBackupFilesDir` | Android Keystore AES-GCM; backup disabled |
| Host per-game keys | `keys/<id>.json` | 0600 file, 0700 config directory, atomic replacement |
| Host pending join requests | `requests.json` | 0600 file, 0700 config directory, atomic replacement |
| Host activity history | `activity.json` (desktop: in `hosting`) | 0600 file, 0700 config directory, atomic replacement |
| Logs and diagnostics | app data | secrets and bridge signaling redacted |

Non-Windows development builds use owner-only files instead of DPAPI.

## Production build tags

Production Go binaries use `build-tags.txt`, which removes unused Tailscale
features including port mapping, and adds `ts_omit_ssh`, which removes Tailcat
SSH and SFTP, and `ts_omit_useproxy`, which keeps relay connections off system
proxies. Tests run without those tags because the hermetic relay depends on
code they remove. Android's build script uses the production tags for its Go
mobile AAR.


The desktop archive exports `gamelink_desktop_call` and
`gamelink_desktop_free`; the agent has corresponding `gamelink_agent_*`
exports. Both copy requests before dispatch and return C malloc-owned buffers,
copied and zeroed/freed exactly once by Rust. Inputs are capped at 32 KiB and
responses at 4 MiB. No Go pointer crosses the ABI. The webview can invoke only
the explicit public desktop commands; raw resource operations, arbitrary core
methods, identity keys and full Tailcat addresses are never returned to it.

The Go archives expose resource initialization/shutdown, key generation and
Tailcat address validation. Agent operations also resolve relay metadata and
start/stop generation-scoped servers and return stats, logs and join requests.
Desktop operations start/stop generation-scoped joins, probes and hosted games,
drain requests and callback snapshots, and return last authorized session times. Rust owns all file operations and application effect iteration.
Production dependency checks reject imports from `tests/`, alongside the
existing SSH/SFTP/port-mapping/router exclusions. There are no duplicate Go hosts: the integration tests drive the shipped Rust
agent binary as a subprocess, and the Go shim packages directly. Frozen original
Go oracles under `core/fixtures` remain non-compiling.
