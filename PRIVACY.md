# GameLink for Android privacy policy

Updated December 31, 2026

ENZIGN ENTERPRISES LLC publishes GameLink.

This policy covers the GameLink app for Android. The app connects you to a Minecraft Bedrock server that someone you know hosts. With phone play, you play on this phone. With Console Bridge, a console on the same Wi-Fi plays through this phone. You don’t need a GameLink account. The app has no advertising, analytics or automatic crash reporting. We don’t operate a database of your sessions or sell your data.

## On this phone

GameLink creates a device key that identifies this phone to a host. It saves the private key and the server invitations you import, including each server’s name, in encrypted app storage protected by Android Keystore. This storage is left out of Android backups and device transfers.

Phone play uses your active network and local address to route game traffic. Console Bridge uses the active Wi-Fi interface, local address and subnet to limit discovery and forwarding to that network. While either one runs, a notification lets you stop it, if you allow notifications.

## What the host receives

You give the host your public device key so they can approve this phone. The app also presents that key each time it connects. If the phone isn’t approved yet, the host’s GameLink software can list the key with the times and number of attempts.

That software can also keep a history of requests, approvals and removals, and of when Minecraft on this phone tries to join, even if the join fails. The history can include the phone’s key and the name the host gives it. It doesn’t record play through Console Bridge.

To find a direct route, the phone and the host exchange their network addresses. The host’s computer can therefore learn this phone’s public and local IP addresses.

The host and the game server can also receive session information and the player data the game needs. Their operators and the game’s account provider have their own privacy practices.

## While you play

When you play on this phone, GameLink opens a local connection for Minecraft and forwards its connection information and game traffic to the host. Other apps on this phone could use the same approval while it runs. Phone play doesn’t advertise the world on Wi-Fi.

Console Bridge lets devices on the selected Wi-Fi discover the shared world and use this phone’s approval. The phone forwards discovery, connection information and game traffic between those devices and the host. Other devices on the Wi-Fi can see the discovery messages, so only start it on a network you trust.

## Relays and networks

The phone looks up the relay’s address with DNS if needed, and contacts the relay to reach the host and find a direct route. The host’s invitation sets which relay is used. By default it is one of the public relays run by Tailscale, whose own privacy policy covers them. A host can choose a different relay instead.

The tunnel encrypts traffic between the phone and the host, including when it goes through a relay. A relay’s operator can’t read that traffic, but can see connection metadata: IP addresses, the public keys of the phone and host, timing and traffic volume. Network operators can see IP addresses, timing and traffic volume too.

## What you copy

The app’s copy buttons put your public key, the local server address, the port or diagnostics on the system clipboard. Diagnostics list the app version, Android version, connection state, whether the connection is direct or relayed, number of console sessions and whether Wi-Fi is available. The app doesn’t send them to us. You choose who gets them.

## Google Play

If you install or test the app through Google Play, Google may give us download counts, crash reports and feedback you send, under its own privacy policy and your device’s settings.

## Stopping and deleting

Stop ends forwarding. After that, Remove deletes a saved server invitation. To delete everything the app keeps on this phone, including the device key, clear its storage in Android settings or uninstall it. A new device key needs the host’s approval again.

Deleting data on this phone doesn’t erase what others already received. Ask the host to revoke the old key, and contact the host, game server or network operator about records they keep.

## Contact

For questions about the app or this policy, email privacy@ensignenterprises.com. Don’t send invitations or private keys.
