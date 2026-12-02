"""Run with `python -m unittest discover -s tests` from python/soli-pdf (or pytest)."""

import decimal
import hashlib
import io
import json
import os
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))

import soli_pdf  # noqa: E402
from soli_pdf import binary  # noqa: E402

REPO = Path(__file__).resolve().parents[3]
SAMPLES = REPO / "pdf" / "samples"


@unittest.skipIf(os.name == "nt", "the fake render_pdf is a shell script")
class FakeBinaryTest(unittest.TestCase):
    def fake(self, script):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        path = Path(directory.name) / "render_pdf"
        path.write_text(f"#!/bin/sh\n{script}\n")
        path.chmod(0o755)
        soli_pdf.set_binary_path(path)
        self.addCleanup(soli_pdf.set_binary_path, None)
        return Path(directory.name)

    def test_passes_data_on_stdin_and_reads_pdf_from_stdout(self):
        directory = self.fake("")
        (directory / "render_pdf").write_text(f'#!/bin/sh\ncat > "{directory}/stdin"; printf "%%PDF-fake"\n')
        pdf = soli_pdf.render(template={"content": []}, data={"a": 1, "total": decimal.Decimal("12.30")})
        self.assertEqual(pdf, b"%PDF-fake")
        self.assertEqual(json.loads((directory / "stdin").read_text()), {"a": 1, "total": "12.30"})

    def test_builds_flags(self):
        self.fake('echo "$@" >&2; exit 3')
        with self.assertRaises(soli_pdf.RenderError) as caught:
            soli_pdf.render(template={}, data={}, title="T", images=False, fonts=["/f"], image_dirs=["/img"])
        message = str(caught.exception)
        self.assertEqual(caught.exception.returncode, 3)
        for expected in ("--title T", "--no-images", "--font-dir /f", "--image-dir /img", "--data - -o -"):
            self.assertIn(expected, message)

    def test_invoice_goes_on_stdin_with_its_own_flag(self):
        self.fake('echo "$@" >&2; exit 1')
        with self.assertRaises(soli_pdf.RenderError) as caught:
            soli_pdf.render(template="{}", invoice='{"number": "F-1"}')
        self.assertIn("--invoice - -o -", str(caught.exception))

    def test_temp_files_are_removed(self):
        directory = self.fake("")
        (directory / "render_pdf").write_text(
            f'#!/bin/sh\ncat >/dev/null; echo "$2" > "{directory}/template"; printf x\n'
        )
        soli_pdf.render(template={}, data={})
        template = Path((directory / "template").read_text().strip())
        self.assertFalse(template.exists())

    def test_warnings_are_collected(self):
        self.fake('cat >/dev/null; echo "warning: image skipped" >&2; printf x')
        rendered = soli_pdf.render_with_warnings(template={}, data={})
        self.assertEqual(rendered, (b"x", ["image skipped"]))

    def test_render_to_file(self):
        self.fake('cat >/dev/null; printf "%%PDF-file"')
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory) / "out.pdf"
            self.assertEqual(soli_pdf.render_to_file(out, template={}, data={}), str(out))
            self.assertEqual(out.read_bytes(), b"%PDF-file")


class ArgumentTest(unittest.TestCase):
    def test_needs_data_or_invoice(self):
        with self.assertRaises(ValueError):
            soli_pdf.render(template={})
        with self.assertRaises(ValueError):
            soli_pdf.render(template={}, data={}, invoice={})
        with self.assertRaises(ValueError):
            soli_pdf.render(template={}, invoice={}, xml="<x/>")

    def test_unknown_option(self):
        with self.assertRaises(TypeError):
            soli_pdf.render(template={}, data={}, bogus=1)

    def test_a_single_path_is_not_a_list(self):
        soli_pdf.set_binary_path(sys.executable)
        self.addCleanup(soli_pdf.set_binary_path, None)
        with self.assertRaises(TypeError):
            soli_pdf.render(template={}, data={}, fonts="/f")

    def test_configured_path_must_be_executable(self):
        soli_pdf.set_binary_path("/no/such/render_pdf")
        self.addCleanup(soli_pdf.set_binary_path, None)
        with self.assertRaises(soli_pdf.BinaryNotFound):
            soli_pdf.render(template={}, data={})


class DownloadTest(unittest.TestCase):
    def setUp(self):
        cache = tempfile.TemporaryDirectory()
        self.addCleanup(cache.cleanup)
        patcher = mock.patch.dict(os.environ, {"XDG_CACHE_HOME": cache.name})
        patcher.start()
        self.addCleanup(patcher.stop)
        os.environ.pop("SOLI_PDF_BIN", None)

    def tarball(self, entries):
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
            for name, content in entries.items():
                info = tarfile.TarInfo(name)
                info.size = len(content)
                info.mode = 0o644
                archive.addfile(info, io.BytesIO(content))
        return buffer.getvalue()

    def serve(self, tarball, digest=None):
        digest = digest or hashlib.sha256(tarball).hexdigest()
        responses = {".tar.gz": tarball, ".tar.gz.sha256": f"{digest}\n".encode()}

        def fetch(url):
            for suffix in (".tar.gz.sha256", ".tar.gz"):
                if url.endswith(suffix):
                    return responses[suffix]
            raise AssertionError(url)

        return mock.patch.object(binary, "_fetch", side_effect=fetch)

    def test_installs_the_checked_tarball_with_its_fonts(self):
        name = binary.executable_name()
        tarball = self.tarball({f"./{name}": b"bin", "./fonts/A.ttf": b"font"})
        with self.serve(tarball) as fetch:
            installed = Path(binary.path())
            self.assertEqual(installed, binary.install_dir() / name)
            self.assertEqual(installed.read_bytes(), b"bin")
            self.assertEqual(binary.fonts_dir(), str(installed.parent / "fonts"))
            binary.path()
        self.assertEqual(fetch.call_count, 2, "the second call uses the cache")

    def test_refuses_a_tarball_that_does_not_match_its_sha256(self):
        tarball = self.tarball({f"./{binary.executable_name()}": b"bin"})
        with self.serve(tarball, digest="0" * 64):
            with self.assertRaisesRegex(soli_pdf.DownloadError, "SHA-256 mismatch"):
                binary.path()
        self.assertFalse(binary.install_dir().exists())

    def test_refuses_an_entry_outside_the_install_dir(self):
        tarball = self.tarball({f"./{binary.executable_name()}": b"bin", "../evil": b"x"})
        with self.serve(tarball):
            with self.assertRaisesRegex(soli_pdf.DownloadError, "outside"):
                binary.path()
        self.assertFalse((binary.install_dir().parent / "evil").exists())


@unittest.skipUnless(os.environ.get("SOLI_PDF_BIN") or os.environ.get("SOLI_PDF_DOWNLOAD"),
                     "set SOLI_PDF_BIN to a built render_pdf, or SOLI_PDF_DOWNLOAD=1")
class RealBinaryTest(unittest.TestCase):
    def test_renders_the_letter_sample(self):
        template = json.loads((SAMPLES / "letter.json").read_text())
        data = json.loads((SAMPLES / "letter_data.json").read_text())
        fonts = [REPO / "pdf" / "fonts"] if os.environ.get("SOLI_PDF_BIN") else []
        rendered = soli_pdf.render_with_warnings(template=template, data=data, images=False, fonts=fonts)
        self.assertTrue(rendered.pdf.startswith(b"%PDF-"))


if __name__ == "__main__":
    unittest.main()
