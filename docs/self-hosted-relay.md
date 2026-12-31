# Run your own relay

GameLink connects two devices directly when it can. A relay helps them find each
other and carries the traffic when no direct path works. By default GameLink
uses the public Tailcat relays. You can run your own instead.

Most hosts do not need this. It makes sense if you do not want the public relay
operators to see which device keys talk to each other, or if you want a relay
close to your friends.

The relay is **a separate public server that you choose to run**, for example a
small rented VPS. It needs open inbound ports. Your game server and your home
router do not: GameLink still never opens a port on them. Do not forward ports
at home to run a relay there.

The relay program is Tailscale's `derper`. GameLink does not ship or update it.
This guide uses `derp.example.com` as the relay's name. Replace it everywhere.

## What you need

- A Linux server with a public IPv4 address, and IPv6 if you have it.
- A DNS name for it: an `A` record, and an `AAAA` record only if IPv6 works.
- These inbound ports, open in the server's firewall and in your provider's:

| Port | Why |
|---|---|
| 443/TCP | The relay itself, over TLS. GameLink always uses this port |
| 3478/UDP | STUN. Devices ask it for their own public address, which a direct connection needs |
| 80/TCP | Lets `derper` get its Let's Encrypt certificate |

These are fixed. `--relay-host` takes a host name only, and friends' apps reject
an invitation whose relay uses another port.

The name must resolve to public addresses only. Friends' apps refuse a relay
name with a private address among its answers. Use real DNS. In our Linux test,
a name from `/etc/hosts` was refused too.

The certificate must be valid for the name and come from a public authority.
There is no option to accept a self-signed one.

Give the relay its own server or at least its own address. `derper` cannot sit
behind an HTTP reverse proxy or a CDN, because it switches from HTTP to its own
protocol inside the TLS connection.

If 3478/UDP is blocked, the relay still works, but GameLink has no other STUN
server to ask. Expect fewer direct connections and more traffic on your relay.

## Install derper

Build the version that GameLink itself uses. In a checkout of the GameLink
release you run, with the Go version from `go.mod`:

```sh
version="$(go list -m -f '{{.Version}}' tailscale.com)"
GOBIN="$PWD/bin" CGO_ENABLED=0 go install "tailscale.com/cmd/derper@$version"
go version -m bin/derper | grep -w mod     # shows the version you built
```

`derper -version` prints `ERR-BuildInfo` for a build made this way. Use the
`go version -m` line instead.

You can build on another computer. Copy `bin/derper` to the relay server, then:

```sh
sudo install -m 0755 derper /usr/local/bin/derper
sudo install -d /etc/derper
echo '{"PerClientRateLimitBytesPerSec": 2000000, "PerClientRateBurstBytes": 1000000}' |
  sudo tee /etc/derper/rate.json
```

The rate file limits how fast each connected key may send, here to 2 MB per
second. A hosted game counts as one key for all its players, so do not set this
too low. Tailscale calls this feature experimental.

Create `/etc/systemd/system/derper.service`:

```ini
[Unit]
Description=DERP relay for GameLink
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/derper \
    -hostname=derp.example.com \
    -certmode=letsencrypt \
    -certdir=/var/lib/derper/certs \
    -c=/var/lib/derper/derper.key \
    -rate-config=/etc/derper/rate.json \
    -home=blank
ExecReload=/bin/kill -HUP $MAINPID
Restart=on-failure
RestartSec=5
LimitNOFILE=65536

# Run as a temporary user that can only write /var/lib/derper and may bind
# ports 80 and 443.
DynamicUser=true
StateDirectory=derper
StateDirectoryMode=0700
UMask=0077
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true
PrivateDevices=true
ProtectClock=true
ProtectHostname=true
ProtectKernelLogs=true
ProtectKernelModules=true
ProtectKernelTunables=true
ProtectControlGroups=true
ProtectProc=invisible
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX AF_NETLINK
RestrictNamespaces=true
RestrictRealtime=true
LockPersonality=true
MemoryDenyWriteExecute=true
SystemCallArchitectures=native
SystemCallFilter=@system-service

[Install]
WantedBy=multi-user.target
```

By running this you accept the Let's Encrypt terms of service. `derper` renews
the certificate itself. Start it:

```sh
sudo systemd-analyze verify /etc/systemd/system/derper.service
sudo systemctl daemon-reload
sudo systemctl enable --now derper
journalctl -u derper -n 20
```

The log should say `serving on :443 with TLS` and `STUN server listening`. From
another computer, check the certificate. The first request can take some seconds
while `derper` gets it:

```sh
curl -sS -o /dev/null -w '%{http_code}\n' https://derp.example.com/derp/probe   # 200
```

