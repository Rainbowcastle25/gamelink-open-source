# Signed release manifests

GameLink desktop and the Linux agent share a verifier for the release manifest
and its detached Minisign signature. The Windows NSIS install and Linux
AppImage use that manifest to offer one-click desktop updates.
Manually installed Linux agents can also stage and install a signed update
on explicit request. Apt installations use the signed repository below.

## Release files

A pushed `v*` tag starts [**Release build**](../.github/workflows/release.yml),
which uploads unsigned binaries. [**Sign release**](../.github/workflows/sign-release.yml)
uses `workflow_run`, so GitHub loads the workflow and its signing scripts and
pins from reviewed `master` code. The preflight confirms that the tag still
points to the successful build's commit and that the commit is on `master`.
It checks the embedded public pins and signer hashes before the signing job
can use the `master`-only `release` environment. A keyless job runs the Rust
client verifier before the draft job uploads the signed assets.

Merge the release commit to `master`, push an immutable `v*` tag on that
commit, wait for the draft and publish it after reviewing the assets.
The tag ruleset prevents updating or deleting release tags. See
[building and releasing](building.md#releasing) for the commands.

The signing script generates UTF-8 `release-manifest.json` with the following
schema. The version, date and digest below are examples.

```json
{
  "schemaVersion": 1,
  "version": "0.3.1",
  "releaseDate": "2026-11-17",
  "severity": "security",
  "releaseNotesUrl": "https://github.com/Rainbowcastle25/gamelink-open-source/releases/tag/v0.3.1",
  "artifacts": [
    {
      "name": "gamelink-agent-linux-amd64",
      "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    },
    {
      "name": "gamelink-agent_0.3.1_amd64.deb",
      "sha256": "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
    }
  ]
}
```

- `version` is the release's SemVer, without a leading `v`. Set the agent and
  desktop package versions in their respective `Cargo.toml` files to match it.
  GameLink compares SemVer precedence, including prereleases and excluding build
  metadata.
- `releaseDate` is the UTC calendar date when the workflow signs the release,
  in `YYYY-MM-DD` format.
- `severity` is `normal` by default. Set the annotated tag trailer
  `GameLink-Release-Severity: security` for fixes users should prioritize.
- `releaseNotesUrl` is an HTTPS URL without embedded credentials. Point it at
  the notes for this specific release.
- `artifacts` lists the published release assets and their SHA-256
  digests. Use unique asset basenames with ASCII letters, digits, periods,
  underscores or hyphens. Encode each digest as 64 hex digits.
  When the release tag supplies a summary, the manifest also lists
  `release-summary.txt`. Its digest covers the exact UTF-8 bytes of `notes`
  in `latest.json`, which lets GameLink display the summary without another GET.

The pipeline signs the exact manifest bytes, each raw agent binary and each
`.deb` using Minisign's default prehashed signature format. Each gets a
detached `.minisig`. To verify a downloaded asset, use the second line of the
signer's Minisign public file:

```sh
minisign -Vm release-manifest.json -P "$release_public_key"
minisign -Vm gamelink-agent-linux-amd64 -P "$release_public_key"
minisign -Vm gamelink-agent_0.3.1_amd64.deb -P "$release_public_key"
```

Tauri signs the Windows x64 NSIS installer and Linux x86_64 AppImage, producing
detached `.sig` files. The pipeline copies those signatures into `latest.json`
with tag-specific download URLs. The [Tauri feed][tauri-feed] and [GameLink
manifest feed][manifest] both use GitHub's latest stable release alias.
`SHA256SUMS` covers all other uploaded files, including the two feeds,
signatures, the license archive and the software bill of materials.

Once published, keep the artifacts and signed metadata immutable. Assign a
newer version for any change. GitHub's latest alias excludes prereleases.
Release builds always use the GitHub feed above. In debug builds only, you can
check a prerelease or a mirror by setting `GAMELINK_UPDATE_MANIFEST_URL` in the
environment before launching GameLink or running
`gamelink-agent update check`. Release builds ignore it. The URL must use HTTPS and have no
credentials, query or fragment. Serve the signature at the same URL with
`.minisig` appended. The asset limits are 64 KiB for the manifest and 4 KiB for
the signature.

[manifest]: https://github.com/Rainbowcastle25/gamelink-open-source/releases/latest/download/release-manifest.json
[tauri-feed]: https://github.com/Rainbowcastle25/gamelink-open-source/releases/latest/download/latest.json

## Software bill of materials

Releases after 0.2.0 include `GameLink-sbom.spdx.json`, an SPDX 2.3 document. It
lists the packages in each release file, with versions, package URLs, checksums
and licenses where they are known. The signed manifest and `SHA256SUMS` cover it.

- Each agent and installer has a `CONTAINS` entry for every Rust crate and Go
  module compiled into it for that platform. The desktop files add the npm
  packages in the front end. The Windows installer adds `WebView2Loader.dll`.
- Build tools, tests and packages for other platforms are left out.
- Go licenses come from
  [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md). `NOASSERTION` means the
  license is not recorded.
- **The AppImage also bundles Ubuntu system libraries, such as WebKitGTK and
  GTK, that the document does not list.** Their versions come from the build
  machine, not from this repository. The AppImage's entry says so too.
- C runtime code that the compilers add (musl, MinGW-w64, Zig) and the NSIS
  installer program are not listed.

For example, to list what the amd64 agent contains:

```sh
jq -r '(.packages | map({(.SPDXID): "\(.name) \(.versionInfo)"}) | add) as $names
  | .relationships[]
  | select(.spdxElementId == "SPDXRef-release-gamelink-agent-linux-amd64")
  | $names[.relatedSpdxElement]' GameLink-sbom.spdx.json
```

[`scripts/release_sbom.py`](../scripts/release_sbom.py) writes the document from
the lockfiles with `cargo tree`, `go list` and `package-lock.json`. The same
commit and toolchain give the same bytes. The release build stops if the
document does not describe exactly the staged files. Run
`python3 scripts/release_sbom.py` to print it for a checkout.

## Set up the signing keys

Use two key pairs. Tauri's signer wraps its Minisign key and signature
records in an extra layer of base64 and binds the release version in the
installer signature. Separate keys allow independent rotation and limit a
compromised key to one signing purpose.

Before the first release, generate the pairs in a private directory outside
the checkout. Minisign's `-W` creates a key for unattended signing. The Tauri
signer prompts for a password. Set a nonempty password and retain private
backups of both keys and the password.

```sh
keydir="$(mktemp -d)"
minisign -G -W -s "$keydir/manifest.key" -p "$keydir/manifest.pub"
npx --yes @tauri-apps/cli@2.12.4 signer generate --write-keys "$keydir/tauri.key"

sed -n '2p' "$keydir/manifest.pub" > release/keys/manifest.pub
cp "$keydir/tauri.key.pub" release/keys/tauri.pub
```

Commit the two public files. In GitHub, configure a deployment environment
named `release` with a deployment policy restricted to the `master` branch.
Only the signing job uses this environment. Add these GitHub Actions
environment secrets with the exact file contents or password.

| Secret | Value |
| --- | --- |
| `GAMELINK_RELEASE_SIGNING_KEY` | Full contents of `manifest.key` |
| `TAURI_SIGNING_PRIVATE_KEY` | Full contents of `tauri.key` |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Password set during Tauri key generation |

From an authenticated checkout, you can set the file secrets with
`gh secret set --env release GAMELINK_RELEASE_SIGNING_KEY < "$keydir/manifest.key"`
and `gh secret set --env release TAURI_SIGNING_PRIVATE_KEY < "$keydir/tauri.key"`.
Use `gh secret set --env release TAURI_SIGNING_PRIVATE_KEY_PASSWORD` to enter
the password interactively. The build and signing jobs require both public
files to be present and nonempty. The signing job also requires all three
environment secrets. Keep the tag ruleset that blocks updating and deleting
`v*` tags.

The pipeline passes the checked-in Minisign public key lines as
`GAMELINK_UPDATE_PUBLIC_KEYS` to both the agent and desktop builds. It injects
the checked-in Tauri key as `plugins.updater.pubkey` at build and bundle time.
Both workflows pin Actions to full commit SHAs. The build restores no caches,
because other CI jobs can write them. The build runner checks SHA-256 digests
for the Zig compiler and the fixed-release packaging downloads. The preflight
rechecks the two signer executables and inspects the AppImage, installer
payload and the raw and Debian-packaged agent binaries for the selected
pins. The signing runner rechecks the signer hashes and verifies each
installer signature against the Tauri pin and each agent, Debian package and
manifest signature against the Minisign pins. The next job runs the same Rust
manifest verifier as the clients, including
checks on the schema and metadata. Pull request validation runs the same
checks with freshly generated key pairs and pins.
Plain local builds without Minisign pins have release checks disabled.
Builds with Minisign pins and no Tauri pin can show signed notices with a link.
The notification feed URL override uses the same compiled-in pins. Automatic
installation uses the production Tauri feed and tag-specific GitHub asset URLs
embedded at build time.

## Publish the apt repository

Create a separate signing-only Ed25519 OpenPGP key with a two-year expiry
and an empty passphrase for GitHub Actions. Keep the private export and its
backup outside the checkout.

```sh
apt_keydir="$(mktemp -d)"
apt_signer='GameLink apt archive <apt@gamelink.invalid>'
gpg --homedir "$apt_keydir" --batch --pinentry-mode loopback --passphrase '' \
  --quick-generate-key "$apt_signer" ed25519 sign 2y
gpg --homedir "$apt_keydir" --armor --export "$apt_signer" > release/keys/apt.asc
gpg --homedir "$apt_keydir" --batch --with-colons --fingerprint "$apt_signer" \
  | awk -F: '$1 == "fpr" { print $10; exit }' > release/keys/apt.fingerprint
gpg --homedir "$apt_keydir" --batch --pinentry-mode loopback --passphrase '' \
  --armor --export-secret-keys "$apt_signer" > "$apt_keydir/apt-secret.asc"
```

Update `expected_fingerprint` in [the apt setup guide](agent-setup.md#install-with-apt-recommended)
to the exported key's fingerprint. Merge the public `release/keys/apt.asc`,
`release/keys/apt.fingerprint`, and the guide to `master`.
Create an `apt-repo` GitHub Actions environment and restrict deployments to
the `master` branch. Add the full ASCII-armored private export as its
`GAMELINK_APT_SIGNING_KEY` environment secret. From an authenticated checkout:

```sh
gh secret set --env apt-repo GAMELINK_APT_SIGNING_KEY < "$apt_keydir/apt-secret.asc"
```

Under **Settings → Pages → Build and deployment**, set **Source** to
**GitHub Actions**. Allow the `github-pages` deployment environment to
deploy from `master`.

[**Publish apt repository**](../.github/workflows/apt-repo.yml) dispatches
a build from `master` when the owner publishes a stable release. The build
downloads the five highest published stable versions and verifies the
Minisign signatures, signed manifest digests and package metadata before
indexing the packages. The first apt publication can contain one version
if the preceding signed release shipped no Debian packages. The newest
release must verify against the current pins. An older release that no
current pin verifies is left out with a warning. An apt-installed server can
use **Update all** only while its installed version is in the repository,
because a rollback needs that package.

The same workflow runs weekly from `master` to rebuild and re-sign metadata
from the published releases and republish the apt repository on Pages.
GitHub disables scheduled workflows in public repositories after 60 days of
repository inactivity. Open **Actions → Publish apt repository** and select
**Enable workflow** to restore the weekly refresh. To refresh immediately,
select **Run workflow** (`workflow_dispatch`) and choose `master`. The apt
metadata expires 60 days after it was last signed, as recorded in the release
index's `Date` and `Valid-Until` fields.

Only the signing step receives the apt secret. It verifies `InRelease` and
`Release.gpg` against the committed public key, then removes its temporary
keyring. The deploy job receives the signed site and publishes it to Pages.
Publishing requires the committed key to match the published fingerprint and
both signatures to verify. Renew the key and update the distributed keyring
before its expiry.

## Rotate verification keys

For a planned Minisign rotation, add the next public key on a new line in
`release/keys/manifest.pub` and ship a transition release signed by the
existing key. Give users time to install it before changing the signing secret
and dropping the old public key from future builds. Clients with only the old
pin need a manual upgrade after the switch. Dropping the old key also removes
the releases it signed from the apt repository, so apt-installed servers on
those versions need `sudo apt update && sudo apt install gamelink-agent` once.

Tauri's updater config has one public key. The pipeline requires signatures
that verify against the key embedded in the new bundle. Once the updater is
in use, changing this key requires users of the old key to install a trusted
new bundle manually unless a separate migration is implemented. If either
signing key is compromised, announce the incident through a trusted channel
and distribute replacement builds with the compromised key removed.

## Check behavior

Desktop checks are on by default for new installs. The app checks at startup
and every four hours while it is open, and reuses a verified local manifest
between network attempts. Turn checks off under **Settings → About →
Check for updates**. Existing off settings are preserved. Failed manifest
requests count toward the interval. If the system clock moves back, the
next check runs as soon as GameLink detects the future timestamp.

A verified newer release appears in the app header, with stronger styling
for security releases. On NSIS and AppImage builds, GameLink checks
`latest.json` for the same version and platform asset. Selecting **Update**
downloads the installer with Tauri's updater, verifies the pinned Tauri
signature and the signed release version, and checks the installer's bytes
against the manifest's digest. GameLink then installs it and restarts.
Builds without self-update support show the release notes link. The link
also remains available when the installer feed is unavailable.

A failed manifest check retains the last verified notice. A damaged cache
triggers an immediate check, and its rollback protection is lost only if the
saved manifest or signature can no longer be read or verified. A manifest for
the same version as the last verified one is rejected if its signed bytes
differ.

For a metadata-only check on Linux, run `gamelink-agent update check`.
Add `--json` for an object containing `installedVersion`, `checkedAt`,
`available` and the verified `release` manifest. Failures exit nonzero and
write to stderr. `gamelink-agent status` reads the last verified result
locally. `status --json` includes it under `update` when available.

Checks use HTTPS GETs with `User-Agent: GameLink` and carry no cookies,
credentials, installed version, or device identifiers. HTTPS redirects are
allowed for release asset hosting. The release host and its CDN can see the
request's IP address and timing. Installer downloads start when you choose
**Update**.

`gamelink-agent update stage` always checks the built-in GitHub feed. It
downloads the native agent and its Minisign signature from the verified
version's tag, checks the signature and signed SHA-256, and caps the binary
at 64 MiB. The optional systemd helper verifies the staged files again before
installing. See [agent setup](agent-setup.md#signed-agent-updates).
