"""Operator-side discovery reports new evidence without making it installable."""

import importlib.util
import json
import stat
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

MODULE = Path(__file__).resolve().parents[1] / "watch-upstream-releases.py"
spec = importlib.util.spec_from_file_location("upstream_watch_test", MODULE)
watch = importlib.util.module_from_spec(spec)
spec.loader.exec_module(watch)


def pin(name, kind="github", repo=None):
    return SimpleNamespace(app_id=name, upstream={"kind": kind, "repo": repo or f"team/{name}"})


class UpstreamWatchTest(unittest.TestCase):
    def test_new_release_and_published_advisory_report_once_without_installable_update(self):
        pins = [pin("one"), pin("internal", "internal")]
        def release(_pin, _offline):
            return {"status": "BEHIND", "latest": "v1.2.3", "shipped": "v1.2.2"}
        def advisory(_repo):
            return {"GHSA-abcd-1234-efgh"}
        first, notices = watch.discover(pins, {}, 4, release, advisory)
        self.assertEqual([notice["type"] for notice in notices], ["upstream_release", "security_advisory"])
        self.assertTrue(all(notice["action"] == "review_only" for notice in notices))
        self.assertEqual(first["pending_review"], notices)
        self.assertNotIn("internal", first["apps"])
        second, notices = watch.discover(pins, first, 4, release, advisory)
        self.assertEqual(notices, [])
        self.assertEqual(second["apps"], first["apps"])
        self.assertEqual(second["pending_review"], first["pending_review"])

    def test_bounded_rotation_and_unavailable_advisory_preserve_last_seen(self):
        pins = [pin("a"), pin("b"), pin("c")]
        def release(_pin, _offline):
            return {"status": "CURRENT", "latest": "1.0.0", "shipped": "1.0.0"}
        first, _ = watch.discover(pins, {}, 1, release, lambda _: {"GHSA-abcd-1234-efgh"})
        self.assertEqual(list(first["apps"]), ["a"])
        second, _ = watch.discover(pins, first, 1, release, lambda _: set())
        self.assertEqual(list(second["apps"]), ["a", "b"])
        def unavailable(_repo):
            raise OSError("rate limited")
        rotated, notices = watch.discover(pins, {**second, "cursor": 0}, 1, release, unavailable)
        self.assertEqual(notices, [])
        self.assertEqual(rotated["apps"]["a"]["advisories"], ["GHSA-abcd-1234-efgh"])

    def test_opaque_release_is_review_only_and_invalid_repositories_are_skipped(self):
        pins = [pin("one", repo="team/one"), pin("bad", repo="evil/../../local")]
        state, notices = watch.discover(pins, {}, 4,
                                        lambda *_: {"status": "UNCOMPARABLE", "latest": "build-123", "shipped": "build-122"},
                                        lambda _: set())
        self.assertEqual(notices, [{"type": "upstream_release", "app": "one", "release": "build-123",
                                    "shipped": "build-122", "status": "UNCOMPARABLE", "action": "review_only"}])
        self.assertNotIn("bad", state["apps"])

    def test_state_is_atomic_private_and_restorable(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "operator" / "state.json"
            state = {"version": 1, "cursor": 1, "apps": {"one": {"release": "v2"}}}
            watch.write_state(path, state)
            self.assertEqual(json.loads(path.read_text()), state)
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
            self.assertEqual(stat.S_IMODE(path.parent.stat().st_mode), 0o700)
            self.assertFalse(list(path.parent.glob(".upstream-*")))

    def test_public_advisory_parser_rejects_unpublished_and_untrusted_ids(self):
        with patch.object(watch.checker, "http_json", return_value=[
            {"ghsa_id": "GHSA-abcd-1234-efgh", "state": "published"},
            {"ghsa_id": "GHSA-other-1234-efgh", "state": "draft"},
            {"ghsa_id": "../../private", "state": "published"},
        ]):
            self.assertEqual(watch.published_github_advisories("team/project"), {"GHSA-abcd-1234-efgh"})

    def test_offline_scan_never_fetches_release_or_advisory(self):
        seen = []
        def check(_pin, offline):
            seen.append(offline)
            return {"status": "SKIPPED", "latest": "", "shipped": "1.0.0"}
        state, notices = watch.discover([pin("one")], {}, 4, check,
                                        lambda _: self.fail("offline advisory fetch"), offline=True)
        self.assertEqual(seen, [True])
        self.assertEqual(notices, [])
        self.assertEqual(state["cursor"], 0)


if __name__ == "__main__":
    unittest.main()