After changing `rate.json`, run `sudo systemctl reload derper`.

## Use it for a new game

```sh
gamelink-agent games add --type minecraft-java --name "Our Minecraft" \
  --relay-host derp.example.com
```

The output says `relay: Custom relay`. The agent does not contact the relay at
this point, so check the spelling. Then invite friends as usual. The invitation
carries the relay's name, so friends set nothing up. Their app warns that the
server uses a custom relay and shows its name.

Each game has its own relay setting. The desktop app's **Host** screen and
Pterodactyl's automatic registration cannot use your own relay for new games.

## Check that a game uses it

- **In a friend's app**, open the server's details. **Relay** shows
  `derp.example.com (custom relay)`. While connected, the app shows **Relayed**
  when traffic goes through that relay, or **Direct connection** when it only
  helped the two devices find each other. Both are fine.
- **On the relay server**, list who is connected. Each running game appears as
  `tailcat-server`:

  ```sh
  curl -s 'http://127.0.0.1/debug/clients/?all=1&format=json'
  ```

  `derper` answers `/debug/` only for requests from the server itself or from a
  Tailscale address. Others get an error.

`gamelink-agent status` does **not** show the relay. It also keeps saying
`serving` when the relay is down. Use it only to see that the agent runs the
game.

## Move an existing game

A game keeps the relay it was created with. `invite rotate` changes the game's
keys but keeps the relay, and no command changes it. You have to add the game
again:

1. Save the approved devices, and note the game's settings:

   ```sh
   gamelink-agent devices list --game our-minecraft --json > devices.json
   gamelink-agent games list --json
   ```

   The list does not show a description or Console Bridge options. Note those too
   if you used them.

2. Remove the game and add it with the same settings and `--relay-host`:

   ```sh
   gamelink-agent games remove our-minecraft
   gamelink-agent games add --id our-minecraft --type minecraft-java \
     --name "Our Minecraft" --relay-host derp.example.com
   ```

   This deletes the game's keys and approvals. Everyone is disconnected and old
   invitations stop working for good.

3. Approve each friend again with the `publicKey` from `devices.json`. A
   friend's device key does not change:

   ```sh
   gamelink-agent devices approve --game our-minecraft --key nodekey:... --label "Friend"
   ```

4. Send every friend the new invitation from
   `gamelink-agent invite --game our-minecraft`.

The same steps, without `--relay-host`, move a game back to the public relays.

If you only change the relay server's IP address, update DNS and keep the name.
Nothing else is needed.

## Upgrade

`derper` does not update itself. Build it again when a GameLink release changes
the `tailscale.com` version in `go.mod`, and when Tailscale publishes a security
fix. Then:

```sh
sudo install -m 0755 derper /usr/local/bin/derper
sudo systemctl restart derper
```

A restart breaks relayed connections for a moment. GameLink connects again by
itself, but a game may drop its players. Keep the server's operating system
updated too.

## What to know before you rely on it

**Anyone who finds the relay can use it.** `derper` accepts every key by
default, and the relay's name is public in certificate logs. Strangers cannot
read your traffic or join your games through it, but they can use your
bandwidth. The rate file limits each key, not the number of keys. Watch your
provider's traffic meter, especially if you pay for traffic.

**`derper`'s client checks do not fit GameLink well.**

- `-verify-clients` asks a local Tailscale client which keys belong to its
  network. GameLink keys belong to none, so it refuses every host and friend.
- `-verify-client-url` asks a web service that you write. It does work with
  GameLink keys, but GameLink provides no such service. It must know the key of
  every game and of every friend's device. A new friend's request to join never
  reaches you until you add their key to the service, and rotating an invitation
  changes the game's key. By default `derper` also lets everyone in when the
  service does not answer; `-verify-client-url-fail-open=false` changes that.

**The relay operator, now you, can see** the IP address and key of every
connected device, which keys talk to each other, when, and how much. The operator
cannot see the contents, which are encrypted between the devices. Your server
provider can see the IP addresses, times and amounts too.

**It is a single point of failure.** A game has one relay and does not fall back
to the public ones. While yours is down, nobody new can join and relayed
connections stop. Existing direct connections may survive for a while.

## What was tested

With the `derper` version from `go.mod`, on one Linux machine without internet
access: the unit above passed `systemd-analyze verify` and ran under systemd in
Debian 13 with these ports open, and reloading the rate file worked. With a test
certificate in place of Let's Encrypt, a GameLink agent and GameLink's own client
code connected both directly and through the relay, and an unapproved device's
request reached the host. The relay outage, `invite rotate`, moving a game and
both client checks behaved as described.

**Not tested:** getting a real Let's Encrypt certificate, a relay on a public
server, connections across real routers, and real games.
