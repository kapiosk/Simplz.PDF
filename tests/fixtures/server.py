"""Fixture web server the contract tests and benchmarks point the service at.

Serves the same pages over HTTP (8080) and HTTPS with a throwaway self-signed
certificate (8443), so /PDFURL and /PDFToImage can be exercised without the
internet and the "ignore HTTPS errors" behaviour can be checked.
"""

import datetime
import ipaddress
import json
import os
import ssl
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import NameOID

EXPECTED_TOKEN = "tok-123"

STATIC = """<!doctype html>
<html><head><meta charset="utf-8"><title>static</title></head>
<body><h1>FIXTURE-STATIC</h1><p>Plain page served by the fixture server.</p></body></html>"""

# Text only appears after a fetch that takes LATE_DELAY seconds, so it is in the
# output only if the service waited for the network to go idle.
LATE = """<!doctype html>
<html><head><meta charset="utf-8"></head>
<body><h1>before</h1><div id="slot"></div>
<script>
fetch('/api/late').then(r => r.text()).then(t => {
  document.getElementById('slot').textContent = t;
});
</script></body></html>"""
LATE_DELAY = 0.4

# Fetches /api/protected with the bearer header the page itself was loaded
# with: the service's extra HTTP headers apply to every request of the page.
PROTECTED = """<!doctype html>
<html><head><meta charset="utf-8"></head>
<body><h1>protected</h1><div id="slot"></div>
<script>
fetch('/api/protected').then(r => r.text()).then(t => {
  document.getElementById('slot').textContent = t;
});
</script></body></html>"""

TALL = """<!doctype html>
<html><head><meta charset="utf-8"><style>
html,body{margin:0}
.block{height:1000px;border-bottom:4px solid #000}
.a{background:#f55}.b{background:#5f5}.c{background:#55f}
</style></head>
<body><div class="block a">ONE</div><div class="block b">TWO</div><div class="block c">THREE</div></body></html>"""

# A realistic invoice-like document, used by the benchmarks for /PDFURL.
INVOICE_ROWS = "".join(
    f"<tr><td>{i}</td><td>Item number {i}</td><td>{i % 7 + 1}</td><td>{(i * 13.37):.2f}</td></tr>"
    for i in range(1, 121)
)
INVOICE = f"""<!doctype html>
<html><head><meta charset="utf-8"><style>
body{{font-family:sans-serif;margin:24px}} table{{width:100%;border-collapse:collapse}}
td,th{{border:1px solid #999;padding:4px}} th{{background:#eee}}
</style></head>
<body><h1>INVOICE-FIXTURE</h1>
<table><tr><th>#</th><th>Description</th><th>Qty</th><th>Price</th></tr>{INVOICE_ROWS}</table>
</body></html>"""

PAGES = {
    "/static.html": STATIC,
    "/late.html": LATE,
    "/protected.html": PROTECTED,
    "/tall.html": TALL,
    "/invoice.html": INVOICE,
}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):  # keep benchmark output quiet
        pass

    def _send(self, status, body, content_type="text/html; charset=utf-8"):
        data = body.encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        path = self.path.split("?", 1)[0]
        if path in PAGES:
            return self._send(200, PAGES[path])
        if path == "/api/late":
            time.sleep(LATE_DELAY)
            return self._send(200, "LATE-CONTENT-LOADED", "text/plain")
        if path == "/api/protected":
            if self.headers.get("Authorization") == f"Bearer {EXPECTED_TOKEN}":
                return self._send(200, "AUTH-OK", "text/plain")
            return self._send(401, "AUTH-MISSING", "text/plain")
        if path == "/api/echo-headers":
            return self._send(200, json.dumps(dict(self.headers)), "application/json")
        if path == "/health":
            return self._send(200, "ok", "text/plain")
        return self._send(404, "not found", "text/plain")


def self_signed_context():
    key = ec.generate_private_key(ec.SECP256R1())
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "fixtures")])
    now = datetime.datetime.now(datetime.timezone.utc)
    cert = (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - datetime.timedelta(days=1))
        .not_valid_after(now + datetime.timedelta(days=30))
        .add_extension(
            x509.SubjectAlternativeName(
                [x509.DNSName("fixtures"), x509.IPAddress(ipaddress.ip_address("127.0.0.1"))]
            ),
            critical=False,
        )
        .sign(key, hashes.SHA256())
    )
    tmp = tempfile.mkdtemp()
    cert_path, key_path = os.path.join(tmp, "cert.pem"), os.path.join(tmp, "key.pem")
    with open(cert_path, "wb") as f:
        f.write(cert.public_bytes(serialization.Encoding.PEM))
    with open(key_path, "wb") as f:
        f.write(
            key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            )
        )
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert_path, key_path)
    return ctx


def main():
    http = ThreadingHTTPServer(("0.0.0.0", 8080), Handler)
    https = ThreadingHTTPServer(("0.0.0.0", 8443), Handler)
    https.socket = self_signed_context().wrap_socket(https.socket, server_side=True)
    threading.Thread(target=https.serve_forever, daemon=True).start()
    print("fixtures listening on :8080 (http) and :8443 (https)", flush=True)
    http.serve_forever()


if __name__ == "__main__":
    main()
