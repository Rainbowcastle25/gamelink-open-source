#!/usr/bin/env python3
"""List what each release file contains, as one SPDX 2.3 JSON document.

Cargo, Go and npm resolve the packages from the checked-in lockfiles, so the
same commit and toolchain give the same bytes. Run it alone to print the SBOM
of the current checkout. See docs/release-manifest.md.
"""

import base64
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib
from urllib.parse import quote

from release_deb import ARCHES, deb_name
from release_tools import APPIMAGE_TOOLS, NSIS_PLUGIN


ROOT = Path(__file__).resolve().parents[1]
SBOM_ASSET = "GameLink-sbom.spdx.json"
REPOSITORY = "https://github.com/Rainbowcastle25/gamelink-open-source"
FRONTEND = ROOT / "apps/desktop/frontend"
DESKTOP_MANIFEST = "apps/desktop-tauri/Cargo.toml"
CORE_MANIFEST = "core/Cargo.toml"
NOTICES = ROOT / "THIRD_PARTY_NOTICES.md"
WEBVIEW2 = ROOT / "third_party/licenses/microsoft"
WEBVIEW2_LICENSE = "LicenseRef-Microsoft-WebView2-SDK"
NONE = "NOASSERTION"
# A development dependency whose own base styles end up in the built CSS.
BUNDLED_CSS = "tailwindcss"
# Directories of a build machine. Nothing in the SBOM may name one.
LOCAL_PATH = re.compile(r"/home/|/Users/|/root/|/tmp/|file://|[A-Za-z]:\\\\")

# Say what a reader would otherwise assume is covered.
APPIMAGE_NOTE = (
    "This AppImage also bundles shared libraries of the Ubuntu 24.04 build machine, including "
    "WebKitGTK and GTK. They are not listed here. The copyright files under usr/share/doc "
    "inside the AppImage name their Ubuntu packages."
)


# Packages that every file of a kind certainly contains. If a tool's output
# changes and a whole ecosystem goes missing, the release must stop.
IN_AGENT = {"rust-std", "rustls", "go-stdlib", "tailscale.com", "github.com/tailscale/tailcat"}
IN_DESKTOP = IN_AGENT | {"tauri", "react", "tailwindcss"}


def required_packages(name, version):
    if name.endswith(".deb"):
        (agent,) = (f"gamelink-agent-linux-{arch}" for arch in ARCHES if name == deb_name(version, arch))
        return {agent}
    if name.endswith(".AppImage"):
        return IN_DESKTOP | {"runtime-x86_64"}
    if name.endswith(".exe"):
        return IN_DESKTOP | {"WebView2Loader.dll"}
    return IN_AGENT


def output(*command, env):
    return subprocess.run(command, cwd=ROOT, env=env, check=True, stdout=subprocess.PIPE, text=True).stdout


def go_tags(kind):
    # The same tags as scripts/build-agent-shim.sh and scripts/build-desktop.sh.
    tags = (ROOT / "build-tags.txt").read_text().strip()
    return f"{tags},netgo,osusergo,rust_musl" if kind == "agent" else tags


def package(kind, name, version, purl, declared=NONE, concluded=NONE, download=NONE, checksum=None, comment=None):
    entry = {
        "SPDXID": "SPDXRef-" + re.sub(r"[^A-Za-z0-9.-]+", "-", f"{kind}-{name}-{version}"),
        "name": name,
        "versionInfo": version,
        "primaryPackagePurpose": "LIBRARY",
        "downloadLocation": download,
        "filesAnalyzed": False,
        "licenseConcluded": concluded,
        "licenseDeclared": declared,
        "copyrightText": NONE,
    }
    if purl:
        entry["externalRefs"] = [{
            "referenceCategory": "PACKAGE-MANAGER", "referenceType": "purl", "referenceLocator": purl,
        }]
    if checksum:
        algorithm, value = checksum
        entry["checksums"] = [{"algorithm": algorithm, "checksumValue": value}]
    if comment:
        entry["comment"] = comment
    return entry


def locked_crates(manifest):
    lock = tomllib.loads((ROOT / manifest).with_name("Cargo.lock").read_text())
    return {(crate["name"], crate["version"]): crate for crate in lock["package"]}


