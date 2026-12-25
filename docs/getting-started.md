# Getting started

You can host from a Windows PC running GameLink or from a Linux machine
running the GameLink agent. Both paths use the same per-game allowlist. The automated tests prove the tunnel, access control and
TCP/UDP behavior with stand-in echo servers through Tailcat. Real PC game
clients and console hardware remain separate validation work; see the
[Android Console Bridge guide](android-console-bridge.md) for its current
build status and hardware checklist.

Legend: ✅ covered by automated tests, 🟡 documented but not exercised with the
real thing.

## Where GameLink saves your servers

GameLink saves your servers as soon as you add or import them. The desktop
app reloads them from the same profile when you open it again. Open
**Settings → Storage locations → Open folder** to see the active profile.

Launch the desktop executable with `GAMELINK_HOME` unset for everyday use.
By default, GameLink uses `%APPDATA%\GameLink` on Windows and
`~/.config/GameLink` on Linux (`$XDG_CONFIG_HOME/GameLink` if
`XDG_CONFIG_HOME` is set). If you set `GAMELINK_HOME`, GameLink uses that
folder instead. If your list appears empty after a relaunch, check which
folder the app opened. To see servers saved in a custom profile, relaunch
with the same `GAMELINK_HOME` while that folder still exists.

If GameLink cannot start, it shows the reason and this folder. Only one
GameLink can use a folder at a time.

## Host from your Windows PC

1. Run GameLink on Windows 10 or 11 with the WebView2 runtime. Keep the
   desktop app open while friends are playing. Closing it asks first if that
   would disconnect someone.
2. For Minecraft Java, open your world, choose **Open to LAN**, and start the
   LAN world. GameLink shows a prompt on **Dashboard** when it detects the
   world. Choose **Share world** to add it to **Your Servers** and **Servers**.
   **Host** also shows detected worlds. If discovery is unavailable, use the
   port Minecraft prints in chat to host it manually. For a local Minecraft Java,
   Minecraft Bedrock or Factorio server, start the server and choose **Host a
   server on this PC**. Choose
   the game and enter its port. For any other game, choose **Other** and enter
   the port and protocol from the server's settings. GameLink shares that one
   port, so games that need several ports, or that find servers only on the
   local network, do not work. Remove games added as **Other** before you go
   back to GameLink 0.2.0, which stops all hosting when it finds one. The server must accept traffic on
   `127.0.0.1` on that PC. Desktop hosting uses the single-port forwarding
   path and does not enable the Android Console Bridge.
3. Open **Dashboard** → **Your Servers** or **Servers**. Choose **Copy
   invitation** on the game's card and send it privately. Your friend opens
   **Servers** → **Add server** → **Import invitation**, then chooses **Join**.
   Their first attempt shows **No response** until you approve it. They can
   choose **Keep trying**, which connects as soon as you do.
4. GameLink shows a waiting request on the game's card, on **Host** and as a
   number on **People**. For games hosted on this PC you also get a desktop
   notification, unless you turn off **Settings → Notify me when someone wants
   to join**. In **People**, choose **Review request** for the game. Verify the
   full key against **Copy your key** on your friend's server card, then choose
   **Approve device**. Choose **Dismiss** for an unwanted request. You can also
   approve a friend's public key directly before they try to join. Once
   approved, your friend can join and use the loopback address shown by GameLink
   in their game.
5. When a Minecraft LAN world reopens on a different port, choose **Update LAN
   port** on **Dashboard** or **Host**. GameLink keeps the same game, approved
   devices and invitation. After restarting GameLink, share the detected
   LAN world again before friends connect. If you close a shared LAN world,
   GameLink pauses sharing within about 10 seconds and resumes it only if the
   world reopens on the same port. Use **Stop sharing** when you are done.
6. To remove someone's access, select **Revoke** for that device in **People**.
   This closes that device's sessions. Other approved devices stay connected.
   **Rename** changes only the name you see.
