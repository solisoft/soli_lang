"""Generate PDFs from JSON with the Soli renderer.

    import soli_pdf

    pdf = soli_pdf.render(template=template, data={"invoice": {"number": "F-42"}})
    open("invoice.pdf", "wb").write(pdf)
"""

from __future__ import annotations

import os
from typing import Any, Union

from . import binary
from .errors import BinaryNotFound, DownloadError, Error, RenderError
from .renderer import Rendered, render_with_warnings
from .version import BINARY_VERSION, __version__

__all__ = [
    "BINARY_VERSION",
    "BinaryNotFound",
    "DownloadError",
    "Error",
    "RenderError",
    "Rendered",
    "__version__",
    "render",
    "render_to_file",
    "render_with_warnings",
    "set_binary_path",
]


def render(**options: Any) -> bytes:
    """Render a PDF and return its bytes.

    Takes the keyword arguments of :func:`render_with_warnings`: ``template``,
    ``data`` or ``invoice``, ``xml``, ``title``, ``author``, ``subject``,
    ``profile``, ``password``, ``owner_password``, ``stationery``,
    ``attachments``, ``fonts``, ``image_dirs``, ``images``, ``timeout``.
    """
    return render_with_warnings(**options).pdf


def render_to_file(path: Union[str, "os.PathLike[str]"], **options: Any) -> str:
    """Same as :func:`render`, writing the PDF to ``path``; returns the path."""
    pdf = render(**options)
    with open(path, "wb") as handle:
        handle.write(pdf)
    return os.fspath(path)


def set_binary_path(path: Union[str, "os.PathLike[str]", None]) -> None:
    """Use this render_pdf instead of downloading one (``None`` restores the default).

    The ``SOLI_PDF_BIN`` environment variable does the same.
    """
    binary.set_path(path)
