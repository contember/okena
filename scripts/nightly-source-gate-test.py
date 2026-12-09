"""Exercise the nightly source comparison through its command-line interface."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


GATE = Path(__file__).with_name("nightly-source-gate.py").resolve()
NIGHTLY = "nightly-20261122-abcdef0"
NEXT_NIGHTLY = "nightly-20261123-aaaaaaa"
STABLE = "v0.47.2"
ASSET_NAMES = (
    "SHA256SUMS",
    "okena-linux-x64.tar.gz",
    "okena-windows-x64.zip",
    "okena-macos-arm64.zip",
    "okena-macos-x64.zip",
    "nightly.json",
)


def release(tag, published_at="2026-11-22T12:00:00Z", *, prerelease=True, draft=False):
    return {
        "tag_name": tag,
        "published_at": published_at,
        "prerelease": prerelease,
        "draft": draft,
        "assets": [{"name": name, "state": "uploaded"} for name in ASSET_NAMES],
    }


class SourceGateTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="nightly-source-gate-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.origin = self.root / "origin"
        self.git("init", "--quiet", "--initial-branch=main", str(self.origin), cwd=self.root)
        self.git("config", "--local", "uploadpack.allowFilter", "true")
        self.write("Cargo.toml", '[package]\nname = "nightly-test"\n')
        self.write("src/main.rs", "original\n")
        self.commit("initial application")

    def git(self, *args, cwd=None):
        result = subprocess.run(
            [
                "git", "-c", "user.name=Nightly Gate Test", "-c", "user.email=nightly-gate@example.invalid",
                "-c", "commit.gpgsign=false", "-c", "tag.gpgSign=false", *args,
            ],
            cwd=cwd or self.origin,
            capture_output=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.strip()

    def write(self, name, contents):
        path = self.origin / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents, encoding="utf-8", newline="\n")

    def commit(self, message):
        self.git("add", "--all")
        self.git("commit", "--quiet", "-m", message)

    def run_gate(self, releases=(), *, sha=None, stdin=None):
        clone = Path(tempfile.mkdtemp(dir=self.root))
        self.git(
            "clone", "--quiet", "--no-tags", "--depth=1", "--filter=blob:none", "--no-checkout",
            self.origin.as_uri(), str(clone),
        )
        self.git(
            "sparse-checkout", "set", "--no-cone", "--",
            "/scripts/nightly-gate.sh", "/scripts/nightly-release-gate.sh", "/scripts/nightly-resolve.sh",
            "/scripts/nightly-source-gate.py", "/Cargo.toml", cwd=clone,
        )
        self.git("checkout", "--quiet", "main", cwd=clone)
        self.assertEqual(self.git("rev-parse", "--is-shallow-repository", cwd=clone), "true")
        configuration = self.git(
            "config", "--get-regexp", r"^(core\.sparsecheckout|remote\.origin\.(promisor|partialclonefilter))$",
            cwd=clone,
        )
        self.assertCountEqual(configuration.splitlines(), (
            "core.sparsecheckout true", "remote.origin.promisor true", "remote.origin.partialclonefilter blob:none",
        ))
        self.assertTrue((clone / "Cargo.toml").is_file())
        self.assertFalse((clone / "src/main.rs").exists())
        if sha is None:
            sha = self.git("rev-parse", "HEAD", cwd=clone)
        if stdin is None:
            stdin = "".join(json.dumps(item) + "\n" for item in releases)
        return subprocess.run(
            [sys.executable, "-B", str(GATE), sha],
            cwd=clone,
            input=stdin,
            capture_output=True,
            encoding="utf-8",
            check=False,
        )

    def assert_decision(self, expected, *releases):
        result = self.run_gate(releases)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), expected)

    def assert_failure(self, result, detail):
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertEqual(result.stdout, "")
        self.assertIn(detail, result.stderr)

    def test_stable_releases_cannot_hide_main_changes_since_latest_nightly(self):
        self.git("tag", NIGHTLY)
        self.git("switch", "--quiet", "-c", "release-line")
        self.write("src/fix.rs", "C\n")
        self.commit("ship C from A")
        self.git("tag", STABLE)

        self.git("switch", "--quiet", "main")
        self.write("src/feature.rs", "B\n")
        self.commit("add B to A")
        self.git("cherry-pick", "release-line")
        self.git("tag", "v0.47.3")

        nightly = release(NIGHTLY)
        # The release's target metadata can disagree with the actual tag.
        nightly["target_commitish"] = self.git("rev-parse", "HEAD")
        partial_stable = release(STABLE, "2026-11-23T12:00:00Z", prerelease=False)
        identical_stable = release("v0.47.3", "2026-11-24T12:00:00Z", prerelease=False)
        self.assert_decision("build", partial_stable, nightly)
        self.assert_decision("build", identical_stable, partial_stable, nightly)

    def test_unchanged_application_skips_using_annotated_nightly_tag(self):
        self.git("tag", "-a", NIGHTLY, "-m", "published nightly")
        nightly = release(NIGHTLY)
        nightly["target_commitish"] = "f" * 40
        self.assert_decision(f"skip: main has no application changes since {NIGHTLY}", nightly)

    def test_documentation_changes_skip(self):
        self.git("tag", NIGHTLY)
        for path in ("README.md", "CLAUDE.md", "docs/guide.txt", ".github/assets/icon.png"):
            self.write(path, "documentation change\n")
        self.commit("update documentation")
        self.assert_decision(f"skip: main has no application changes since {NIGHTLY}", release(NIGHTLY))

    def test_validation_and_nightly_gate_changes_skip(self):
        self.git("tag", NIGHTLY)
        for path in (
            ".github/workflows/build.yml", ".github/workflows/windows-tests.yml",
            ".github/workflows/android.yml", ".github/workflows/ios.yml",
            "scripts/nightly-gate.sh", "scripts/nightly-release-gate.sh", "scripts/nightly-gate-test.sh",
            "scripts/nightly-resolve.sh", "scripts/nightly-source-gate.py", "scripts/nightly-source-gate-test.py",
            "scripts/nightly-catch-up.sh", ".github/workflows/nightly-catch-up.yml",
            "scripts/audit-daemon-client-gaps.sh",
        ):
            self.write(path, "validation change\n")
        self.commit("update validation")
        self.assert_decision(f"skip: main has no application changes since {NIGHTLY}", release(NIGHTLY))

    def test_runtime_build_and_packaging_changes_build(self):
        for index, path in enumerate((
            "src/main.rs", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "scripts/bundle-macos.sh",
            ".github/workflows/desktop-build.yml", ".github/workflows/nightly.yml",
            "crates/okena-cli/src/skill.md", "docs-extra/guide.txt",
        )):
            with self.subTest(path=path):
                tag = f"nightly-20261122-{index:07x}"
                self.git("tag", tag)
                self.write(path, "application change\n")
                self.commit(f"change {path}")
                self.assert_decision("build", release(tag))

    def test_application_rename_to_ignored_directory_builds(self):
        self.git("tag", NIGHTLY)
        (self.origin / "docs").mkdir()
        self.git("mv", "src/main.rs", "docs/main.rs")
        self.commit("move application into documentation")
        self.assert_decision("build", release(NIGHTLY))

    def test_reverting_to_older_nightly_tree_builds(self):
        self.git("tag", NIGHTLY)
        older = release(NIGHTLY, "2026-11-23T02:00:00+02:00")
        self.write("src/main.rs", "changed\n")
        self.commit("change application")
        self.git("tag", NEXT_NIGHTLY)
        latest = release(NEXT_NIGHTLY, "2026-11-23T01:00:00Z")
        self.write("src/main.rs", "original\n")
        self.commit("restore older tree")
        older["target_commitish"] = self.git("rev-parse", "HEAD")
        self.assert_decision("build", latest, older)

    def test_no_usable_nightly_builds(self):
        self.assert_decision("build")
        self.git("tag", STABLE)
        self.assert_decision(
            "build",
            release(STABLE, prerelease=False),
            release(NIGHTLY, None, draft=True),
            release(NIGHTLY, prerelease=False),
            release("nightly-invalid"),
            release("v0.47.3-beta.1"),
        )

    def test_only_complete_uploaded_nightly_inventory_is_usable(self):
        self.git("tag", NIGHTLY)
        missing_manifest = release(NEXT_NIGHTLY, "2026-11-23T12:00:00Z")
        missing_manifest["assets"].pop()
        incomplete_upload = release("nightly-20261124-bbbbbbb", "2026-11-24T12:00:00Z")
        incomplete_upload["assets"][-2]["state"] = "new"
        self.assert_decision(
            f"skip: main has no application changes since {NIGHTLY}",
            missing_manifest, release(NIGHTLY), incomplete_upload,
        )

    def test_invalid_asset_shape_fails(self):
        invalid = release(NIGHTLY)
        invalid["assets"] = [{"name": "SHA256SUMS"}]
        self.assert_failure(self.run_gate([invalid]), "release record")

    def test_timestamp_without_timezone_fails(self):
        invalid = release(NIGHTLY, "2026-11-22T12:00:00")
        self.assert_failure(self.run_gate([invalid]), "time zone")

    def test_invalid_json_and_invalid_record_shape_fail(self):
        for content in ('{"tag_name":', '[]', '{}', '{"message":"Bad credentials"}'):
            with self.subTest(content=content):
                self.assert_failure(self.run_gate(stdin=content + "\n"), "release record")

    def test_missing_latest_nightly_ref_fails_even_if_older_nightly_matches(self):
        self.git("tag", NIGHTLY)
        latest = release(NEXT_NIGHTLY, "2026-11-23T12:00:00Z")
        self.assert_failure(self.run_gate([latest, release(NIGHTLY)]), "git fetch")

    def test_non_commit_nightly_ref_fails(self):
        self.git("tag", NIGHTLY, "HEAD^{tree}")
        self.assert_failure(self.run_gate([release(NIGHTLY)]), "git rev-parse")

    def test_invalid_sha_fails_without_a_baseline(self):
        for sha in ("f" * 40, "--help"):
            with self.subTest(sha=sha):
                self.assert_failure(self.run_gate(sha=sha), "main SHA")


if __name__ == "__main__":
    unittest.main()
