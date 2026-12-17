"""Black-box HTTP contract of Simplz.PDF.

Every test talks to the running service over HTTP only, so the same suite
checks any implementation (the Python original and the Rust rewrite). Point it
at one with TARGET_URL.
"""

import concurrent.futures

import pytest

from conftest import A4_LONG, A4_SHORT

TOL = 1.5  # points


def assert_a4(size, landscape=False):
    w, h = size
    exp_w, exp_h = (A4_LONG, A4_SHORT) if landscape else (A4_SHORT, A4_LONG)
    assert abs(w - exp_w) < TOL and abs(h - exp_h) < TOL, f"page is {w}x{h}, expected {exp_w}x{exp_h}"


def assert_inline(resp, filename, media_type):
    assert resp.status_code == 200, resp.text[:500]
    assert resp.headers["content-type"].startswith(media_type)
    assert resp.headers["content-disposition"] == f'inline; filename="{filename}"'


# --- simple endpoints -------------------------------------------------------


def test_index(client):
    r = client.get("/")
    assert r.status_code == 200
    assert r.headers["content-type"].startswith("text/plain")
    assert r.text == "PostMe! PDF!!"


def test_health(client):
    r = client.get("/health")
    assert r.status_code == 200
    assert r.headers["content-type"].startswith("application/json")
    assert r.json() == {"status": "ok"}


def test_unknown_route_is_404(client):
    assert client.get("/nope").status_code == 404


def test_routes_are_case_sensitive(client):
    assert client.get("/test").status_code == 404


def test_wrong_method_is_405(client):
    assert client.get("/PDF").status_code == 405


# --- GET /Test --------------------------------------------------------------


def test_test_pdf(client, parse_pdf):
    r = client.get("/Test")
    assert_inline(r, "test.pdf", "application/pdf")
    pdf = parse_pdf(r.content)
    assert len(pdf.pages) == 1
    assert_a4(pdf.size())
    assert "Test" in pdf.text


# --- POST /PDF --------------------------------------------------------------


def test_pdf_from_html(client, parse_pdf):
    html = "<html><body><h1>Hello Simplz</h1><p>Rendered body text</p></body></html>"
    r = client.post("/PDF", content=html.encode(), headers={"Content-Type": "text/html"})
    assert_inline(r, "document.pdf", "application/pdf")
    pdf = parse_pdf(r.content)
    assert "Hello Simplz" in pdf.text
    assert "Rendered body text" in pdf.text
    assert_a4(pdf.size())


def test_pdf_unicode(client, parse_pdf):
    html = '<html><head><meta charset="utf-8"></head><body><p>Καλημέρα κόσμε — Grüße — 日本語</p></body></html>'
    r = client.post("/PDF", content=html.encode("utf-8"))
    pdf = parse_pdf(r.content)
    assert "Καλημέρα" in pdf.text
    assert "Grüße" in pdf.text


def test_pdf_body_without_charset_meta_is_utf8(client, parse_pdf):
    r = client.post("/PDF", content="<p>Ψάρι</p>".encode("utf-8"))
    assert "Ψάρι" in parse_pdf(r.content).text


def test_pdf_multi_page(client, parse_pdf):
    html = "".join(f'<div style="page-break-after:always">PAGE-{i}</div>' for i in range(5))
    r = client.post("/PDF", content=html.encode())
    pdf = parse_pdf(r.content)
    assert len(pdf.pages) == 5
    for i in range(5):
        assert f"PAGE-{i}" in pdf.text


def test_pdf_has_no_margins(client, parse_pdf):
    # A box exactly the size of the page fits on one page only when the
    # margins are zero (Playwright's default for page.pdf).
    html = """<style>html,body{margin:0}</style>
    <div style="width:8.27in;height:11.6in;background:#ccc">FULLBLEED</div>"""
    pdf = parse_pdf(client.post("/PDF", content=html.encode()).content)
    assert len(pdf.pages) == 1


def test_pdf_runs_scripts_before_printing(client, parse_pdf):
    html = "<div id=x>static</div><script>document.getElementById('x').textContent='SCRIPTED'</script>"
    pdf = parse_pdf(client.post("/PDF", content=html.encode()).content)
    assert "SCRIPTED" in pdf.text


def test_pdf_waits_for_load_of_subresources(client, parse_pdf, fixtures):
    # The image is served by the fixture server; the text after onload only
    # appears if the page's load event fired before printing.
    html = f"""<img src="{fixtures['http']}/api/late"
      onerror="document.getElementById('x').textContent='IMG-SETTLED'">
      <div id=x>pending</div>"""
    pdf = parse_pdf(client.post("/PDF", content=html.encode()).content)
    assert "IMG-SETTLED" in pdf.text


def test_pdf_empty_body(client, parse_pdf):
    r = client.post("/PDF", content=b"")
    assert r.status_code == 200
    assert len(parse_pdf(r.content).pages) == 1


def test_pdf_invalid_utf8_is_500(client):
    r = client.post("/PDF", content=b"\xff\xfe\xfa not utf8")
    assert r.status_code == 500
    assert "detail" in r.json()


def test_pdf_large_document(client, parse_pdf):
    rows = "".join(f"<tr><td>{i}</td><td>row {i}</td></tr>" for i in range(3000))
    html = f"<table>{rows}</table><p>END-OF-DOC</p>"
    r = client.post("/PDF", content=html.encode())
    pdf = parse_pdf(r.content)
    assert len(pdf.pages) > 10
    assert "END-OF-DOC" in pdf.text


def test_pdf_concurrent_requests_are_isolated(client, parse_pdf):
    def render(i):
        r = client.post("/PDF", content=f"<p>DOC-{i:03d}</p>".encode())
        return i, parse_pdf(r.content).text

    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        for i, text in pool.map(render, range(16)):
            assert f"DOC-{i:03d}" in text
            others = [f"DOC-{j:03d}" for j in range(16) if j != i]
            assert not any(o in text for o in others)