def spdx_license(expression):
    # Older crates separate alternatives with a slash.
    return re.sub(r"\s*/\s*", " OR ", expression.strip()) or NONE


def crate_packages(tree, locked):
    """Read `cargo tree --prefix none --format '{p}|{l}'` lines."""
    for line in sorted(set(tree.splitlines())):
        spec, separator, declared = line.partition("|")
        if not separator:
            continue
        name, version = spec.split()[:2]
        version = version.removeprefix("v")
        source = locked[name, version].get("source")
        if source is None:
            continue  # GameLink's own crate; its path would name the build machine.
        if source != "registry+https://github.com/rust-lang/crates.io-index":
            raise ValueError(f"unexpected source for crate {name} {version}: {source}")
        yield package(
            "cargo", name, version, f"pkg:cargo/{name}@{quote(version)}", spdx_license(declared),
            download=f"https://crates.io/api/v1/crates/{name}/{quote(version)}/download",
            checksum=("SHA256", locked[name, version]["checksum"]),
        )


def cargo_packages(manifest, target, env, *options):
    # Build scripts, procedural macros and tests run on the build machine. Only
    # normal dependencies for this target are compiled into its binary.
    tree = output("cargo", "tree", "--manifest-path", manifest, "--locked", "--target", target,
                  "--edges", "normal,no-proc-macro", "--prefix", "none", "--no-dedupe",
                  "--format", "{p}|{l}", *options, env=env)
    return crate_packages(tree, locked_crates(manifest))


def rust_packages(kind, target, env):
    yield from cargo_packages(CORE_MANIFEST, target, env, "--package", "gamelink-ffi", "--no-default-features")
    if kind == "agent":
        yield from cargo_packages(CORE_MANIFEST, target, env, "--package", "gamelink-agent")
    else:
        yield from cargo_packages(DESKTOP_MANIFEST, target, env)
    release = re.search(r"^release: (\S+)$", output("rustc", "-vV", env=env), re.M)[1]
    yield package(
        "toolchain", "rust-std", release, f"pkg:generic/rust-std@{release}", "MIT OR Apache-2.0",
        download="https://static.rust-lang.org/dist/", comment="Rust standard library.",
    )


def notice_licenses(notices):
    """Map Go package paths to the licenses found by go-licenses."""
    rows = re.findall(r"^\| `([^`]+\.[^`]+/[^`]+|tailscale\.com)` \| ([^|]+) \|$", notices, re.M)
    return {path: {name.strip() for name in licenses.split(",")} for path, licenses in rows}


def go_license(module, licenses):
    found = set()
    for path, names in licenses.items():
        if path == module or path.startswith(f"{module}/"):
            found |= names
    # Different files carry different licenses, so all of them apply.
    return " AND ".join(sorted(found)) or NONE


def go_packages(kind, target, env):
    architecture, _, system = target.partition("-")
    listed = output(
        "go", "list", "-tags", go_tags(kind), "-deps",
        "-f", "{{with .Module}}{{if .Replace}}replaced {{.Path}}{{else if not .Main}}{{.Path}} {{.Version}}{{end}}{{end}}",
        f"./shim/{kind}", env=env | {
            "CGO_ENABLED": "1", "GOFLAGS": "",
            "GOOS": "windows" if "windows" in system else "linux",
            "GOARCH": {"x86_64": "amd64", "aarch64": "arm64"}[architecture],
        },
    )
    licenses = notice_licenses(NOTICES.read_text(encoding="utf-8"))
    for line in sorted(set(listed.split("\n")) - {""}):
        module, version = line.split()
        if module == "replaced":
            raise ValueError(f"cannot describe the replaced Go module {version}")
        # The module proxy writes an upper-case letter as "!" and its lower case.
        escaped = re.sub(r"[A-Z]", lambda letter: f"!{letter[0].lower()}", module)
        yield package(
            "golang", module, version, f"pkg:golang/{quote(module.lower())}@{quote(version)}",
            concluded=go_license(module, licenses),
            download=f"https://proxy.golang.org/{escaped}/@v/{version}.zip",
        )
    release = output("go", "env", "GOVERSION", env=env).strip().removeprefix("go")
    yield package(
        "toolchain", "go-stdlib", release, f"pkg:golang/stdlib@{release}", "BSD-3-Clause",
        download=f"https://go.dev/dl/go{release}.src.tar.gz", comment="Go standard library and runtime.",
    )


