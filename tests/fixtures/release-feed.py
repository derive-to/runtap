from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import ssl
import subprocess
import sys
import time

root = Path(sys.argv[1])


def openssl(*args):
    subprocess.run(["openssl", *args], cwd=root, check=True, stdout=subprocess.DEVNULL,
                   stderr=subprocess.DEVNULL)


openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        "-subj", "/CN=Runtap release fixture CA", "-keyout", "ca.key", "-out", "ca.pem")
openssl("req", "-new", "-newkey", "rsa:2048", "-nodes",
        "-subj", "/CN=releases.runtap.test", "-keyout", "leaf.key", "-out", "leaf.csr")
(root / "leaf.ext").write_text("subjectAltName=DNS:releases.runtap.test\nextendedKeyUsage=serverAuth\n")
openssl("x509", "-req", "-in", "leaf.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
        "-CAcreateserial", "-extfile", "leaf.ext", "-days", "1", "-out", "leaf.pem")


class ReleaseFeed(BaseHTTPRequestHandler):
    def do_GET(self):
        credential = any(self.headers.get(name) for name in ("Authorization", "Cookie", "X-Runtap-Id"))
        with (root / "requests.log").open("a") as calls:
            user_agent = self.headers.get("User-Agent")
            calls.write(f"{self.path} {'credential' if credential else 'anonymous'} {user_agent}\n")
        response = json.loads((root / "response.json").read_text())
        time.sleep(response.get("delay_seconds", 0))
        data = json.dumps(response["body"]).encode() + b" " * response.get("padding_bytes", 0)
        self.send_response(response["status"])
        if response["status"] == 302:
            self.send_header("Location", "/redirect-target")
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        try:
            self.wfile.write(data)
        except OSError:
            pass

    def log_message(self, *_):
        pass


server = ThreadingHTTPServer(("127.0.0.1", 0), ReleaseFeed)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(root / "leaf.pem", root / "leaf.key")
server.socket = context.wrap_socket(server.socket, server_side=True)
print(f"127.0.0.1:{server.server_port}", flush=True)
server.serve_forever()