7. If an invitation reached someone it should not have, select **Replace
   invitation** in **People**. The old one stops working and everyone who is
   playing is disconnected. Approved devices stay approved, but every friend
   must import the new invitation. You can also give the new one an end date.
   After that date nobody can play until you replace it again.
8. **People → Hosting history** shows who asked to join, who you approved,
   renamed or removed, and when they started to play.

## Host from a Linux machine

You will need:

- **Host:** a Linux machine (x86-64 or arm64) that runs your game server, with
  outbound internet access. No inbound ports need to be opened.
- **Friend:** a Windows 10/11 PC with the WebView2 runtime (already present on
  current Windows 11).

---

## A. Install the agent on the Linux server

Install Rust 1.100, Go 1.27.5 and Zig 0.15.1 as described in
[building](building.md#server-agent-linux), then build it (or download a release
when one exists):

```sh
git clone <this repository> gamelink && cd gamelink
bash scripts/build-agent.sh amd64 # use arm64 for an ARM server
sudo install -m 0755 dist/gamelink-agent-linux-amd64 /usr/local/bin/gamelink-agent
gamelink-agent version
```

Create a dedicated user and the configuration directory (recommended, so the
agent is not running as you or as root):

```sh
sudo useradd --system --create-home --home-dir /var/lib/gamelink-agent --shell /usr/sbin/nologin gamelink
sudo -u gamelink env GAMELINK_AGENT_DIR=/var/lib/gamelink-agent/config gamelink-agent init
```

For the rest of this guide, run agent commands as that user with
`GAMELINK_AGENT_DIR` set (or pass `--dir`). To make it painless:

```sh
alias gl='sudo -u gamelink env GAMELINK_AGENT_DIR=/var/lib/gamelink-agent/config gamelink-agent'
```

## B. Run Minecraft Java on the same machine

Run your server as usual. Make sure it listens on this machine, which is the
default (`server-port=25565` in `server.properties`). **Do not** port-forward it
on your router and you do not need to change firewalls: GameLink reaches it
through the loopback address.

If the server is in Docker or Pterodactyl, publish its port on the host and use
`--dest` below (for example `--dest 172.18.0.2:25565`).

Then tell the agent about it:

```sh
gl games add --type minecraft-java --name "Our Minecraft"
```

Output:

```
Added game "our-minecraft" (Our Minecraft)
  tcp port 25565 in the tunnel -> 127.0.0.1:25565
  relay: New York City
Nobody can reach it yet: no devices are approved.
```

(Your nearest public relay is picked automatically. ✅ To use a relay of your
own, see [run your own relay](self-hosted-relay.md) before you invite friends: a
game keeps the relay it was added with.)

The game port stays unreachable until the host approves at least one device. Issuing an invitation enables join requests. ✅

## C. Install GameLink on the friend's Windows PC

Run `gamelink.exe` (build instructions: [building.md](building.md)). It is not
code-signed yet, so Windows SmartScreen shows "unknown publisher": choose
*More info*, then *Run anyway*, only if you got the file from someone you trust.

On first start GameLink creates this PC's **device key** and stores it
encrypted for the current Windows user. Nothing is sent anywhere.

## D. Share a private invitation (host)

```sh
gl invite --game our-minecraft
```

The invitation is one long line beginning with `glink1.`. It contains the
game's Tailcat address. Share it by direct message or in person, and keep it out
of public channels, streams, screenshots, and GitHub issues. ✅

## E. Start the agent (host)

Foreground, to try it:

```sh
gl serve
```

As a service (recommended): see
[`config/examples/gamelink-agent.service`](../config/examples/gamelink-agent.service),
then:

```sh
sudo cp config/examples/gamelink-agent.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now gamelink-agent
gl status
```

The unit's sandbox settings were tested by running `serve` under the same
properties with `systemd-run --user` (not as a root system service). Note that
`AF_NETLINK` must stay in `RestrictAddressFamilies`; without it the agent cannot
enumerate network interfaces and the game fails to start. 🟡

`gl status` shows each game, its approved device count, whether it is serving,
and the number of accepted and denied connections. ✅

## F. Import the invitation and request access (friend)

