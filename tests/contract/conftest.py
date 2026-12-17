import io
import os
import struct
import time

import httpx
import pytest
from pypdf import PdfReader

BASE_URL = os.environ.get("TARGET_URL", "http://target:5501").rstrip("/")
FIXTURES_HTTP = os.environ.get("FIXTURES_HTTP", "http://fixtures:8080").rstrip("/")
FIXTURES_HTTPS = os.environ.get("FIXTURES_HTTPS", "https://fixtures:8443").rstrip("/")

# A4 as Playwright sends it to Chromium: 8.27in x 11.7in = 595.44pt x 842.4pt.
A4_SHORT, A4_LONG = 595.44, 842.4


def _wait_until_up(url, timeout=60):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            if httpx.get(url, timeout=2).status_code == 200:
                return
        except httpx.HTTPError as e:  # not listening yet
            last = e
        time.sleep(0.5)
    raise RuntimeError(f"{url} did not come up: {last}")


@pytest.fixture(scope="session")
def client():
    _wait_until_up(f"{BASE_URL}/health")
    _wait_until_up(f"{FIXTURES_HTTP}/health")
    with httpx.Client(base_url=BASE_URL, timeout=90) as c:
        yield c


@pytest.fixture(scope="session")
def fixtures():
    return {"http": FIXTURES_HTTP, "https": FIXTURES_HTTPS}


class Pdf:
    def __init__(self, data: bytes):
        assert data[:5] == b"%PDF-", f"not a PDF: {data[:20]!r}"
        self.reader = PdfReader(io.BytesIO(data))
        self.pages = self.reader.pages
        self.text = "\n".join(p.extract_text() or "" for p in self.pages)

    def size(self, index=0):
        box = self.pages[index].mediabox
        return float(box.width), float(box.height)


@pytest.fixture
def parse_pdf():
    return Pdf


def png_size(data: bytes):
    assert data[:8] == b"\x89PNG\r\n\x1a\n", f"not a PNG: {data[:16]!r}"
    width, height = struct.unpack(">II", data[16:24])
    return width, height


@pytest.fixture
def parse_png():
    return png_size
