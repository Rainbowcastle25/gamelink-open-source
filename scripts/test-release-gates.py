#!/usr/bin/env python3
"""Exercise the release signing gates with local Git refs and fixture bytes."""

import base64
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import unittest
from unittest.mock import patch

import apt_repo
import release
import release_sbom
from release_deb import check_deb_pins
from release_pins import check_binary_pins
from release_tools import SIGNERS


def run(cwd, *command, check=True):
    return subprocess.run(command, cwd=cwd, check=check, capture_output=True, text=True)


def fixture_pin(byte):
    return base64.b64encode(b"Ed" + byte * 40).decode("ascii")


def fixture_tauri(pin):
    return base64.b64encode(f"untrusted comment: minisign public key: 1\n{pin}\n".encode()).decode("ascii")


class ReleaseGates(unittest.TestCase):
    def test_verifier_requires_exactly_one_passing_test(self):
        release.require_one_passed_test("running 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored\n")
        for output in ("test result: ok. 0 passed; 0 failed; 0 ignored\n", "", "test result: ok. 2 passed; 0 failed;\n"):
            with self.assertRaises(RuntimeError):
                release.require_one_passed_test(output)

    @classmethod
    def setUpClass(cls):
        scratch = release.ROOT / ".tools"
        scratch.mkdir(exist_ok=True)
        cls.work = Path(run(release.ROOT, "mktemp", "-d", scratch / "release-gates.XXXXXXXX").stdout.strip())
        source = cls.work / "source"
        cls.checkout = cls.work / "checkout"
        source.mkdir()
        run(source, "git", "init", "--quiet", "--initial-branch=master")
        run(source, "git", "config", "user.name", "Release gate tests")
        run(source, "git", "config", "user.email", "release-gates@example.invalid")
        run(source, "git", "commit", "--quiet", "--allow-empty", "-m", "Base")
        cls.base = run(source, "git", "rev-parse", "HEAD").stdout.strip()
        run(source, "git", "commit", "--quiet", "--allow-empty", "-m", "Release")
        cls.master = run(source, "git", "rev-parse", "HEAD").stdout.strip()
        run(source, "git", "tag", "-a", "v1.0.0", "-m", "Release", "-m",
            "GameLink-Release-Severity: security")
        run(source, "git", "checkout", "--quiet", "--detach", cls.base)
        run(source, "git", "commit", "--quiet", "--allow-empty", "-m", "Off master")
        cls.other = run(source, "git", "rev-parse", "HEAD").stdout.strip()
        run(source, "git", "tag", "v1.1.0")
        run(source, "git", "checkout", "--quiet", "master")
        run(cls.work, "git", "clone", "--quiet", "--no-tags", source, cls.checkout)
        run(cls.checkout, "git", "tag", "v1.0.0", cls.base)
        scripts = cls.checkout / "scripts"
        scripts.mkdir()
        for name in ("release.py", "release_deb.py", "release_pins.py", "release_sbom.py", "release_tools.py"):
            shutil.copyfile(release.ROOT / "scripts" / name, scripts / name)

    def source_check(self, tag, commit):
        return run(self.checkout, sys.executable, "-B", "scripts/release.py",
                   "--check-source", "--tag", tag, "--commit", commit, check=False)

    def test_annotated_release_tag_on_master_passes(self):
        result = self.source_check("v1.0.0", self.master)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("on origin/master (security)", result.stdout)

    def test_non_master_commit_is_rejected_even_when_tag_matches(self):
        result = self.source_check("v1.1.0", self.other)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("is not an ancestor of origin/master", result.stderr)

    def test_tag_head_mismatch_is_rejected_even_if_local_tag_matches(self):
        result = self.source_check("v1.0.0", self.base)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not point to build commit", result.stderr)

    def test_wrong_signer_hashes_are_rejected_before_asset_access(self):
        tools = self.work / "wrong-signers"
        tools.mkdir()
        for name in SIGNERS:
            (tools / name).write_bytes(b"untrusted executable")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            release.check_staging("1.0.0", False, self.work, self.work / "missing-assets", tools,
                                  ([], "", ""), os.environ)

    def test_missing_or_extra_manifest_pins_are_rejected(self):
        manifest, extra = fixture_pin(b"A"), fixture_pin(b"B")
        pins = ([manifest], "", "")
        check_binary_pins(manifest.encode(), "agent", pins)
        for binary in (extra, f"{manifest} {extra}"):
            with self.subTest(binary=binary), self.assertRaisesRegex(ValueError, "embedded manifest pins"):
                check_binary_pins(binary.encode(), "agent", pins)

    @unittest.skipUnless(shutil.which("dpkg-deb"), "requires dpkg-deb")
    def test_deb_pins_and_binary_must_match_raw_asset(self):
        layout = self.work / "deb-fixture"
        (layout / "DEBIAN").mkdir(parents=True)
        binary = layout / "usr/bin/gamelink-agent"
        binary.parent.mkdir(parents=True)
        (layout / "DEBIAN/control").write_text(
            "Package: gamelink-agent\nVersion: 1.0.0\nArchitecture: amd64\n"
            "Maintainer: Test <release-gates@example.invalid>\nDescription: gate fixture\n"
        )
        elf = b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\x00"
        expected, extra = fixture_pin(b"A").encode(), fixture_pin(b"B").encode()
        raw = self.work / "raw-agent"
        raw.write_bytes(elf + expected)
        for suffix, payload, error in (
            ("correct", expected, None),
            ("wrong", extra, "embedded manifest pins"),
            ("extra", expected + b" " + extra, "embedded manifest pins"),
            ("different", expected + b" modified", "packaged agent differs"),
        ):
            with self.subTest(package=suffix):
                package = self.work / f"{suffix}.deb"
                binary.write_bytes(elf + payload)
                run(self.work, "dpkg-deb", "--build", "--root-owner-group", layout, package)
                args = (package, raw, "1.0.0", "amd64", ([expected.decode()], "", ""), os.environ)
                if error is None:
                    check_deb_pins(*args)
                else:
                    with self.assertRaisesRegex(ValueError, error):
                        check_deb_pins(*args)

    @unittest.skipUnless(all(shutil.which(tool) for tool in ("gpg", "gpgconf", "gpgv")), "requires GnuPG")
    def test_apt_signing_fails_closed(self):
        key_work = self.work / "apt-test-keys"
        key_work.mkdir()
        home = key_work / "gnupg"
        home.mkdir(mode=0o700)
        gpg = apt_repo.gpg_home(home)
        public = key_work / "apt.asc"
        keys = {}
        for identity in ("One", "Two"):
            user = f"{identity} <{identity.lower()}@example.invalid>"
            run(key_work, *gpg, "--pinentry-mode", "loopback", "--passphrase", "",
                "--quick-generate-key", user, "ed25519", "sign", "1d")
            if identity == "One":
                run(key_work, *gpg, "--armor", "--output", public, "--export", user)
            keys[identity] = run(key_work, *gpg, "--armor", "--export-secret-keys", user).stdout
        fingerprint = apt_repo.public_fingerprint(gpg, public)
        run(key_work, "gpgconf", "--homedir", home, "--kill", "gpg-agent")

        repo = self.work / "apt-unsigned-fixture"
        release_file = repo / "dists/stable/Release"
        release_file.parent.mkdir(parents=True)
        release_file.write_text("Suite: stable\n")
        shutil.copyfile(public, repo / "apt.asc")
        placeholder = key_work / "placeholder.asc"
        placeholder.write_text("Placeholder for the apt public key.")
        for case, pin, expected, key, exception in (
            ("missing-pin", key_work / "missing.asc", fingerprint, keys["One"], ValueError),
            ("placeholder-pin", placeholder, fingerprint, keys["One"], ValueError),
            ("wrong-fingerprint", public, "A" * 40, keys["One"], ValueError),
            ("missing-secret", public, fingerprint, "", ValueError),
            ("wrong-secret", public, fingerprint, keys["Two"], subprocess.CalledProcessError),
            ("success", public, fingerprint, keys["One"], None),
        ):
            with self.subTest(case=case):
                work = self.work / f"apt-sign-{case}"
                work.mkdir()
                public.with_suffix(".fingerprint").write_text(expected + "\n")
                with patch.object(apt_repo, "run", wraps=apt_repo.run) as signing_run:
                    if exception is None:
                        apt_repo.sign_repository(repo, work, pin, key)
                    else:
                        with self.assertRaises(exception):
                            apt_repo.sign_repository(repo, work, pin, key)
                last_command = signing_run.call_args.args
                self.assertEqual(last_command[:2], ("gpgconf", "--homedir"))
                self.assertEqual(last_command[3:], ("--kill", "gpg-agent"))
                self.assertFalse(Path(last_command[2]).exists())
                self.assertEqual(release_file.with_name("InRelease").exists(), exception is None)
                self.assertEqual(release_file.with_suffix(".gpg").exists(), exception is None)

    def test_apt_leaves_out_older_releases_signed_by_a_retired_key(self):
        def fake_run(*command, **_):
            tags = "v0.4.0\nv0.3.0\nv0.2.0\n" if command[1] == "api" else ""
            return subprocess.CompletedProcess(command, 0, tags)

        def verify(_, path, *args):
            if path.parent.name == retired:
                raise ValueError("signature does not verify")

        def fake_digests(path, version, *args):
            # Keep the real signature gate and skip the manifest contents.
            with patch.object(apt_repo.json, "loads", return_value={
                "schemaVersion": 1, "version": version,
                "artifacts": [{"name": apt_repo.deb_name(version, arch), "sha256": "a" * 64}
                              for arch in apt_repo.ARCHES],
            }):
                for name in (path.name, f"{path.name}.minisig"):
                    path.with_name(name).write_text("fixture")
                return real_digests(path, version, *args)

        real_digests = apt_repo.signed_package_digests
        for retired, expected in (("0.3.0", ["0.4.0", "0.2.0"]), ("0.4.0", None)):
            with self.subTest(retired=retired):
                work = self.work / f"apt-retired-{retired}"
                work.mkdir()
                with patch.object(apt_repo, "run", fake_run), \
                        patch.object(apt_repo, "verify_minisign", verify), \
                        patch.object(apt_repo, "signed_package_digests", fake_digests), \
                        patch.object(apt_repo, "verify_packages", lambda directory, version, *_: [version]):
                    packages = apt_repo.published_packages("owner/repo", work, "minisign", [], {})
                    if expected is None:
                        with self.assertRaises(apt_repo.UnknownSigner):
                            list(packages)
                    else:
                        self.assertEqual(list(packages), expected)

    def test_wrong_desktop_updater_pin_is_rejected(self):
        manifest = fixture_pin(b"A")
        tauri = fixture_tauri(fixture_pin(b"B"))
        other = fixture_tauri(fixture_pin(b"C"))
        pins = ([manifest], tauri, "")
        check_binary_pins(f"{manifest} {tauri}requireSignedVersion".encode(), "desktop", pins, desktop=True)
        with self.assertRaisesRegex(ValueError, "embedded Tauri updater pin"):
            check_binary_pins(f"{manifest} {other}requireSignedVersion".encode(), "desktop", pins, desktop=True)

    def test_inline_summary_bytes_match_the_manifest_asset(self):
        out = self.work / "summaries"
        out.mkdir()
        payloads = []
        self.assertEqual(release.add_release_summary("", out, payloads), "")
        self.assertEqual(payloads, [])
        summary = release.add_release_summary("Fix connection drops.\n Add an updater.", out, payloads)
        self.assertEqual(summary, "Fix connection drops. Add an updater.")
        self.assertEqual([path.name for path in payloads], ["release-summary.txt"])
        self.assertEqual(payloads[0].read_bytes(), summary.encode("utf-8"))
        with self.assertRaisesRegex(ValueError, "512 UTF-8 bytes"):
            release.add_release_summary("é" * 257, out, [])

    def sbom_fixture(self, version, names, without=None):
        agent = ["rust-std", "rustls", "go-stdlib", "tailscale.com", "github.com/tailscale/tailcat"]
        desktop = [*agent, "tauri", "react", "tailwindcss"]

        def contents(name):
            for arch in release.ARCHES:
                if name == release.deb_name(version, arch):
                    return [release_sbom.product(release.agent_name(arch), version)]
            listed = {".AppImage": [*desktop, "runtime-x86_64"], ".exe": [*desktop, "WebView2Loader.dll"]}
            return [release_sbom.package("cargo", package, "1.0.0", f"pkg:cargo/{package}@1.0.0", "MIT")
                    for package in listed.get(Path(name).suffix, agent) if (name, package) != without]

        return release_sbom.sbom_document(
            version, "a" * 40, "2026-01-01T00:00:00Z",
            [(release_sbom.product(name, version), contents(name)) for name in names],
        )

    def staged_assets(self, case, version, sbom=True):
        out = self.work / f"staged-{case}"
        out.mkdir()
        names = [name for *_, name in release.bundles(version, False)]
        for arch in release.ARCHES:
            names += [release.agent_name(arch), release.deb_name(version, arch)]
        for name in (*names, release.LICENSES_ASSET):
            (out / name).write_bytes(b"fixture")
        if sbom:
            release.write_json(out / release.SBOM_ASSET, self.sbom_fixture(version, names))
        return out, names

    def test_new_releases_must_stage_an_sbom(self):
        out, _ = self.staged_assets("complete", "0.3.0")
        payloads = release.unsigned_assets("0.3.0", False, out)[-1]
        # The signed manifest and SHA256SUMS cover every payload.
        self.assertIn(out / release.SBOM_ASSET, payloads)
        for version in ("0.2.1", "0.3.0-rc.1", "1.0.0"):
            with self.subTest(version=version):
                out, _ = self.staged_assets(f"without-sbom-{version}", version, sbom=False)
                with self.assertRaisesRegex(ValueError, "complete set of unsigned release assets"):
                    release.unsigned_assets(version, False, out)

    def test_release_from_before_the_sbom_still_passes(self):
        out, names = self.staged_assets("published", "0.2.0", sbom=False)
        payloads = release.unsigned_assets("0.2.0", False, out)[-1]
        self.assertEqual({path.name for path in payloads}, {*names, release.LICENSES_ASSET})
        (out / "unexpected").write_bytes(b"fixture")
        with self.assertRaisesRegex(ValueError, "complete set of unsigned release assets"):
            release.unsigned_assets("0.2.0", False, out)

    def test_sbom_must_describe_the_staged_files(self):
        out, names = self.staged_assets("sbom", "0.3.0")
        path = out / release.SBOM_ASSET
        good = path.read_text()
        for case, text, error in (
            ("missing file", json.dumps(self.sbom_fixture("0.3.0", names[1:])), "exactly the staged"),
            ("extra file", json.dumps(self.sbom_fixture("0.3.0", [*names, "other"])), "exactly the staged"),
            ("other version", json.dumps(self.sbom_fixture("0.3.1", names)), "GameLink 0.3.0"),
            ("local path", good.replace("pkg:cargo/", "/home/builder/"), "local path"),
        ):
            with self.subTest(case=case):
                path.write_text(text)
                with self.assertRaisesRegex(ValueError, error):
                    release.unsigned_assets("0.3.0", False, out)

    def test_sbom_cannot_lose_a_whole_ecosystem(self):
        out, names = self.staged_assets("sbom-contents", "0.3.0")
        path = out / release.SBOM_ASSET
        agent = "gamelink-agent-linux-arm64"
        appimage, exe = "GameLink_0.3.0_amd64.AppImage", "GameLink_0.3.0_x64-setup.exe"
        for without in (
            (agent, "tailscale.com"), (agent, "rustls"), (agent, "go-stdlib"), (agent, "rust-std"),
            (appimage, "react"), (appimage, "github.com/tailscale/tailcat"), (appimage, "runtime-x86_64"),
            (exe, "tauri"), (exe, "WebView2Loader.dll"),
        ):
            with self.subTest(without=without):
                release.write_json(path, self.sbom_fixture("0.3.0", names, without))
                with self.assertRaisesRegex(ValueError, f"{without[0]} lacks {without[1]}"):
                    release.unsigned_assets("0.3.0", False, out)

        document = self.sbom_fixture("0.3.0", names)
        for link in document["relationships"]:
            if link["spdxElementId"].endswith("-amd64.deb") and link["relationshipType"] == "CONTAINS":
                link["relatedSpdxElement"] = link["relatedSpdxElement"].replace("amd64", "arm64")
        release.write_json(path, document)
        with self.assertRaisesRegex(ValueError, "_amd64.deb lacks gamelink-agent-linux-amd64"):
            release.unsigned_assets("0.3.0", False, out)

    def test_sbom_lists_go_modules_for_the_tags_that_are_compiled(self):
        base = (release.ROOT / "build-tags.txt").read_text().strip()
        shim = (release.ROOT / "scripts/build-agent-shim.sh").read_text()
        (always,) = re.findall(r'^tags="\$\(tr -d .* < build-tags\.txt\),(\S+)"$', shim, re.M)
        musl = set(re.findall(r"-linux-musl\).* tags\+=,(\S+) ;;$", shim, re.M))
        self.assertEqual(len(musl), 1)
        self.assertEqual(release_sbom.go_tags("agent"), ",".join([base, always, *musl]))
        desktop = (release.ROOT / "scripts/build-desktop.sh").read_text()
        self.assertEqual(re.findall(r"-tags (.*?) -buildmode", desktop), ['"$(tr -d \'\\r\\n\' < build-tags.txt)"'])
        self.assertEqual(release_sbom.go_tags("desktop"), base)

    def check_no_shared_cache(self, workflow):
        # Known to restore nothing that another workflow run wrote, apart from
        # setup-go and setup-node with their cache options.
        allowed = {"actions/checkout", "actions/setup-go", "actions/setup-node", "actions/upload-artifact",
                   "actions/download-artifact", "actions/deploy-pages", "dtolnay/rust-toolchain"}
        text = re.sub(r"(?m)(^|\s)#.*$", "", workflow)
        steps = re.split(r"(?m)^      - ", text)[1:]
        checked = 0
        for step in steps:
            if not (action := re.search(r"(?m)^(?:        )?uses: (\S+)", step)):
                continue
            checked += 1
            self.assertRegex(action[1], r"^[\w-]+/[\w-]+@[0-9a-f]{40}$")
            name = action[1].partition("@")[0]
            self.assertIn(name, allowed)
            if name == "actions/setup-go":
                self.assertRegex(step, r"(?m)^          cache: false\s*$")
            else:
                self.assertNotRegex(step, r"\bcache\b")
        self.assertGreater(checked, 0)
        self.assertEqual(checked, len(re.findall(r"\buses\b", text)), "a step has an unexpected form")

    def test_release_jobs_restore_no_shared_cache(self):
        """Ordinary CI jobs can write the caches that a tag build could restore."""
        release_jobs = {"release.yml", "sign-release.yml", "apt-repo.yml", "reproducible.yml", "android-release.yml"}
        for path in (release.ROOT / ".github/workflows").iterdir():
            text = path.read_text()
            if path.name in release_jobs:
                with self.subTest(workflow=path.name):
                    self.check_no_shared_cache(text)
            else:
                self.assertNotRegex(text, r"scripts/(release|apt_repo)\.py|secrets\.|contents: write", path.name)

        # The Android bundle has its own keys and must never touch the others.
        android = (release.ROOT / ".github/workflows/android-release.yml").read_text()
        self.assertNotRegex(android, r"scripts/(release|apt_repo)\.py|: write\b|secrets\[|secrets: |toJSON")
        self.assertEqual(set(re.findall(r"secrets\.(\w+)", android)), {
            "ANDROID_KEYSTORE_BASE64", "ANDROID_KEYSTORE_PASSWORD", "ANDROID_KEY_ALIAS", "ANDROID_KEY_PASSWORD",
            "PLAY_SERVICE_ACCOUNT_JSON"})
        self.assertEqual(re.findall(r"(?m)^    environment: (.*)$", android), ["android-beta"])

        good = (release.ROOT / ".github/workflows/release.yml").read_text()
        sha = "a" * 40
        for case, step in (
            ("named cache step", f"      - name: Restore\n        uses: actions/cache@{sha}\n"),
            ("cache restore", f"      - uses: actions/cache/restore@{sha}\n"),
            ("another caching action", f"      - uses: example/build-cache@{sha}\n"),
            ("setup-zig", f"      - uses: mlugg/setup-zig@{sha}\n        with:\n          use-cache: false\n"),
            ("movable name", "      - uses: actions/checkout@v4\n"),
            ("cached Go", f"      - uses: actions/setup-go@{sha}\n        with:\n          go-version-file: go.mod\n"),
            ("inline option", f"      - uses: actions/setup-node@{sha}\n        with: {{cache: npm}}\n"),
            ("inline step", f"      - {{uses: actions/cache@{sha}}}\n"),
        ):
            with self.subTest(case=case), self.assertRaises(AssertionError):
                self.check_no_shared_cache(good + step)

    def test_sbom_lists_only_shipped_packages(self):
        locked = {
            ("example", "1.0.0+build"): {"source": "registry+https://github.com/rust-lang/crates.io-index",
                                         "checksum": "a" * 64},
            ("gamelink-core", "0.1.0"): {},
            ("forked", "1.0.0"): {"source": "git+https://example.com/forked"},
        }
        (crate,) = release_sbom.crate_packages(
            "example v1.0.0+build|MIT/Apache-2.0\n\n"
            "gamelink-core v0.1.0 (/home/builder/core)|\nexample v1.0.0+build|MIT/Apache-2.0\n", locked)
        self.assertEqual(crate["licenseDeclared"], "MIT OR Apache-2.0")
        self.assertEqual(crate["externalRefs"][0]["referenceLocator"], "pkg:cargo/example@1.0.0%2Bbuild")
        self.assertNotIn("/home", json.dumps(crate))
        with self.assertRaisesRegex(ValueError, "unexpected source"):
            list(release_sbom.crate_packages("forked v1.0.0|MIT\n", locked))

        def entry(**fields):
            return {"version": "1.0.0", "license": "MIT", "resolved": "https://registry.npmjs.org/x.tgz",
                    "integrity": "sha512-" + base64.b64encode(b"x" * 64).decode()} | fields

        lock = {"packages": {
            "node_modules/@scope/app": entry(dependencies={"inner": "^1.0.0"}),
            "node_modules/inner": entry(),
            "node_modules/tailwindcss": entry(dev=True),
            "node_modules/vite": entry(dev=True),
        }}
        found = list(release_sbom.npm_packages({"dependencies": {"@scope/app": "1.0.0"}}, lock))
        self.assertEqual({package["name"] for package in found}, {"@scope/app", "inner", "tailwindcss"})
        self.assertIn("pkg:npm/%40scope/app@1.0.0",
                      [package["externalRefs"][0]["referenceLocator"] for package in found])

    def test_every_go_module_license_applies(self):
        licenses = release_sbom.notice_licenses(
            "| `example.com/a` | MIT |\n| `example.com/a/internal` | BSD-3-Clause, MIT |\n"
            "| `example.com/ab` | ISC |\n")
        self.assertEqual(release_sbom.go_license("example.com/a", licenses), "BSD-3-Clause AND MIT")
        self.assertEqual(release_sbom.go_license("example.com/c", licenses), "NOASSERTION")

    def test_license_archive_ignores_file_times_and_modes(self):
        root = self.work / "license-source"
        (root / "third_party/licenses/b").mkdir(parents=True)
        files = [root / name for name in ("LICENSE", "THIRD_PARTY_NOTICES.md", "third_party/licenses/b/LICENSE")]
        archives = []
        with patch.object(release, "ROOT", root):
            for number, mode in ((1, 0o600), (2, 0o664)):
                for path in files:
                    path.write_text(path.name)
                    path.chmod(mode)
                    os.utime(path, (number, number))
                # A different file name must not reach the gzip header either.
                archives.append(self.work / f"licenses-{number}.tar.gz")
                release.write_licenses(archives[-1], 1700000000)
        self.assertEqual(archives[0].read_bytes(), archives[1].read_bytes())


if __name__ == "__main__":
    unittest.main(verbosity=2)
