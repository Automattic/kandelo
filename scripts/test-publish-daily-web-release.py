#!/usr/bin/env python3
"""Exercise the daily publisher against a local GitHub CLI fixture."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

PUBLISHER = Path(__file__).with_name("publish-daily-web-release.sh").resolve()
CANDIDATE = "a" * 40
TAG = "kandelo-abi56-host44-20261203-0717-aaaaaaaaaaaa-123-1"

GH_FIXTURE = """#!/usr/bin/env python3
import hashlib
import json
import os
from pathlib import Path
import sys

state_path = Path(os.environ["TEST_RELEASE_STATE"])
state = json.loads(state_path.read_text())
args = sys.argv[1:]
if args[:2] == ["release", "view"]:
    if not state["exists"]:
        sys.exit(1)
    print(json.dumps({
        "databaseId": 42, "isDraft": state["draft"],
        "targetCommitish": state["candidate"],
    }))
elif args[:2] == ["release", "create"]:
    assert "--draft" in args and "--latest=false" in args
    assert args[args.index("--target") + 1] == state["candidate"]
    state["exists"] = True
elif args[:2] == ["release", "upload"]:
    assert state["draft"] and state["exists"]
    path = Path(args[-1])
    assert path.name not in state["assets"]
    state["assets"][path.name] = "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest()
elif args[:2] == ["release", "edit"]:
    assert "--draft=false" in args and "--latest=false" in args
    assert len(state["assets"]) == 3
    state["draft"] = False
elif args[0] == "api":
    if args[1] == "--paginate":
        print(json.dumps([[
            {"name": name, "digest": digest, "state": "uploaded"}
            for name, digest in state["assets"].items()
        ]]))
    elif "/git/ref/tags/" in args[1]:
        print(json.dumps({"object": {"type": "commit", "sha": state["candidate"]}}))
    else:
        print(json.dumps({
            "tag_name": state["tag"], "draft": state["draft"],
            "immutable": state["immutable"],
        }))
else:
    sys.exit(f"unexpected CLI request: {args}")
state_path.write_text(json.dumps(state))
"""


class PublisherTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.assets = self.root / "assets"
        self.assets.mkdir()
        archive = self.assets / "kandelo-web.tar.zst.part-000"
        archive.write_bytes(b"archive fixture")
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        (self.assets / "SHA256SUMS").write_text(f"{digest}  {archive.name}\n")
        (self.assets / "build.json").write_text(json.dumps({"commit": CANDIDATE, "tag": TAG}))
        gh = self.root / "gh"
        gh.write_text(GH_FIXTURE)
        gh.chmod(0o755)
        self.state = self.root / "state.json"
        self.state.write_text(json.dumps({
            "exists": False, "draft": True, "immutable": True, "assets": {},
            "candidate": CANDIDATE, "tag": TAG,
        }))

    def publish(self):
        env = dict(os.environ, PATH=f"{self.root}:{os.environ['PATH']}",
                   TEST_RELEASE_STATE=str(self.state), GITHUB_SERVER_URL="https://github.com",
                   GITHUB_REPOSITORY="example/kandelo", GITHUB_RUN_ID="123",
                   GITHUB_STEP_SUMMARY=str(self.root / "summary"))
        return subprocess.run(
            ["bash", str(PUBLISHER), CANDIDATE, str(self.assets)],
            env=env, capture_output=True, text=True,
        )

    def test_publish_and_retry(self):
        result = self.publish()
        self.assertEqual(result.returncode, 0, result.stderr)
        state = self.state.read_text()
        self.assertFalse(json.loads(state)["draft"])
        retry = self.publish()
        self.assertEqual(retry.returncode, 0, retry.stderr)
        self.assertEqual(self.state.read_text(), state)

    def test_refuse_a_changed_archive(self):
        (self.assets / "kandelo-web.tar.zst.part-000").write_bytes(b"wrong")
        self.assertNotEqual(self.publish().returncode, 0)
        self.assertFalse(json.loads(self.state.read_text())["exists"])

    def test_refuse_to_confirm_a_mutable_release(self):
        state = json.loads(self.state.read_text())
        state["immutable"] = False
        self.state.write_text(json.dumps(state))
        self.assertNotEqual(self.publish().returncode, 0)
        self.assertFalse((self.root / "summary").exists())


if __name__ == "__main__":
    unittest.main()
