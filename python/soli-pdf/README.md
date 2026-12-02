# soli-pdf

Generate PDFs from JSON in Python, with the [Soli](https://github.com/solisoft/soli_lang) renderer.
No dependencies beyond the standard library; Python 3.9 or later.

## Installation

The package lives in the Soli repository (not on PyPI):

```bash
pip install "soli-pdf @ git+https://github.com/solisoft/soli_lang#subdirectory=python/soli-pdf"
```

or the same line in `requirements.txt`, or with
`uv add "soli-pdf @ git+https://github.com/solisoft/soli_lang#subdirectory=python/soli-pdf"`.

## Usage

```python
import json
import soli_pdf

template = json.load(open("invoice.json"))   # layout: a dict, a list, or JSON text (str/bytes)
pdf = soli_pdf.render(template=template, data={"invoice": {"number": "F-42"}})
open("invoice.pdf", "wb").write(pdf)

soli_pdf.render_to_file("invoice.pdf", template=template, data=data, title="Invoice F-42")

rendered = soli_pdf.render_with_warnings(template=template, data=data)
rendered.pdf, rendered.warnings   # bytes, list of str (skipped images, missing glyphs)
```

Keyword arguments: `title`, `author`, `subject`, `password`, `owner_password`, `stationery`
(letterhead PDF path), `attachments` (paths), `fonts` (extra font directories), `image_dirs`
(directories local images may be read from), `images=False` (do not fetch remote images),
`xml` (Factur-X CII XML, with `profile`), `invoice` instead of `data` for a typed invoice,
and `timeout` (seconds). `Decimal`, `date` and `datetime` values in `data` or `invoice`
are sent as strings (`"12.30"`, `"2026-12-02"`).

Failures raise `soli_pdf.RenderError` (with `stderr` and `returncode`); a missing binary
raises `soli_pdf.BinaryNotFound`, a failed download `soli_pdf.DownloadError`. All three
derive from `soli_pdf.Error`.

Images: `data:` URIs; files under the process's working directory or an `image_dirs`
entry; `http(s)` URLs on public addresses.

Template reference: <https://soli-lang.org/docs/builtins/pdf>.

## The binary

On first use the package downloads `render-pdf-<os>-<arch>.tar.gz` (the `render_pdf`
executable plus the bundled Titillium Web and JetBrains Mono fonts) from the Soli GitHub
release matching `soli_pdf.BINARY_VERSION`, checks it against the published `.sha256`, and
caches it in `~/.cache/soli-pdf/` (`$XDG_CACHE_HOME` if set). To use your own build:
`SOLI_PDF_BIN=/path/to/render_pdf` or `soli_pdf.set_binary_path(...)`. In a container,
run one render at build time so the image ships the binary.

Release builds exist for Linux (amd64, arm64), macOS (arm64, amd64) and Windows (amd64).
The Linux binaries need **glibc 2.35 or later** (Ubuntu 22.04+, Debian 12+, RHEL/Rocky/Alma
10); on an older system — RHEL/Rocky/Alma 9, Amazon Linux 2023, Debian 11, or Alpine (musl),
including the `python:*-alpine` images — every render raises `soli_pdf.RenderError` with
``version `GLIBC_2.35' not found``. Build `render_pdf` on that system
(`cargo build --release --bin render_pdf` in `pdf/`, with `pdf/fonts` copied next to it)
and point `SOLI_PDF_BIN` at it.

## Tests

```bash
python -m unittest discover -s tests            # fake binary, no network
SOLI_PDF_DOWNLOAD=1 python -m unittest discover -s tests   # also downloads and renders
```
