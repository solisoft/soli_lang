"""Finds the render_pdf executable, downloading the release tarball on first use."""

from __future__ import annotations

import hashlib
import io
import os
import platform
import shutil
import sys
import tarfile
import tempfile
import threading
import urllib.error
import urllib.request
from pathlib import Path
from typing import Optional, Union

from .errors import BinaryNotFound, DownloadError
from .version import BINARY_VERSION

RELEASE_URL = "https://github.com/solisoft/soli_lang/releases/download"

_configured: Optional[str] = None
_lock = threading.Lock()


def set_path(path: Union[str, os.PathLike, None]) -> None:
    """Use this render_pdf instead of the downloaded one (``None`` restores the default)."""
    global _configured
    _configured = None if path is None else os.fspath(path)


def path() -> str:
    """Absolute path of the executable, downloading it on first use."""
    configured = _configured or os.environ.get("SOLI_PDF_BIN")
    if configured:
        return _check(configured)

    installed = install_dir() / executable_name()
    if not _is_executable(installed):
        with _lock:
            if not _is_executable(installed):
                _download()
    return str(installed)


def fonts_dir() -> Optional[str]:
    """Directory holding the bundled fonts next to the executable, if any."""
    directory = Path(path()).parent / "fonts"
    return str(directory) if directory.is_dir() else None


def artifact() -> str:
    return f"render-pdf-{_os()}-{_arch()}"


def executable_name() -> str:
    return "render_pdf.exe" if _os() == "windows" else "render_pdf"


def install_dir() -> Path:
    cache = os.environ.get("XDG_CACHE_HOME") or os.path.join(Path.home(), ".cache")
    return Path(cache) / "soli-pdf" / BINARY_VERSION / artifact()


def _check(configured: str) -> str:
    if not _is_executable(Path(configured)):
        raise BinaryNotFound(f"not executable: {configured}")
    return os.path.abspath(configured)


def _is_executable(candidate: Path) -> bool:
    return candidate.is_file() and os.access(candidate, os.X_OK)


def _os() -> str:
    if sys.platform.startswith("linux"):
        return "linux"
    if sys.platform == "darwin":
        return "darwin"
    if sys.platform in ("win32", "cygwin"):
        return "windows"
    raise BinaryNotFound(f"unsupported OS: {sys.platform}")


def _arch() -> str:
    machine = platform.machine().lower()
    if machine in ("x86_64", "amd64", "x64"):
        return "amd64"
    if machine in ("aarch64", "arm64"):
        return "arm64"
    raise BinaryNotFound(f"unsupported CPU: {platform.machine()}")


def _download() -> None:
    base = f"{RELEASE_URL}/v{BINARY_VERSION}/{artifact()}.tar.gz"
    tarball = _fetch(base)
    published = _fetch(base + ".sha256").decode("ascii", "replace").split()
    expected = published[0].lower() if published else ""
    actual = hashlib.sha256(tarball).hexdigest()
    if actual != expected:
        raise DownloadError(f"SHA-256 mismatch for {base}: expected {expected}, got {actual}")
    _extract(tarball)


def _extract(tarball: bytes) -> None:
    """Unpack into a sibling temp dir, then rename: a half-extracted install is never visible."""
    target = install_dir()
    target.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix="soli-pdf", dir=target.parent))
    try:
        unpacked = staging / "out"
        unpacked.mkdir()
        try:
            with tarfile.open(fileobj=io.BytesIO(tarball), mode="r:gz") as archive:
                _safe_extract(archive, unpacked)
        except (tarfile.TarError, OSError) as error:
            raise DownloadError(f"could not extract the release tarball: {error}") from error

        binary = unpacked / executable_name()
        if not binary.is_file():
            raise DownloadError(f"{executable_name()} missing from the release tarball")
        binary.chmod(0o755)
        shutil.rmtree(target, ignore_errors=True)
        try:
            os.replace(unpacked, target)
        except OSError:
            # Another process installed it in the meantime: theirs is as good.
            if not _is_executable(target / executable_name()):
                raise
    finally:
        shutil.rmtree(staging, ignore_errors=True)


def _safe_extract(archive: tarfile.TarFile, destination: Path) -> None:
    """Extract regular files and directories only, never outside `destination`."""
    root = destination.resolve()
    for member in archive.getmembers():
        resolved = (destination / member.name).resolve()
        if resolved != root and root not in resolved.parents:
            raise DownloadError(f"refusing to extract {member.name!r} outside the install directory")
        if not (member.isfile() or member.isdir()):
            raise DownloadError(f"unexpected entry {member.name!r} in the release tarball")
    if hasattr(tarfile, "data_filter"):
        archive.extractall(destination, filter="data")
    else:  # Python < 3.12 without the backported filter: members were checked above.
        archive.extractall(destination)


def _fetch(url: str) -> bytes:
    request = urllib.request.Request(url, headers={"User-Agent": "soli-pdf-python"})
    try:
        with urllib.request.urlopen(request, timeout=120) as response:
            return response.read()
    except urllib.error.HTTPError as error:
        raise DownloadError(f"{url}: HTTP {error.code}") from error
    except (urllib.error.URLError, OSError) as error:
        raise DownloadError(f"{url}: {error}") from error