def npm_packages(manifest, lock):
    """Follow the packages whose code or styles are in the built front end."""
    pending = [*manifest["dependencies"], BUNDLED_CSS]
    seen = set()
    while pending:
        name = pending.pop()
        if name in seen:
            continue
        seen.add(name)
        # A nested copy would need Node's lookup rules, so refuse to guess.
        if any(path.endswith(f"/node_modules/{name}") for path in lock["packages"]):
            raise ValueError(f"more than one version of npm package {name}")
        entry = lock["packages"][f"node_modules/{name}"]
        pending.extend(entry.get("dependencies", {}))
        algorithm, _, digest = entry["integrity"].partition("-")
        yield package(
            "npm", name, entry["version"],
            f"pkg:npm/{quote(name)}@{quote(entry['version'])}", spdx_license(entry["license"]),
            download=entry["resolved"],
            checksum=(algorithm.upper(), base64.b64decode(digest, validate=True).hex()),
        )


def webview2_source():
    (directory,) = WEBVIEW2.glob("WebView2-SDK-*")
    return directory, directory.name.removeprefix("WebView2-SDK-")


def bundled_files(target):
    """Files the desktop packages add next to GameLink's own executable."""
    if "windows" in target:
        directory, version = webview2_source()
        source = (directory / "SOURCE.md").read_text(encoding="utf-8")
        yield package(
            "nuget", "WebView2Loader.dll", version, f"pkg:nuget/Microsoft.Web.WebView2@{version}",
            WEBVIEW2_LICENSE, download=re.search(r"https://\S+\.nupkg", source)[0],
            checksum=("SHA256", re.search(r"SHA-256: ([0-9a-f]{64})", source)[1]),
            comment="The x64 loader from the Microsoft.Web.WebView2 package. The checksum is the DLL's.",
        )
        url, digest = NSIS_PLUGIN
        version = re.search(r"-v([0-9.]+)/", url)[1]
        yield package(
            "installer", "nsis_tauri_utils", version, f"pkg:github/tauri-apps/nsis-tauri-utils@nsis_tauri_utils-v{version}",
            "MIT OR Apache-2.0", download=url, checksum=("SHA256", digest),
            comment="Plugin that runs inside the Windows installer.",
        )
    else:
        for name, url, digest in APPIMAGE_TOOLS:
            if name in ("AppRun-x86_64", "runtime-x86_64"):
                yield package(
                    "appimage", name, url.split("/")[-2], None, download=url,
                    checksum=("SHA256", digest), comment="Starts the AppImage.",
                )


def product_packages(kind, target, env):
    yield from rust_packages(kind, target, env)
    yield from go_packages(kind, target, env)
    if kind == "desktop":
        yield from npm_packages(json.loads((FRONTEND / "package.json").read_text()),
                                json.loads((FRONTEND / "package-lock.json").read_text()))
        yield from bundled_files(target)


def product(name, version, comment=None):
    entry = package("release", name, version, None, "GPL-3.0-only",
                    download=f"{REPOSITORY}/releases/download/v{version}/{name}", comment=comment)
    return entry | {
        # Installers and Debian packages repeat the version in their name.
        "SPDXID": "SPDXRef-release-" + re.sub(r"[^A-Za-z0-9.-]+", "-", name),
        "primaryPackagePurpose": "APPLICATION",
        "packageFileName": name,
        "supplier": "Organization: GameLink maintainers",
    }


