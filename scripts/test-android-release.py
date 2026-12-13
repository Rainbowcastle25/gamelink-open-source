#!/usr/bin/env python3
"""Offline checks for the Android release artifacts and Play edit lifecycle."""
from html import unescape
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
PACKAGE = "com.ensignenterprises.gamelink"


def fake_curl(args):
    assert "PLAY_SERVICE_ACCOUNT_JSON" not in os.environ
    url, = [arg for arg in args if arg.startswith("https://")]
    method = args[args.index("-X") + 1] if "-X" in args else "POST"
    with open("requests", "a") as log:
        print(method, url, file=log)
    if url == "https://oauth2.googleapis.com/token":
        assertion, = [arg[10:] for arg in args if arg.startswith("assertion@")]
        assert len(Path(assertion).read_text().split(".")) == 3
        print('{"access_token":"offline-only"}')
        return
    auth = args[args.index("-H") + 1]
    assert auth.startswith("@") and Path(auth[1:]).read_text() == "Authorization: Bearer offline-only\n"
    if url.endswith("/edits"):
        print('{"id":"test-edit"}')
    elif url.endswith("/bundles?uploadType=media"):
        assert Path(args[args.index("--data-binary") + 1][1:]).read_bytes() == b"bundle"
        print('{"versionCode":73}')
    elif method == "PUT":
        assert json.loads(args[args.index("--data") + 1]) == {
            "track": "internal", "releases": [{"versionCodes": ["73"], "status": "completed"}]}
        if os.environ["FAIL_TRACK"]:
            sys.exit(22)
    else:
        print("{}")


class AndroidRelease(unittest.TestCase):
    def test_privacy_page(self):
        page = subprocess.check_output([sys.executable, ROOT / "tools/android-privacy.py"], text=True)
        sections = re.findall(r"<(?:h1|h2|p)>(.*?)</(?:h1|h2|p)>", page, re.S)
        policy = (ROOT / "PRIVACY.md").read_text().strip().split("\n\n")
        self.assertEqual(list(map(unescape, sections)), [s.lstrip("# ") for s in policy])

    def test_play(self):
        gradle = (ROOT / "apps/android/app/build.gradle.kts").read_text()
        self.assertIn(f'applicationId = "{PACKAGE}"', gradle)
        key = subprocess.check_output(["openssl", "genrsa", "2048"], text=True)
        account = json.dumps({"client_email": "test@example.invalid", "private_key": key})
        base = "https://androidpublisher.googleapis.com"
        edits = f"/androidpublisher/v3/applications/{PACKAGE}/edits"
        edit = f"{base}{edits}/test-edit"
        calls = ["POST https://oauth2.googleapis.com/token", f"POST {base}{edits}",
                 f"POST {base}/upload{edits}/test-edit/bundles?uploadType=media",
                 f"PUT {edit}/tracks/internal"]
        for case in ("missing", "invalid", "success", "failure"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "curl").symlink_to(Path(__file__).resolve())
                (root / "app.aab").write_bytes(b"bundle")
                (root / "requests").touch()
                env = dict(PATH=f"{root}:{os.environ['PATH']}", TMPDIR=tmp,
                           FAIL_TRACK="1" if case == "failure" else "")
                if case != "missing":
                    env["PLAY_SERVICE_ACCOUNT_JSON"] = "{}" if case == "invalid" else account
                result = subprocess.run(["bash", ROOT / "tools/play-upload.sh", "app.aab"],
                                        cwd=root, env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode == 0, case in ("success", "missing"), result.stderr)
                self.assertEqual("::notice::" in result.stdout, case == "missing")
                self.assertNotIn("offline-only", result.stdout + result.stderr)
                expected = []
                if case == "success":
                    expected = calls + [f"POST {edit}:commit"]
                if case == "failure":
                    expected = calls + [f"DELETE {edit}"]
                self.assertEqual((root / "requests").read_text().splitlines(), expected)
                self.assertEqual(sorted(os.listdir(root)), ["app.aab", "curl", "requests"])


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "curl":
        fake_curl(sys.argv[1:])
    else:
        unittest.main()
