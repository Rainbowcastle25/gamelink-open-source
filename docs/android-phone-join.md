# Playing Bedrock on the Android phone

## Decision (December 12, 2026)

Use **Play → Servers → Add Server** with `127.0.0.1` and the port shown by
GameLink. Reuse the desktop Bedrock tunnel inside the Android foreground
service. This is a small enough beta to test with a synthetic server before
asking for a physical phone test. No VPN, host protocol change, port forwarding
on the router or LAN listener is needed.

## Why this path

- [Mojang's NetherNet guide](https://mojang.github.io/bedrock-protocol-docs/guides/nether-net-onboarding-guide/)
  specifies HTTP metadata and SDP offer/answer, then ICE checks and encrypted
  UDP media. [Geyser's setup guide](https://geysermc.org/wiki/geyser/setup/)
  also distinguishes current TCP plus UDP from legacy UDP-only RakNet and
  describes Android hosting and same-device Bedrock connections to
  `127.0.0.1`. [Microsoft's Add Server example](https://learn.microsoft.com/en-us/minecraft/creator/documents/bedrockserver/getting-started?view=minecraft-bedrock-stable)
  uses that address on Windows. Its loopback exemption is Windows-specific.
  These are reasons to test manual entry. They do not establish that the
  current Android client will accept the address and loopback ICE candidates.
- [bedrockproxy](https://github.com/paddedhelmets/bedrockproxy#readme) lists
  Android manual entry and reports a mobile join through its HTTP relay.
  There is no documented guarantee of self-discovery over loopback. Friends /
  LAN uses a different discovery and signaling flow, and the [console
  path](android-console-bridge.md) requires a real Wi-Fi subnet. Keep it
  separate. If the game rejects loopback, record the failing step and revisit
  the design before considering a VPN or a broader listener.
- [Ordinary invites](../shim/invite/invite.go) encode `minecraft-bedrock`,
  UDP, a tunnel port and a secret Tailcat address. With `consoleBridge`
  absent or zero the [agent](../shim/agent/main.go) and
  [transport server](../shim/transport/server.go) already support manual
  NetherNet on the same tunnel port as legacy UDP. Version 1 selects console
  discovery and media instead. Before this change the [mobile runtime](../mobile/runtime.go)
  only started the latter. Check the mode against the parsed invite again at
  start. Never accept a destination from the phone.

## Implementation and boundaries

Reuse the Keystore records and select the mode from the invitation. Start one
cancellable [transport.Join](../shim/transport/client.go) with the approved
device key. Prefer 19132, use the actual TCP/UDP fallback port if busy and
copy the address separately for Minecraft's two fields. Show agent availability
and BDS capability separately. Neither proves a player joined. Other local
apps could use this approval while the tunnel runs. Stop closes all sockets.

The [manual relay](../shim/bedrock/bridge.go) handles GET /v1/join and POST
/v1/join/{networkId}. It rewrites permitted IPv4 UDP candidates, preserves
identity and fingerprints, and carries each negotiation's datagrams over its
own authenticated Tailcat stream. The listener accepts only 127.0.0.1 or
localhost. If a port is supplied it must match the listener. Requests with
`Origin` or `Sec-Fetch-Site` headers are rejected. This reduces browser access
but cannot authenticate the local app. The host pins candidates to the configured
BDS address and bounded media ports. A plain UDP forward misses signaling and
has a 1232-byte limit. See [host configuration](bedrock-research.md#desktop-manual-server-connections).

Android restricts Go interface enumeration. Use the existing [Android
interface provider](../mobile/platform_android.go) with the default network's
[link properties](https://developer.android.com/reference/android/net/LinkProperties)
for local candidate validation. Allow loopback and actual local IPv4 only.
If the interface lookup fails, only loopback candidates are eligible. The
network handle, address and prefix determine when to stop. A DHCP lease
renewal with the same network and addressing does not require a restart.
Wi-Fi and cellular should both work with an IPv4 candidate and internet
connectivity. IPv6-only offers and seamless handoff are outside the beta.

[Launch the foreground service](https://developer.android.com/develop/background-work/services/fgs/launch)
from the visible activity. Keep the ongoing notification and Stop while
Minecraft is foreground. Reuse [connectedDevice](https://developer.android.com/develop/background-work/services/fgs/service-types#connected-device)
for live interaction with the remote host. Review Play eligibility for this
use before distribution. Process death requires manual restart. No multicast
or Wi-Fi locks in phone mode. Android's [local network definition](https://developer.android.com/privacy-and-security/local-network-definition)
excludes cellular and does not list loopback. Reserve the [API 37 LAN
prompt](https://developer.android.com/privacy-and-security/local-network-permission)
for consoles. A private test relay on the emulator needs separate permission.

## Evidence needed

Test both invitation types, cancellation, occupied ports, redaction and
cleanup. On the emulator, drive an ordinary invitation through a local Tailcat
relay to synthetic HTTP signaling and UDP media, then rerun console discovery.
Only real Android Minecraft and matching BDS can establish address acceptance,
account authentication, candidate selection, background survival and play.
Test Wi-Fi and mobile data separately using the [beta guide](android-beta.md).