def sbom_document(version, commit, created, products):
    """Build the document from (release file entry, contained packages) pairs."""
    packages, relationships = {}, []

    def add(entry):
        if packages.setdefault(entry["SPDXID"], entry) != entry:
            raise ValueError(f"conflicting SBOM entries for {entry['SPDXID']}")
        return entry["SPDXID"]

    for release_file, contents in products:
        file_id = add(release_file)
        relationships.append(("SPDXRef-DOCUMENT", "DESCRIBES", file_id))
        relationships.extend((file_id, "CONTAINS", add(entry)) for entry in contents)
    directory, webview2 = webview2_source()
    return {
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": f"GameLink {version}",
        "documentNamespace": f"{REPOSITORY}/sbom/{version}/{commit}",
        "creationInfo": {
            "created": created,
            "creators": ["Tool: gamelink-release_sbom.py"],
            "comment": f"Describes the release files built from commit {commit}. The time is the commit's.",
        },
        "packages": [packages[key] for key in sorted(packages)],
        "relationships": [
            {"spdxElementId": source, "relationshipType": kind, "relatedSpdxElement": target}
            for source, kind, target in sorted(set(relationships))
        ],
        "hasExtractedLicensingInfos": [{
            "licenseId": WEBVIEW2_LICENSE,
            "name": f"Microsoft.Web.WebView2 SDK {webview2} license",
            "extractedText": (directory / "LICENSE.txt").read_text(encoding="utf-8-sig"),
        }],
    }


def write_sbom(path, version, agents, installers, env):
    """agents: (file, arch, .deb file). installers: (file, Rust target)."""
    commit, seconds = output("git", "log", "-1", "--format=%H %ct", env=env).split()
    created = datetime.fromtimestamp(int(seconds), timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    products = []
    for name, arch, deb in agents:
        target = {"amd64": "x86_64", "arm64": "aarch64"}[arch] + "-unknown-linux-musl"
        agent = product(name, version)
        products.append((agent, list(product_packages("agent", target, env))))
        products.append((product(deb, version, f"Contains the same agent as {name}."), [agent]))
    for name, target in installers:
        note = None if "windows" in target else APPIMAGE_NOTE
        products.append((product(name, version, note), list(product_packages("desktop", target, env))))
    document = sbom_document(version, commit, created, products)
    path.write_text(json.dumps(document, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    check_sbom(path, version, [entry["packageFileName"] for entry, _ in products])


def check_sbom(path, version, names):
    """Check that the SBOM describes exactly these release files and the packages they must contain."""
    text = path.read_text(encoding="utf-8")
    if local := LOCAL_PATH.search(text):
        raise ValueError(f"{path.name}: contains a local path ({local[0]})")
    document = json.loads(text)
    if document.get("spdxVersion") != "SPDX-2.3" or document.get("name") != f"GameLink {version}":
        raise ValueError(f"{path.name}: expected an SPDX 2.3 document for GameLink {version}")
    files = {entry["SPDXID"]: entry["packageFileName"]
             for entry in document["packages"] if "packageFileName" in entry}
    described = {link["relatedSpdxElement"] for link in document["relationships"]
                 if link["relationshipType"] == "DESCRIBES"}
    package_names = {entry["SPDXID"]: entry["name"] for entry in document["packages"]}
    contents = {}
    for link in document["relationships"]:
        if link["relationshipType"] == "CONTAINS":
            contents.setdefault(link["spdxElementId"], set()).add(package_names[link["relatedSpdxElement"]])
    if sorted(files.values()) != sorted(names) or described != set(files) or set(contents) != set(files):
        raise ValueError(f"{path.name}: does not describe exactly the staged release files")
    for file_id, name in files.items():
        required = required_packages(name, version)
        if missing := required - contents[file_id]:
            raise ValueError(f"{path.name}: {name} lacks {', '.join(sorted(missing))}")
        if name.endswith(".deb") and contents[file_id] != required:
            raise ValueError(f"{path.name}: {name} must contain only its agent")


def main():
    version = tomllib.loads((ROOT / DESKTOP_MANIFEST).read_text())["package"]["version"]
    (ROOT / ".tools").mkdir(exist_ok=True)
    path = ROOT / ".tools" / SBOM_ASSET
    write_sbom(
        path, version,
        [(f"gamelink-agent-linux-{arch}", arch, deb_name(version, arch)) for arch in ARCHES],
        [(f"GameLink_{version}_amd64.AppImage", "x86_64-unknown-linux-gnu"),
         (f"GameLink_{version}_x64-setup.exe", "x86_64-pc-windows-gnu")],
        dict(os.environ),
    )
    sys.stdout.write(path.read_text(encoding="utf-8"))


if __name__ == "__main__":
    main()