In GameLink: **Servers → Add server → Import invitation**, paste the whole
`glink1.…` text. GameLink shows the name, game and port for confirmation (never
the secret). Press **Add server** in the dialog, then press **Join** on the new
server's card. (If you have set Minecraft's program in **Settings → Local game
executables**, the card shows **Play** alongside **Join only**. Play connects
and starts the game.)

The first attempt shows **No response** until the host approves your device. Let
the host know when you clicked **Join**. The agent must be running for the
attempt to reach it. Choose **Keep trying** to repeat the attempt every 20
seconds for up to five minutes. Anything else you do in GameLink stops it. ✅

Importing an invitation for a server you already have updates it and keeps its
name and local port, but replaces its address. Do that only if the host sent you
the invitation. If the host made a new invitation, GameLink asks whether to
**Replace** the old entry or **Add as new**. Replace it only if the host told
you about the new invitation.

## G. Approve the request (host)

```sh
gl requests list --game our-minecraft
gl requests approve 1 --label "Sam's PC"  # use the ID shown for your friend
```

Before approving, compare the request's public key with the key your friend
copies from **People** → **Copy Public Key**. Dismiss an unwanted entry with
`gl requests dismiss <id>`. GameLink then ignores that device for the game
until you rotate its invitation.
You can also approve a key directly with
`gl devices approve --game our-minecraft --key <public-key>`. ✅

The optional [Pterodactyl Host screen](pterodactyl.md) also lets an authenticated
host administrator approve their current device and import a game.

If the first attempt timed out and **Keep trying** is off, the friend clicks
**Try again** after the agent reloads. The card shows **Connected**, the network path
(**Direct** or **Relay**), latency and the local
address (normally `127.0.0.1:25565`). Each saved server keeps the same local
port between sessions. If that port is busy, GameLink shows the temporary
address for this connection and keeps the stable port for the next join. ✅

For Minecraft Java, **Check** asks the server for its status, as the game's own
server list does. The card shows **Online** when it answers. A server with
`enable-status=false` never answers, so its card shows **Host online, game
status unknown** although players can join. A result keeps its age and stops
counting as current after ten minutes.

GameLink does not check a server by itself while you play over the relay that
the server also uses, because that could make your game lag.

For Factorio, **Check** sends a UDP ping through the tunnel using your approved
device. The card shows **Online** when Factorio replies and **Host online,
game status unknown** when the agent answers but the ping is inconclusive.

To get notified after a server comes online, turn on **Settings → Notify me
when servers come online**. GameLink checks saved servers about every two
minutes while open. Each check reveals to the host's agent that your device
is online. The first result establishes a baseline. GameLink sends a local
OS notification after an observed offline-to-online change, at most once per
server every ten minutes. For custom games and Java servers that hide their
status, the check measures whether the host answers, and the notification says
so.

## H. Connect from Minecraft Java (friend)

With Minecraft closed, turn on **Settings → Add GameLink servers to
Minecraft's multiplayer list**. GameLink adds your Java servers to the
default `.minecraft/servers.dat`. For Prism, enter the full path to Prism's
`instances` folder to sync its existing instances too. GameLink backs up an
existing list to `servers.dat.gamelink-backup` before modifying it and skips
files it cannot read. Turning the setting off or deleting a server removes
the corresponding GameLink entries. Rename a server in GameLink, not in
Minecraft: a renamed entry counts as your own, so GameLink adds a new one and
leaves yours alone.

Click **Join** or **Play** in GameLink, then select **Our Minecraft (GameLink)**
under **Multiplayer**. If the stable port was busy, GameLink updates the entry
to the temporary port it is using. With the list setting off, you can use
**Multiplayer → Add Server** or **Direct Connection** and enter the address
shown on the card.

🟡 *Verification covers generated server-list fixtures and the tunnel's TCP
echo tests. Real Minecraft gameplay has not been exercised.*

Tip: the server's `online-mode` and whitelist are separate from GameLink. Keep
`online-mode=true` unless you know why you are changing it, and consider also
using Minecraft's whitelist.

