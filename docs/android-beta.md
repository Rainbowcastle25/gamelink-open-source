# GameLink Android internal beta

## Choose an invitation

Install this build on a 64-bit Android 8+ phone. Earlier `io.gamelink.app`
installs have a different identity and need fresh approval. The invite selects
the mode. Use a trusted host and test world, matching Minecraft versions and
a multiplayer-enabled account. Keep invites private. Both modes are experimental.

## Play on this phone

**Host.** Run a current Linux GameLink agent with manual NetherNet support
and Bedrock Dedicated Server (BDS). Use an ordinary `minecraft-bedrock` game
without `--console-bridge`. A host offering both modes needs a separate
ordinary game and approval. For example, if BDS advertises `192.168.1.20`,
uses TCP 19132 for signaling and has `server-udp-ports=19140-19145`, run
these commands under the same agent account and configuration directory.

```sh
# On an initialized agent, add the game once.
gamelink-agent games add --type minecraft-bedrock --id phone --name "Our world" \
  --dest 192.168.1.20:19132 --media-ports 19140-19145
# Replace the quoted placeholder with the full public key from the phone.
gamelink-agent devices approve --game phone --key '<phone-public-key>' --label "Phone"
gamelink-agent invite --game phone
```

Send the invitation privately. Keep `gamelink-agent serve` running (a running
service reloads changes). The agent must reach BDS at its advertised IPv4
address and media ports. See [setup and limits](bedrock-research.md#desktop-manual-server-connections).
Keep Minecraft authentication and allowlists enabled as appropriate. No
discovery port, router change or console is needed.

**Player**

1. On Wi-Fi or mobile data, open GameLink, tap **Copy public key** and send
   it to the host for approval. Paste the ordinary invite, tap **Import
   invitation** and select the server labelled **Play on this phone**.
2. Tap **Play on this phone**. Allow notifications for easy stopping.
   Wait for **Connected** and check for any Bedrock availability warning.
   **Unreachable** can mean the host is offline or approval is missing.
   Only apps on this phone can reach the local game listener.
3. Tap **Copy address** and note the displayed port (also available via
   **Copy port**). Leave GameLink running.
   Open Minecraft on this phone. Enable mobile data in Minecraft if prompted.
   Choose **Play → Servers → Add Server**, give it a name, paste `127.0.0.1`
   in **Server Address** and enter the displayed number separately in **Port**.
   Usually it is `19132`. Check each time, especially when reusing a saved entry.
4. Save and join. Confirm the expected world and verify any server trust
   prompt with the host. Leave the world and tap **Stop** in GameLink or the
   notification. After a network change, start again. Mobile data charges may apply.

For the first hardware test, move, place and break blocks, and keep playing
with Minecraft foreground for several minutes. Confirm Stop disconnects,
then reconnect. Repeat with Wi-Fi off on cellular. Report versions, network
type, the last successful step, any address or trust rejection and **Copy
safe diagnostics** privately. Do not send keys, invitations or signaling data.
See the [design and platform evidence](android-phone-join.md).

## Play on a console

1. Host the world with matching Bedrock versions. Follow the [Linux host
   setup](android-console-bridge.md#configure-the-linux-host), including
   `--console-bridge`, a reachable BDS LAN address, UDP discovery on 7551
   and the actual BDS media port range. Use a trusted host and a test world.
2. Install GameLink on a 64-bit Android 8+ phone. Choose **Copy public key**.
   The host approves that key for this game and privately sends the resulting
   invitation. Treat the invitation like a password. A normal Bedrock invite
   selects phone play.
3. Paste the invitation and choose **Import invitation**. Check the server
   and active home Wi-Fi (private IPv4, no VPN or client isolation). Grant
   local network access on API 37+. Allow notifications for the Stop action.
   If notifications are denied, use **Stop bridge** in the app.
   Consent only on a trusted LAN. Other devices on that network can use the
   phone's game approval while the bridge runs.
4. Tap **Start console bridge**. Once connected, open Minecraft on the
   console and look under **Play → Friends / LAN games**. Select the world.
   Game account authentication and server allowlists still apply. Connected
   means the bridge received an advertisement, not that a player joined.
5. If unreachable, check the host, approval and BDS discovery. If the host
   rotated the invitation, remove the old entry and import a fresh one.
   Tap **Stop bridge** or **Stop** in the notification. A Wi-Fi change
   requires a new start. Report phone/console models, versions, outcome and
   **Copy safe diagnostics** privately. Never send invitations or keys in a
   bug report. Use the [hardware checklist](android-console-bridge.md#hardware-validation-checklist)
   to record discovery, play, disconnection and battery results separately.

## Build and signing

Use the [Android prerequisites](building.md#android-console-bridge).
From the repository root, `bash scripts/build-android.sh` builds the Rust
libraries, production-tagged gomobile AAR, debug APK and lint report. Then
run `cd apps/android && ./gradlew --no-daemon :app:bundleRelease`.
The bundle is `apps/android/app/build/outputs/bundle/release/app-release.aab`.
Rebuild native inputs after Go or Rust changes.

Gradle reads `ANDROID_KEYSTORE_PATH` (absolute path),
`ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` and `ANDROID_KEY_PASSWORD`
from the environment or user Gradle properties. Keep keys and credentials
outside the checkout. Omit all four to build unsigned. Partial settings fail.
The version name comes from the agent Cargo manifest, which releases keep
in sync with the desktop. `ANDROID_VERSION_CODE` defaults to 1 locally.
The [workflow](../.github/workflows/android-release.yml) uses 1000 plus its
run number, reserving 1 through 1000 for local builds. GitHub **Re-run**
reuses that number, so Play won't accept the bundle over an earlier upload
with the same version code. Start a **new run** instead. If replacing the
workflow resets its counter, raise the offset above the last Play version code.

The job follows the same rules as the other release jobs. It restores no shared
caches and uses only actions that `scripts/test-release-gates.py` allows, with
JDK 21 and the Android SDK from the runner image.

Tags and manual builds share one queue to avoid overlapping Play edits.
GitHub keeps one running and one pending build. A new run replaces an older
pending one, even for a tag. Let the queue clear before dispatching.

## Rain's Play Console checklist

1. Confirm that `privacy@ensignenterprises.com` receives mail or change the
   contact in [PRIVACY.md](../PRIVACY.md) before publishing the policy URL.
2. Confirm **com.ensignenterprises.gamelink** before the first Play upload.
   Decide whether to include phone play after reviewing foreground-service
   eligibility below. The package can be changed until the first upload.
   Keep the Kotlin/JNI namespace unchanged.
   Create GameLink under **ENZIGN ENTERPRISES LLC**, complete developer
   verification and select Play App Signing. Keep the upload key separate
   from Google's app signing key.
3. Generate a dedicated upload keystore outside the repository, protect it
   and back it up. Create the **android-beta** GitHub environment, restrict
   it to reviewed master and trusted release tags, and add
   `ANDROID_KEYSTORE_BASE64` (base64 of the binary keystore),
   `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`.
   Never expose these in a terminal transcript or artifact.
   GitHub creates a missing environment without any restriction the first time
   a job names it, and any `v*` tag starts this job. If **android-beta** already
   exists, restrict it before you add the secrets.
4. Leave `PLAY_SERVICE_ACCOUNT_JSON` unset for the first release. After
   merging, dispatch **Android beta bundle** on master. Pushing a
   `v*` tag also triggers this job and other repository release workflows.
   Without `ANDROID_KEYSTORE_BASE64`, tag pushes skip signing and artifact
   upload with a notice. Manual builds require all four secrets.
   Use manual dispatch for beta-only builds. Download and unzip the
   `gamelink-<run number>-aab` artifact within seven days. It contains
   `app-release.aab` with a verified upload signature and `privacy.html`.
   Signed artifacts in a public repository are publicly downloadable.
5. Use GameLink as the title and mention Minecraft only for compatibility.
   Prepare the store listing (name, descriptions, icon, feature graphic,
   phone screenshots, category, contact and feedback address). Complete
   applicable App content prompts including ads, audience, rating and app
   access. Describe the hardware and provide safe reviewer access if asked.
   Keep console compatibility labelled experimental.
6. Publish `privacy.html` at a stable public, non-geofenced URL and enter it
   in Play Console. To generate the page locally, run
   `python3 tools/android-privacy.py > privacy.html`. The app includes
   the same text offline. Complete the foreground-service declaration and
   review Data safety as described below.
7. In **Testing → Internal testing**, manually create the first release with the signed AAB
   and test notes. Review warnings, select an email list or Google Group
   (up to 100 testers), roll out internally and share the opt-in link.
   Install from Play with a listed account and run the session above.
   Google [allows internal tests before setup is complete](https://support.google.com/googleplay/android-developer/answer/9845334).
   Finish outstanding listing and policy items before wider distribution.
8. **Optional, after the first rollout.** Enable the
   [Google Play Android Developer API](https://developers.google.com/android-publisher/getting_started)
   in a Google Cloud project. Create a dedicated service account. In Play
   Console invite its email with access to GameLink only and permission to
   release to testing tracks. Grant no production or admin access. Store its
   complete JSON key as `PLAY_SERVICE_ACCOUNT_JSON` in **android-beta**.
   Require environment approval to review each upload, including desktop tags.
   Avoid simultaneous manual Play edits.

With the JSON configured, every signed dispatch and eligible `v*` tag saves
the artifact first, then [rolls it out](../tools/play-upload.sh) to **internal**
testers only. Without it the workflow logs a notice and keeps the artifact.
An invalid credential or failed upload fails the job. Inspect Play before a
retry and start a new run if the version code was already used.
If Play requests `changesNotSentForReview`, review outstanding changes in
Publishing overview and resolve them before retrying. The workflow never
changes review settings for you.

### Policy checks (December 12, 2026)

- Play [requires API 36 or later](https://support.google.com/googleplay/android-developer/answer/11926878)
  for new phone apps. GameLink targets 37, minimum 26, arm64 and x86_64.
- The manifest declares `FOREGROUND_SERVICE` and
  `FOREGROUND_SERVICE_CONNECTED_DEVICE`. The service uses `connectedDevice`
  for live network interaction with a console or remote game host. The
  console multicast lock uses
  `CHANGE_WIFI_MULTICAST_STATE`, a qualifying
  [Android prerequisite](https://developer.android.com/develop/background-work/services/fgs/service-types#connected-device).
  In [App content](https://support.google.com/googleplay/android-developer/answer/13392821)
  describe continuous data transfer to an external console for Console Bridge.
  Deferral prevents discovery and interruption drops the session. Supply a
  video showing setup, user start, device interaction, notification and Stop.
  Hide keys and invitations.
- **Rain's decision before the first upload.** Phone play connects Minecraft
  on the same phone to a remote game server. Whether Play accepts that as
  external device interaction under `connectedDevice` is unresolved.
  Confirm eligibility and document the actual phone flow with its own video,
  or hold phone play back and ship the console-only build. A different service
  type would need a separate implementation and declaration review.
- [Data safety](https://support.google.com/googleplay/android-developer/answer/10787469)
  is exempt while exclusively on internal testing. Complete it before a
  closed, open or production release. Review public identifiers, network
  metadata, host and relay recipients, encryption and retention against
  [User Data policy](https://support.google.com/googleplay/android-developer/answer/10144311).
  Absence of publisher analytics alone does not settle the form.

## Phone play verification

On the API 37 x86_64 emulator with 16 KiB pages, all eight [sandbox
tests](android-sandbox-tests.md) passed with network and fixture checks
enabled. The phone test called the mobile binding against a local Tailcat
relay and the Linux agent in front of a synthetic Bedrock endpoint. With
TCP 19132 occupied, the reported fallback handled GET and POST signaling
and a 4096-byte UDP echo for both loopback and active-interface offers.
Stop released both ports. Console discovery then connected and released
UDP 7551. The private fixture used the test relay opt-in and LAN permission.

A separate UI smoke test revoked LAN permission, imported an ordinary
invite, started phone play without Wi-Fi consent, saw **Unreachable** for
an offline relay and stopped the service. A console invite still showed
the Wi-Fi trust and LAN permission gates. The connected copy buttons and
Minecraft paste remain manual checks.

This verifies forwarding. No Android Minecraft client, real BDS, physical
device, cellular carrier, background gameplay or console was tested.
Loopback acceptance, authentication and sustained play remain open.

## Earlier Console Bridge and signing checks (PR #30)

- `python3 scripts/test-android-release.py` compared the generated HTML to
  the app policy and exercised missing and malformed credentials, internal
  rollout and cleanup after a rejected track update using offline responses.
  It did not contact Play.

- `bash scripts/check.sh android` built the AAR, Rust JNI, debug APK and
  instrumentation APK and passed dependency exclusions and lint. Lint had
  four dependency update warnings and no errors.
- Ran `:app:bundleRelease` without secrets and confirmed it was unsigned.
  Partial signing settings failed configuration as expected.
  Then ran the workflow's signing step locally with a fresh temporary JKS
  outside the repository and example run number 73. The JAR signature
  verified and the certificate fingerprint matched the generated key.
  Deleted the keystore. **Do not upload the test bundle.**
- Bundletool 1.18.3 validated the signed AAB. Its manifest showed the new
  application ID, version 0.2.0 (73), min/target 26/37 and the connected
  device service. The bundled policy matched this repository byte for byte.
  Bundle configuration requested 16 KiB alignment and NDK `llvm-readelf`
  showed 16 KiB LOAD alignment for all six native files across both ABIs.
  `zipalign -c -P 16 4` passed for the debug APK.
- Actionlint checked the workflow. Go vet, the untagged Go suite including
  synthetic Bedrock media and device rejection over Tailcat, the frontend
  checks (113 tests), secret scan and dependency safety tests passed.
  The Go race suite, Rust tests, formatting and both Clippy runs passed.
  The project playtest harness reported UNWIRED.
- Installed the debug and test APKs on an API 37 x86_64 emulator with 16 KiB
  pages. Granted Nearby devices and notification access through the system
  prompts. All eight [sandbox tests](android-sandbox-tests.md) passed with
  `network=true` and `fixture=true`, covering Keystore storage, JNI, server
  eligibility, Wi-Fi selection, policy packaging, identity/error redaction,
  DNS/TLS and a local Tailcat connection to synthetic discovery. The path
  initially read `unknown`. Stop released UDP 7551.

A separate local UI smoke test opened and closed the privacy dialog, imported
a generated bridge invite, granted Wi-Fi consent, started the service against
an offline test host, observed **Unreachable** and stopped it. A first attempt
with simulated keystrokes was rejected. Setting the complete invitation in
the field in one operation succeeded. That build only accepted bridge invitations.

**Unverified** — no real Minecraft client, BDS, physical phone, Xbox or
PlayStation session. Screen-off reliability, network changes and revocation
during real play, direct versus relay gameplay, multiple consoles, heat and
battery use need hardware checks. The GitHub job has not run on Actions.
There has been no Play upload, Play review or Play-delivered install.
