"""Builds the render_pdf command line and runs it."""

from __future__ import annotations

import datetime
import decimal
import json
import os
import subprocess
import tempfile
from typing import Any, Iterable, List, NamedTuple, Optional, Union

from . import binary
from .errors import RenderError

PathLike = Union[str, "os.PathLike[str]"]

# option => flag for the plain `--flag value` options.
_VALUE_FLAGS = {
    "title": "--title",
    "author": "--author",
    "subject": "--subject",
    "profile": "--profile",
    "password": "--password",
    "owner_password": "--owner-password",
}


class Rendered(NamedTuple):
    """A PDF and the warnings render_pdf printed (skipped images, missing glyphs…)."""

    pdf: bytes
    warnings: List[str]


def render_with_warnings(
    *,
    template: Any,
    data: Any = None,
    invoice: Any = None,
    xml: Union[str, bytes, None] = None,
    title: Optional[str] = None,
    author: Optional[str] = None,
    subject: Optional[str] = None,
    profile: Optional[str] = None,
    password: Optional[str] = None,
    owner_password: Optional[str] = None,
    stationery: Optional[PathLike] = None,
    attachments: Iterable[PathLike] = (),
    fonts: Iterable[PathLike] = (),
    image_dirs: Iterable[PathLike] = (),
    images: bool = True,
    timeout: Optional[float] = None,
) -> Rendered:
    """Render a PDF; return its bytes with render_pdf's warnings.

    ``template``, ``data`` and ``invoice`` take a dict or list (serialised to
    JSON) or a ``str``/``bytes`` holding JSON text. Give exactly one of
    ``data`` and ``invoice``. Raises :class:`RenderError` when render_pdf fails.
    """
    if (data is None) == (invoice is None):
        raise ValueError("give either data= or invoice=")
    if invoice is not None and xml is not None:
        raise ValueError("xml= cannot be combined with invoice=")

    temp_paths: List[str] = []
    try:
        # The template goes through a temp file; the data (or invoice) travels on stdin.
        argv = [binary.path(), "--template", _temp_file(_json(template), temp_paths)]
        argv += ["--invoice" if data is None else "--data", "-", "-o", "-"]

        values = {
            "title": title,
            "author": author,
            "subject": subject,
            "profile": profile,
            "password": password,
            "owner_password": owner_password,
        }
        for key, flag in _VALUE_FLAGS.items():
            if values[key] is not None:
                argv += [flag, str(values[key])]
        if not images:
            argv.append("--no-images")
        if stationery is not None:
            argv += ["--stationery", os.fspath(stationery)]
        for attachment in _paths(attachments, "attachments"):
            argv += ["--attach", attachment]
        if xml is not None:
            argv += ["--xml", _temp_file(xml, temp_paths, suffix=".xml")]
        for directory in _paths(image_dirs, "image_dirs"):
            argv += ["--image-dir", directory]
        font_dirs = _paths(fonts, "fonts")
        bundled = binary.fonts_dir()
        if bundled:
            font_dirs.append(bundled)
        for directory in font_dirs:
            argv += ["--font-dir", directory]

        completed = subprocess.run(
            argv,
            input=_json(invoice if data is None else data),
            capture_output=True,
            timeout=timeout,
        )
    finally:
        for temp_path in temp_paths:
            try:
                os.unlink(temp_path)
            except OSError:
                pass

    stderr = completed.stderr.decode("utf-8", "replace")
    if completed.returncode != 0:
        raise RenderError(completed.returncode, stderr)
    warnings = [
        line[len("warning:") :].strip()
        for line in stderr.splitlines()
        if line.startswith("warning:")
    ]
    return Rendered(completed.stdout, warnings)


def _json(value: Any) -> bytes:
    if isinstance(value, bytes):
        return value
    if isinstance(value, str):
        return value.encode("utf-8")
    return json.dumps(value, ensure_ascii=False, default=_json_default).encode("utf-8")


def _json_default(value: Any) -> Any:
    # Amounts often arrive as Decimal (Django, SQLAlchemy): render_pdf takes a
    # numeric string wherever it takes a number.
    if isinstance(value, decimal.Decimal):
        return str(value)
    if isinstance(value, (datetime.date, datetime.datetime, datetime.time)):
        return value.isoformat()
    raise TypeError(f"Object of type {type(value).__name__} is not JSON serializable")


def _paths(values: Iterable[PathLike], name: str) -> List[str]:
    if isinstance(values, (str, bytes, os.PathLike)):
        raise TypeError(f"{name}= takes a list of paths, not a single path")
    return [os.fspath(value) for value in values]


def _temp_file(content: Union[str, bytes], temp_paths: List[str], suffix: str = ".json") -> str:
    # delete=False: Windows cannot open a NamedTemporaryFile a second time while it is open.
    with tempfile.NamedTemporaryFile(prefix="soli-pdf", suffix=suffix, delete=False) as handle:
        temp_paths.append(handle.name)
        handle.write(content.encode("utf-8") if isinstance(content, str) else content)
    return handle.name
