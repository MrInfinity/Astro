"""Tests for the astro_app Python bindings (stdlib unittest only, no numpy).

Build first:   py -X utf8 python/build_dev.py
Then run:      py -X utf8 -m unittest discover -s python/tests -v
"""

from __future__ import annotations

import ctypes
import math
import os
import random
import struct
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import astro_app as aa  # noqa: E402


def gaussian_field(width, height, stars, background=0.1, noise=0.005, seed=1):
    """Planar mono float list: background + Gaussian noise + circular Gaussian stars.

    ``stars`` is a list of (x, y, amplitude, sigma).
    """
    rng = random.Random(seed)
    px = [background + rng.gauss(0.0, noise) for _ in range(width * height)]
    for sx, sy, amp, sigma in stars:
        r = int(math.ceil(6 * sigma))
        for y in range(max(0, int(sy) - r), min(height, int(sy) + r + 2)):
            for x in range(max(0, int(sx) - r), min(width, int(sx) + r + 2)):
                d2 = (x - sx) ** 2 + (y - sy) ** 2
                px[y * width + x] += amp * math.exp(-d2 / (2 * sigma * sigma))
    return px


class ImageTests(unittest.TestCase):
    def test_new_and_shape(self):
        img = aa.Image(5, 4, 3)
        self.assertEqual((img.width, img.height, img.channels), (5, 4, 3))
        self.assertEqual(img.shape, (3, 4, 5))
        self.assertEqual(aa.Image(2, 2).channels, 1)
        self.assertEqual(img.get(4, 3, 2), 0.0)
        with self.assertRaises(ValueError):
            aa.Image(0, 4)

    def test_bytes_round_trip(self):
        w, h, c = 3, 2, 2
        values = [float(i) * 0.5 - 1.0 for i in range(w * h * c)]
        data = struct.pack(f"<{len(values)}f", *values)
        img = aa.Image.from_bytes(w, h, c, data)
        self.assertEqual(img.to_bytes(), data)
        # Planar, row-major: channel 1, row 1, column 2 is the last sample.
        self.assertEqual(img.get(2, 1, 1), values[-1])
        self.assertEqual(img.get(1, 0, 0), values[1])
        self.assertEqual(aa.Image.from_bytes(w, h, c, bytearray(data)).to_bytes(), data)
        self.assertEqual(aa.image_to_list(aa.image_from_list(values, w, h, c)), values)

    def test_from_bytes_errors(self):
        with self.assertRaises(ValueError):
            aa.Image.from_bytes(2, 2, 1, b"\x00" * 15)
        with self.assertRaises(TypeError):
            aa.Image.from_bytes(2, 2, 1, "not bytes")

    def test_get_set_bounds(self):
        img = aa.Image(4, 3)
        img.set(3, 2, 0, 1.25)
        self.assertEqual(img.get(3, 2), 1.25)
        with self.assertRaises(IndexError):
            img.get(4, 0)
        with self.assertRaises(IndexError):
            img.set(0, 0, 1, 1.0)
        with self.assertRaises(IndexError):
            img.stats(1)

    def test_copy_and_eq(self):
        img = aa.image_from_list([1.0, 2.0, 3.0, 4.0], 2, 2)
        dup = img.copy()
        self.assertEqual(img, dup)
        dup.set(0, 0, 0, 9.0)
        self.assertNotEqual(img, dup)
        self.assertEqual(img.get(0, 0), 1.0)

    def test_array_interface(self):
        w, h, c = 4, 3, 2
        values = [i / 10.0 for i in range(w * h * c)]
        img = aa.image_from_list(values, w, h, c)
        ai = img.__array_interface__
        self.assertEqual(ai["version"], 3)
        self.assertEqual(ai["shape"], (c, h, w))
        self.assertEqual(ai["typestr"], "<f4")
        self.assertIsNone(ai["strides"])
        ptr, readonly = ai["data"]
        self.assertIsInstance(ptr, int)
        self.assertFalse(readonly)
        floats = (ctypes.c_float * (w * h * c)).from_address(ptr)
        for got, want in zip(floats[:6], values[:6]):
            self.assertAlmostEqual(got, want, places=6)
        self.assertAlmostEqual(floats[w * h * c - 1], values[-1], places=6)
        # The view is live and writable: writes through the pointer show up in the image.
        floats[w + 1] = 42.0
        self.assertEqual(img.get(1, 1, 0), 42.0)
        # The buffer does not move.
        self.assertEqual(img.__array_interface__["data"][0], ptr)

    def test_numpy_view_if_available(self):
        try:
            import numpy as np
        except ImportError:
            self.skipTest("numpy not installed")
        img = aa.image_from_list([float(i) for i in range(12)], 3, 2, 2)
        arr = np.asarray(img)
        self.assertEqual(arr.shape, (2, 2, 3))
        self.assertEqual(arr.dtype, np.float32)
        self.assertEqual(arr[1, 1, 2], 11.0)
        arr[0, 0, 0] = -1.0
        self.assertEqual(img.get(0, 0, 0), -1.0)

    def test_stats(self):
        rng = random.Random(7)
        w = h = 64
        values = [0.2 + rng.gauss(0.0, 0.01) for _ in range(w * h)]
        s = aa.image_from_list(values, w, h).stats()
        for key in ("count", "min", "max", "mean", "stddev", "median", "mad", "sigma_mad", "noise"):
            self.assertIn(key, s)
        self.assertEqual(s["count"], w * h)
        self.assertAlmostEqual(s["median"], 0.2, delta=0.002)
        self.assertAlmostEqual(s["mean"], 0.2, delta=0.002)
        self.assertAlmostEqual(s["stddev"], 0.01, delta=0.001)
        self.assertAlmostEqual(s["sigma_mad"], 0.01, delta=0.0015)
        self.assertAlmostEqual(s["noise"], 0.01, delta=0.002)
        self.assertLessEqual(s["min"], s["median"])
        self.assertLessEqual(s["median"], s["max"])


class IoTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def sample_image(self, channels=1):
        w, h = 7, 5
        n = w * h * channels
        return aa.image_from_list([i / (n - 1) for i in range(n)], w, h, channels)

    HEADER = [
        ("OBJECT", "M 42", "target name"),
        ("EXPTIME", 120.5, "seconds"),
        ("GAIN", 100, None),
        ("FLIPPED", True, None),
        ("HISTORY", None, "made by the astro_app tests"),
    ]

    def check_header(self, header):
        values = aa.header_to_dict(header)
        self.assertEqual(values["OBJECT"], "M 42")
        self.assertEqual(values["EXPTIME"], 120.5)
        self.assertEqual(values["GAIN"], 100)
        self.assertIs(values["FLIPPED"], True)
        self.assertEqual(aa.header_get(header, "object"), "M 42")
        cards = {k: c for k, _v, c in header}
        self.assertEqual(cards["EXPTIME"], "seconds")
        history = [c for k, v, c in header if k == "HISTORY"]
        self.assertIn("made by the astro_app tests", history)
        for key, value, comment in header:
            self.assertIsInstance(key, str)
            self.assertTrue(value is None or isinstance(value, (bool, int, float, str)))
            self.assertTrue(comment is None or isinstance(comment, str))

    def round_trip(self, name, **kwargs):
        for channels in (1, 3):
            with self.subTest(file=name, channels=channels, **kwargs):
                img = self.sample_image(channels)
                path = self.dir / name
                aa.write(path, img, self.HEADER, **kwargs)
                back, header, meta = aa.read(str(path))
                self.assertEqual(back.shape, img.shape)
                self.assertEqual(back.to_bytes(), img.to_bytes())
                self.check_header(header)
                self.assertEqual(meta["object"], "M 42")
                self.assertEqual(meta["exposure_s"], 120.5)
                self.assertEqual(meta["sample_format"], "f32")

    def test_fits_round_trip(self):
        self.round_trip("frame.fits")
        _, _, meta = aa.read(self.dir / "frame.fits")
        self.assertEqual(meta["file_format"], "fits")

    def test_xisf_round_trip(self):
        self.round_trip("frame.xisf")
        self.round_trip("zlib.xisf", compression="zlib")
        self.round_trip("lz4.xisf", compression="lz4")
        _, _, meta = aa.read(self.dir / "frame.xisf")
        self.assertEqual(meta["file_format"], "xisf")

    def test_integer_format_and_dict_header(self):
        img = self.sample_image()
        path = self.dir / "u16.fits"
        aa.write(path, img, {"OBJECT": "dict header", "NAXIS": 99}, format="u16")
        back, header, meta = aa.read(path)
        self.assertEqual(meta["sample_format"], "u16")
        self.assertEqual(aa.header_get(header, "OBJECT"), "dict header")
        self.assertNotIn("NAXIS", aa.header_to_dict(header))  # structural keys are the writer's
        for a, b in zip(aa.image_to_list(back), aa.image_to_list(img)):
            self.assertAlmostEqual(a, b, delta=1.0 / 65535)

    def test_write_errors(self):
        img = self.sample_image()
        with self.assertRaises(ValueError):
            aa.write(self.dir / "x.fits", img, format="f16")
        with self.assertRaises(ValueError):
            aa.write(self.dir / "x.xisf", img, compression="zip")
        with self.assertRaises(ValueError):
            aa.write(self.dir / "x.png", img)
        with self.assertRaises(TypeError):
            aa.write(self.dir / "x.fits", img, [("KEY", [1, 2], None)])

    def test_missing_file_raises_oserror(self):
        with self.assertRaises(OSError) as cm:
            aa.read(self.dir / "does-not-exist.fits")
        self.assertIsInstance(cm.exception, FileNotFoundError)
        self.assertIn("does-not-exist.fits", str(cm.exception))

    def test_unknown_extension_raises_valueerror(self):
        with self.assertRaises(ValueError):
            aa.read(self.dir / "notes.txt")

    def test_corrupt_file_raises_oserror(self):
        path = self.dir / "bad.fits"
        path.write_bytes(b"this is not a FITS file" * 10)
        with self.assertRaises(OSError):
            aa.read(path)