## I. Revoke access or replace an invitation (host)

```sh
gl devices revoke --game our-minecraft --key nodekey:<the key>
```

A running agent applies it within a few seconds: the revoked device's open
sessions end and it can no longer connect. Other approved devices stay in the
game. ✅

`gl devices rename --game our-minecraft --key <key> --label "Sam's PC"` changes
only the name you remember a device by. `gl activity` lists who asked to join,
who was approved, renamed or removed, and when they started to play. A running
agent records this, so changes made while it is stopped appear when it starts.

If the invitation leaked, issue a replacement:

```sh
gl invite rotate --game our-minecraft
```

Rotation ends sessions on the old address after the agent reloads. Existing
device approvals carry over. Share the new invitation privately and have every
friend import it and choose **Replace**.

For a time-limited invitation, use
`gl invite --game our-minecraft --expires 24h`. This rotates the address
immediately in the config. When the 24 hours end, the agent drops that identity
and closes existing sessions, including sessions for approved devices. Rotate
again to resume access. Expiring invitations require an updated client.

---

## Factorio and legacy Bedrock forwarding (UDP) 🟡

Both use UDP. The ordinary UDP path (datagram boundaries, several local
endpoints, the 1232-byte size limit, unauthorized keys, and port release on
disconnect) is tested with an echo server, including over a relay. The real
games have not been tested.

```sh
gl games add --type factorio --name "Our Factory"          # UDP 34197
gl games add --type minecraft-bedrock --name "Bedrock"     # UDP 19132
```

Then invite, join, and approve as above. In Factorio use **Multiplayer →
Connect to address** with the local address GameLink shows.

Known caveats for this legacy single-port mode:

- UDP datagrams larger than **1232 bytes** are dropped (counted in `gl status`
  as oversize drops). If a game uses larger datagrams it will not work yet.
- **Bedrock on Windows (Microsoft Store edition)** blocks connections to
  `127.0.0.1` by default. You may need to grant a one-time loopback exemption
  from an administrator prompt, which weakens a Windows protection for that app:
  `CheckNetIsolation LoopbackExempt -a -n="Microsoft.MinecraftUWP_8wekyb3d8bbwe"`.
  Unverified. Consoles need the separate Android LAN-to-LAN bridge, not a
  loopback address; see [Android Console Bridge](android-console-bridge.md).
- Latency-sensitive games are best on a **Direct** path. If GameLink says
  **Relay**, a NAT could not be traversed and traffic goes via a relay
  (slower but still encrypted end to end).

The Android Console Bridge is opt-in and changes the host to authenticated TCP
control plus UDP media on the configured Bedrock game tunnel. It supports
larger fragmented media datagrams than this legacy path, but Xbox and
PlayStation hardware behavior is not yet validated. Follow the separate guide
for host configuration, local Android build/install, privacy boundaries and
hardware checks.

## Troubleshooting

| Symptom | Likely cause |
|---|---|
| **No response** | Agent not running, not approved, wrong/old invitation, or the host has no outbound internet |
| **No connection to the relay** | Your own internet connection is down, or the relay's name cannot be looked up |
| **Invitation expired** | Ask the host for a new invitation and import it |
| Connected, but the game says refused/timeout | The game server itself is down or listens elsewhere. GameLink shows **Game server offline** when the agent cannot reach the destination |
| Works on Relay only | Strict NAT; normal. Latency will be higher |
| "stable port was unavailable" | Use the temporary address for this session, or release the stable port and rejoin |
| Host or `gl status` says "waiting for join requests" | Ask your friend to join, then check **People** on desktop or run `gl requests list --game <id>` on Linux |
| Friend's PC changed or reinstalled | New device key; approve the new key and revoke the old one |

For connection problems, turn on **Settings → Verbose network logging**, try
again and look at `gamelink.log` in the storage folder. It applies at once. Keys
and invitations are left out, but network addresses are not.

Collect a redacted report with **Diagnostics** in the app, or
`gl status` on the host. Neither contains keys or addresses.
