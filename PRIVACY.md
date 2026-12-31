# GameLink Android privacy policy

Effective December 31, 2026

ENZIGN ENTERPRISES LLC publishes GameLink. Contact privacy@ensignenterprises.com with privacy questions.

## On this phone

GameLink creates a device key and saves the private key and imported server invitations in encrypted, backup-excluded app storage protected by Android Keystore. These identify the phone to a host and let it reconnect. Phone play uses the active network and local address to route game traffic. Console Bridge uses the active Wi-Fi interface, local address and subnet to limit discovery and forwarding to that network. The ongoing notification lets you stop either connection.

## While you play

You give the host your public device key for approval. GameLink also presents that key to the host each time it connects, so an unapproved phone can appear there as a join request. The host can keep a history of requests, approvals and when you start to play on this phone. It does not record play through Console Bridge.

When you play on this phone, GameLink opens a local connection for Minecraft and forwards signaling and game traffic to the chosen host. Other apps on this phone could use the same approval while it runs. Phone play does not advertise the world on Wi-Fi.

Starting Console Bridge lets devices on the selected Wi-Fi discover the shared world and use that approval. Only start it on a trusted network. The phone forwards discovery, connection information and game traffic between those devices and the chosen host.

In both modes, the host and game server can receive device identifiers, session information and player data needed for the game. Their operators and the game's account provider have their own privacy practices.

The phone uses DNS, connection discovery services and Tailcat relays to reach the host. The invitation selects third-party public DERP relays or a host-selected relay. Network operators and relays can see connection metadata such as IP addresses, timing and traffic volume. Relays can also see public routing keys. The tunnel encrypts traffic between phone and host, including when relayed. LAN discovery is visible on the local network.

GameLink requires no GameLink account and includes no advertising, analytics or automatic crash reporting. We do not operate a database of your sessions or sell your data. Copying the public key, local server address, port or diagnostics puts that information on the system clipboard. You choose whom to send it to.

## Stopping and deleting

Stop ends forwarding. Remove deletes a saved server invitation. Clear app storage or uninstall to delete all local records, including the device identity. A new identity needs host approval. Ask the host to revoke the old key and contact the relevant server or network operator about records they retain. Deleting local data cannot erase copies already shared.