# --- GET /PDFURL ------------------------------------------------------------


def test_pdfurl_missing_param_is_422(client):
    assert client.get("/PDFURL").status_code == 422


def test_pdfurl_empty_param_is_400(client):
    r = client.get("/PDFURL", params={"dataUrl": ""})
    assert r.status_code == 400
    assert r.json() == {"detail": "Missing dataUrl parameter"}


def test_pdfurl_renders_page(client, parse_pdf, fixtures):
    r = client.get("/PDFURL", params={"dataUrl": f"{fixtures['http']}/static.html"})
    assert_inline(r, "document.pdf", "application/pdf")
    pdf = parse_pdf(r.content)
    assert "FIXTURE-STATIC" in pdf.text
    assert_a4(pdf.size())


def test_pdfurl_portrait_by_default(client, parse_pdf, fixtures):
    r = client.get("/PDFURL", params={"dataUrl": f"{fixtures['http']}/static.html"}, headers={"landscape": "false"})
    assert_a4(parse_pdf(r.content).size(), landscape=False)


@pytest.mark.parametrize("value", ["true", "True", "1", "yes", "on"])
def test_pdfurl_landscape_header(client, parse_pdf, fixtures, value):
    r = client.get("/PDFURL", params={"dataUrl": f"{fixtures['http']}/static.html"}, headers={"landscape": value})
    assert_a4(parse_pdf(r.content).size(), landscape=True)


def test_pdfurl_invalid_landscape_is_422(client, fixtures):
    r = client.get("/PDFURL", params={"dataUrl": f"{fixtures['http']}/static.html"}, headers={"landscape": "sideways"})
    assert r.status_code == 422


def test_pdfurl_waits_for_network_idle(client, parse_pdf, fixtures):
    r = client.get("/PDFURL", params={"dataUrl": f"{fixtures['http']}/late.html"})
    assert "LATE-CONTENT-LOADED" in parse_pdf(r.content).text


def test_pdfurl_forwards_authorization_as_bearer(client, parse_pdf, fixtures):
    r = client.get(
        "/PDFURL",
        params={"dataUrl": f"{fixtures['http']}/protected.html"},
        headers={"Authorization": "tok-123"},
    )
    assert "AUTH-OK" in parse_pdf(r.content).text


def test_pdfurl_without_authorization_sends_none(client, parse_pdf, fixtures):
    r = client.get("/PDFURL", params={"dataUrl": f"{fixtures['http']}/protected.html"})
    assert "AUTH-MISSING" in parse_pdf(r.content).text


def test_pdfurl_authorization_does_not_leak_between_requests(client, parse_pdf, fixtures):
    url = f"{fixtures['http']}/protected.html"
    client.get("/PDFURL", params={"dataUrl": url}, headers={"Authorization": "tok-123"})
    r = client.get("/PDFURL", params={"dataUrl": url})
    assert "AUTH-MISSING" in parse_pdf(r.content).text


def test_pdfurl_ignores_https_errors(client, parse_pdf, fixtures):
    r = client.get("/PDFURL", params={"dataUrl": f"{fixtures['https']}/static.html"})
    assert r.status_code == 200, r.text[:500]
    assert "FIXTURE-STATIC" in parse_pdf(r.content).text


def test_pdfurl_unreachable_host_is_500(client):
    r = client.get("/PDFURL", params={"dataUrl": "http://does-not-exist.invalid/"})
    assert r.status_code == 500
    assert "detail" in r.json()


def test_pdfurl_malformed_url_is_500(client):
    r = client.get("/PDFURL", params={"dataUrl": "not a url"})
    assert r.status_code == 500


def test_pdfurl_http_error_page_still_renders(client, parse_pdf, fixtures):
    # Playwright's goto does not fail on HTTP 404; the error page is printed.
    r = client.get("/PDFURL", params={"dataUrl": f"{fixtures['http']}/missing.html"})
    assert r.status_code == 200
    assert "not found" in parse_pdf(r.content).text


# --- GET /PDFToImage --------------------------------------------------------


def test_pdftoimage_missing_param_is_422(client):
    assert client.get("/PDFToImage").status_code == 422


def test_pdftoimage_empty_param_is_400(client):
    r = client.get("/PDFToImage", params={"dataUrl": ""})
    assert r.status_code == 400
    assert r.json() == {"detail": "Missing dataUrl parameter"}


def test_pdftoimage_png(client, parse_png, fixtures):
    r = client.get("/PDFToImage", params={"dataUrl": f"{fixtures['http']}/static.html"})
    assert_inline(r, "screenshot.png", "image/png")
    width, height = parse_png(r.content)
    assert width == 1280  # Playwright's default viewport width
    assert height == 720  # short page: full page == viewport


def test_pdftoimage_is_full_page(client, parse_png, fixtures):
    r = client.get("/PDFToImage", params={"dataUrl": f"{fixtures['http']}/tall.html"})
    width, height = parse_png(r.content)
    assert width == 1280
    assert height == 3012  # 3 x (1000px + 4px border)


def test_pdftoimage_forwards_authorization(client, parse_png, fixtures):
    # Only checks that it succeeds with the header; the PDF test above checks
    # that the header reaches the target.
    r = client.get(
        "/PDFToImage",
        params={"dataUrl": f"{fixtures['http']}/protected.html"},
        headers={"Authorization": "tok-123"},
    )
    assert r.status_code == 200
    parse_png(r.content)


def test_pdftoimage_unreachable_host_is_500(client):
    r = client.get("/PDFToImage", params={"dataUrl": "http://does-not-exist.invalid/"})
    assert r.status_code == 500
