# GameLink Android privacy policy

Effective December 31, 2026

ENZIGN ENTERPRISES LLC publishes GameLink. Contact privacy@ensignenterprises.com with privacy questions.

## On this phone

GameLink creates a device key and saves the private key and imported server invitations in encrypted, backup-excluded app storage protected by Android Keystore. These identify the phone to a host and let it reconnect. The bridge uses the active Wi-Fi interface, local address and subnet to limit discovery and forwarding to that network. The ongoing notification lets you stop the bridge.

## While you use the bridge

You give the host your public device key for approval. GameLink also presents that key to the host each time it connects, so an unapproved phone can appear there as a join request. The host can keep a history of requests, approvals and when an approved device plays. Starting the bridge lets devices on the selected Wi-Fi discover the shared world and use that approval. Only start it on a trusted network. The phone forwards discovery, connection information and game traffic between those devices and the chosen host. The host and game server can receive device identifiers, session information and player data needed for the game. Their operators and the game's account provider have their own privacy practices.

The phone uses DNS, connection discovery services and Tailcat relays to reach the host. The invitation selects third-party public DERP relays or a host-selected relay. Network operators and relays can see connection metadata such as IP addresses, timing and traffic volume. Relays can also see public routing keys. The tunnel encrypts traffic between phone and host, including when relayed. LAN discovery is visible on the local network.

GameLink requires no GameLink account and includes no advertising, analytics or automatic crash reporting. We do not operate a database of your sessions or sell your data. Copying the public key or diagnostics puts that information on the system clipboard. You choose whom to send it to.

## Stopping and deleting

Stop ends forwarding. Remove deletes a saved server invitation. Clear app storage or uninstall to delete all local records, including the device identity. A new identity needs host approval. Ask the host to revoke the old key and contact the relevant server or network operator about records they retain. Deleting local data cannot erase copies already shared.