class ProcessingTests(unittest.TestCase):
    STARS = [(30.3, 40.7, 0.5, 2.0), (90.6, 25.2, 0.3, 2.0), (60.1, 95.5, 0.4, 2.0), (100.4, 100.8, 0.6, 2.0)]

    def test_detect_stars_synthetic(self):
        w = h = 128
        img = aa.image_from_list(gaussian_field(w, h, self.STARS), w, h)
        result = aa.detect_stars(img)
        stars, quality = result["stars"], result["quality"]
        self.assertEqual(len(stars), len(self.STARS), stars)
        self.assertEqual(quality["stars"], len(self.STARS))
        expected_fwhm = 2.0 * 2.0 * math.sqrt(2.0 * math.log(2.0))
        for sx, sy, _amp, _sigma in self.STARS:
            best = min(stars, key=lambda s: (s["x"] - sx) ** 2 + (s["y"] - sy) ** 2)
            self.assertAlmostEqual(best["x"], sx, delta=0.15)
            self.assertAlmostEqual(best["y"], sy, delta=0.15)
            self.assertAlmostEqual(best["fwhm"], expected_fwhm, delta=0.1 * expected_fwhm)
            self.assertLess(best["eccentricity"], 0.3)
            self.assertGreater(best["flux"], 0.0)
            self.assertGreater(best["hfr"], 0.0)
            for key in ("peak", "theta", "snr", "saturated"):
                self.assertIn(key, best)
        self.assertAlmostEqual(quality["fwhm"], expected_fwhm, delta=0.1 * expected_fwhm)
        self.assertAlmostEqual(quality["background"], 0.1, delta=0.005)
        # Brightest first; max_stars truncates.
        self.assertEqual(len(aa.detect_stars(img, max_stars=2)["stars"]), 2)
        # A huge threshold finds nothing.
        self.assertEqual(aa.detect_stars(img, sigma=1e6)["stars"], [])

    def test_detect_stars_options(self):
        img = aa.image_from_list(gaussian_field(64, 64, [(32.2, 31.7, 0.5, 2.0)]), 64, 64)
        self.assertEqual(len(aa.detect_stars(img, border=4, max_fwhm=20.0)["stars"]), 1)
        self.assertEqual(aa.detect_stars(img, max_fwhm=2.0)["stars"], [])
        with self.assertRaises(TypeError):
            aa.detect_stars(img, bogus=1)
        with self.assertRaises(ValueError):
            aa.detect_stars(img, cfa="XYZW")
        with self.assertRaises(ValueError):
            aa.detect_stars(img, sigma=-1.0)

    def test_detect_stars_cfa(self):
        w = h = 128
        img = aa.image_from_list(gaussian_field(w, h, self.STARS), w, h)
        stars = aa.detect_stars(img, cfa="RGGB")["stars"]
        self.assertEqual(len(stars), len(self.STARS))

    def test_debayer_uniform_mosaic(self):
        w, h = 16, 12
        mosaic = aa.image_from_list([0.5] * (w * h), w, h)
        for method in ("mhc", "bilinear"):
            for pattern in ("RGGB", "BGGR", "grbg", "GBRG"):
                with self.subTest(method=method, pattern=pattern):
                    rgb = aa.debayer(mosaic, pattern, method)
                    self.assertEqual(rgb.shape, (3, h, w))
                    for v in aa.image_to_list(rgb):
                        self.assertAlmostEqual(v, 0.5, places=5)

    def test_debayer_channels(self):
        # A mosaic whose R sites are 1 and others 0: debayered red plane must be ~1 everywhere inside.
        w, h = 16, 16
        vals = [1.0 if (x % 2 == 0 and y % 2 == 0) else 0.0 for y in range(h) for x in range(w)]
        rgb = aa.debayer(aa.image_from_list(vals, w, h), "RGGB", "bilinear")
        self.assertAlmostEqual(rgb.get(7, 7, 0), 1.0, places=5)
        self.assertAlmostEqual(rgb.get(7, 7, 1), 0.0, places=5)
        self.assertAlmostEqual(rgb.get(7, 7, 2), 0.0, places=5)

    def test_debayer_errors(self):
        with self.assertRaises(ValueError):
            aa.debayer(aa.Image(8, 8, 3))
        with self.assertRaises(ValueError):
            aa.debayer(aa.Image(8, 8), "XXXX")
        with self.assertRaises(ValueError):
            aa.debayer(aa.Image(8, 8), method="vng")

    def test_preview_jpeg(self):
        w = h = 64
        img = aa.image_from_list(gaussian_field(w, h, [(32.0, 32.0, 0.5, 2.0)]), w, h)
        jpg = aa.preview_jpeg(img)
        self.assertIsInstance(jpg, bytes)
        self.assertEqual(jpg[:2], b"\xff\xd8")
        self.assertEqual(jpg[-2:], b"\xff\xd9")
        self.assertEqual(aa.preview_jpeg(img, cfa="RGGB", max_dim=16, quality=50)[:2], b"\xff\xd8")
        rgb = aa.debayer(img)
        self.assertEqual(aa.preview_jpeg(rgb)[:2], b"\xff\xd8")
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "p.jpg")
            aa.save_preview(path, img)
            with open(path, "rb") as f:
                self.assertEqual(f.read(2), b"\xff\xd8")


class PipelineTests(unittest.TestCase):
    def test_stack_availability(self):
        if aa.HAS_PIPELINE:
            with self.assertRaises(ValueError):
                aa.stack({"lights": []})
        else:
            with self.assertRaises(RuntimeError):
                aa.stack({})

    @unittest.skipUnless(aa.HAS_PIPELINE, "built without the pipeline feature")
    def test_stack_bad_plan(self):
        with self.assertRaises(ValueError):
            aa.stack("{not json")
        with self.assertRaises(TypeError):
            aa.stack({"lights": ["a.fits"]}, progress=42)


if __name__ == "__main__":
    unittest.main()
