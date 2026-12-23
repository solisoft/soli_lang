"""Local deployment checks. No external accounts or release credentials."""
import base64
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
WWW = (ROOT / ".github/workflows/deploy-www.yml").read_text()


class Release(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name)
        self.archive = self.directory / "soli-linux-amd64.tar.gz"
        self.archive.write_bytes(b"fixture")
        self.digest = hashlib.sha256(self.archive.read_bytes()).hexdigest()

    def verify(self, key="", pin=""):
        return subprocess.run(
            ["bash", ROOT / "scripts/ci/verify-site-release.sh", self.directory],
            env=dict(os.environ, SOLI_VERSION="1.2.3", SOLI_RELEASE_PUBKEY=key,
                     SOLI_WWW_ARCHIVE_PIN=pin),
            capture_output=True, timeout=10,
        ).returncode

    def test_pinned_legacy_archive(self):
        self.assertNotEqual(self.verify(), 0)
        self.assertNotEqual(self.verify(pin="v1.2.2:" + self.digest), 0)
        self.assertEqual(self.verify(pin="v1.2.3:" + self.digest), 0)

    def test_signature_is_mandatory_when_configured(self):
        def openssl(*args, data=b""):
            return subprocess.check_output(["openssl", *args], input=data, timeout=10)

        key = self.directory / "private"
        openssl("genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256",
                "-out", key)
        public = openssl("pkey", "-in", key, "-pubout", "-outform", "DER")
        point = base64.b64encode(public[-65:]).decode()
        self.assertNotEqual(self.verify(point, "v1.2.3:" + self.digest), 0)
        statement = f"v1.2.3\n{self.archive.name}\n{self.digest}\n".encode()
        sig = openssl("dgst", "-sha256", "-sign", key, data=statement)
        self.archive.with_suffix(".gz.sig").write_bytes(base64.b64encode(sig))
        self.assertEqual(self.verify(point), 0)
        self.archive.write_bytes(b"changed")
        self.assertNotEqual(self.verify(point), 0)

    def test_verify_before_extracting(self):
        self.assertLess(WWW.index("bash scripts/ci/verify-site-release.sh"), WWW.index("tar -xzf"))


class Worker(unittest.TestCase):
    def test_worker_audit_is_mandatory(self):
        workflow = (ROOT / ".github/workflows/deploy-cf.yml").read_text()
        audit = workflow.split("- name: Audit the Worker dependencies", 1)[1].split("- name:", 1)[0]
        self.assertIn("cargo audit --deny warnings --file edge/Cargo.lock", audit)
        self.assertNotIn("continue-on-error", audit)
        self.assertNotIn("if:", audit)
        self.assertLess(workflow.index("cargo audit --deny"), workflow.index("scripts/build-edge.sh --pdf"))
        self.assertLess(workflow.index("cargo audit --deny"), workflow.index("- name: Deploy"))


class ServerVersion(unittest.TestCase):
    def test_compare_before_sync(self):
        check = "- name: Require the tested Soli version before sync"
        self.assertLess(WWW.index(check), WWW.index("rsync -rlzv"))
        body = WWW.split(check, 1)[1].split("run: |", 1)[1].split("- name:", 1)[0]
        for reply, ok in [("soli 3.3.3", True), ("soli 3.3.4", False),
                          ("soli 3.3.3-rc1", False), ("", False)]:
            run = subprocess.run(
                ["bash", "-c", 'ssh() { echo "$REPLY"; }\n' + body],
                env=dict(os.environ, REPLY=reply, SOLI_VERSION="3.3.3", HOST="local", USER="ci",
                         SITE_SOLI="soli"),
                cwd=ROOT,
                capture_output=True, timeout=10,
            )
            self.assertEqual(run.returncode == 0, ok, reply)

    def test_the_deployed_manifest_is_pinned_exactly(self):
        step = "- name: Pin the tested Soli version"
        self.assertLess(WWW.index(step), WWW.index("- name: Require the tested Soli version"))
        body = WWW.split(step, 1)[1].split("run: |", 1)[1].split("\n\n", 1)[0]
        with tempfile.TemporaryDirectory() as tmp:
            manifest = Path(tmp) / "www/soli.toml"
            manifest.parent.mkdir()
            manifest.write_text((ROOT / "www/soli.toml").read_text())
            subprocess.run(["bash", "-c", body], cwd=tmp, check=True, timeout=10,
                           env=dict(os.environ, SOLI_VERSION="9.8.7"))
            self.assertIn('soli_version = "=9.8.7"\n', manifest.read_text())


class Waivers(unittest.TestCase):
    def test_expired_missing_and_changed_reviews(self):
        from datetime import date, timedelta
        from check_waivers import problems

        today = date(2026, 12, 12)
        review = {"owner": "team", "reviewed": today, "package": "example",
                  "locks": {"Cargo.lock": ["1.0.0"]}}
        locks = {"Cargo.lock": [{"name": "example", "version": "1.0.0"}]}
        def errors(records, day=today):
            return list(problems(["ID"], records, locks, day))

        self.assertFalse(errors({"ID": review}))
        self.assertTrue(errors({}))
        self.assertTrue(errors({"ID": review}, today + timedelta(days=90)))
        self.assertTrue(errors({"ID": dict(review, owner="")}))
        locks["edge/Cargo.lock"] = locks["Cargo.lock"]
        self.assertTrue(errors({"ID": review}))


if __name__ == "__main__":
    unittest.main()
