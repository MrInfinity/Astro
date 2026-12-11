"""Python bindings for astro-app.

The heavy lifting lives in the Rust extension ``astro_app._native``; this module
re-exports it and adds a few pure-Python conveniences.

    >>> import astro_app as aa
    >>> img, header, meta = aa.read("light.fits")
    >>> img.shape                      # (channels, height, width)
    >>> aa.detect_stars(img, cfa=meta.get("cfa"))["quality"]["fwhm"]

With NumPy installed, ``numpy.asarray(img)`` is a zero-copy ``float32`` view.
"""

from __future__ import annotations

import json
import os
import struct
from typing import Any, Iterable, Mapping, Optional, Sequence, Tuple, Union

from . import _native
from ._native import Image, debayer, detect_stars, preview_jpeg, read, write

__version__: str = _native.__version__

#: True when the extension was built with the ``pipeline`` cargo feature (``stack()`` available).
HAS_PIPELINE: bool = bool(getattr(_native, "HAS_PIPELINE", False))

HeaderCard = Tuple[str, Union[None, bool, int, float, str], Optional[str]]
PathLike = Union[str, "os.PathLike[str]"]

__all__ = [
    "HAS_PIPELINE",
    "HeaderCard",
    "Image",
    "debayer",
    "detect_stars",
    "header_get",
    "header_to_dict",
    "image_from_list",
    "image_to_list",
    "preview_jpeg",
    "read",
    "save_preview",
    "stack",
    "write",
]


def image_from_list(values: Sequence[float], width: int, height: int, channels: int = 1) -> Image:
    """Build an :class:`Image` from a flat planar sequence of floats (``c*h*w`` values)."""
    n = width * height * channels
    if len(values) != n:
        raise ValueError(f"{width}x{height}x{channels} image needs {n} values, got {len(values)}")
    return Image.from_bytes(width, height, channels, struct.pack(f"<{n}f", *values))


def image_to_list(image: Image) -> list:
    """All samples of ``image`` as a flat planar list of floats."""
    n = image.width * image.height * image.channels
    return list(struct.unpack(f"<{n}f", image.to_bytes()))


def header_to_dict(header: Iterable[HeaderCard]) -> dict:
    """``{key: value}`` of the valued cards (first occurrence wins; commentary cards skipped)."""
    out: dict = {}
    for key, value, _comment in header:
        if value is not None and key not in out:
            out[key] = value
    return out


def header_get(header: Iterable[HeaderCard], key: str, default: Any = None) -> Any:
    """Value of the first card named ``key`` (case-insensitive), or ``default``."""
    key = key.strip().upper()
    for k, value, _comment in header:
        if k == key and value is not None:
            return value
    return default


def save_preview(path: PathLike, image: Image, cfa: Optional[str] = None, max_dim: int = 1600, quality: int = 88) -> None:
    """Write an auto-stretched JPEG preview of ``image`` to ``path``."""
    with open(path, "wb") as f:
        f.write(preview_jpeg(image, cfa=cfa, max_dim=max_dim, quality=quality))


def stack(plan: Union[Mapping[str, Any], str, PathLike], progress=None) -> dict:
    """Run a stacking plan through the full pipeline and return the result as a dict.

    ``plan`` is a dict, a JSON string, or the path of a ``.json`` plan file. ``progress`` is
    called with ``{"stage", "fraction", "message"}`` dicts; raising from it (or pressing
    Ctrl+C) cancels the run. Requires the extension to be built with ``--features pipeline``.
    """
    if not HAS_PIPELINE:
        raise RuntimeError(
            "astro_app was built without the 'pipeline' feature; rebuild with "
            "`py -X utf8 python/build_dev.py --features pipeline`"
        )
    if isinstance(plan, os.PathLike) or (
        isinstance(plan, str) and not plan.lstrip().startswith("{") and plan.lower().endswith(".json")
    ):
        with open(plan, encoding="utf-8") as f:
            plan = json.load(f)
    return _native.stack(plan, progress)
