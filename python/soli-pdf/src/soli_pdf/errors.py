"""Errors raised by soli_pdf."""

from __future__ import annotations


class Error(Exception):
    """Base class of every soli_pdf error."""


class BinaryNotFound(Error):
    """No usable render_pdf binary: unsupported platform, or a configured path
    that is not an executable."""


class DownloadError(Error):
    """The release asset could not be downloaded, or did not match its SHA-256."""


class RenderError(Error):
    """render_pdf exited non-zero. ``stderr`` holds its message."""

    def __init__(self, returncode: int, stderr: str):
        self.returncode = returncode
        self.stderr = stderr
        message = stderr.strip() or f"render_pdf failed (exit {returncode})"
        super().__init__(message)
