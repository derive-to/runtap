import base64
import hashlib
import http.client
import json
from pathlib import Path
import secrets
import ssl
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlencode, urlsplit


CERT, KEY, BACKEND = sys.argv[1:4]
CODES = {}
LOCK = threading.Lock()
SCENARIO = "success"
CLIENT_ID = "fixture-company"
CLIENT_SECRET = "fixture-secret"
MODULUS = subprocess.check_output(["openssl", "rsa", "-in", KEY, "-noout", "-modulus"], text=True)


def b64url(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def jwt(claims, scenario):
    algorithm = "HS256" if scenario == "bad-algorithm" else "RS256"
    header = {"typ": "JWT", "alg": algorithm, "kid": "wrong" if scenario == "unknown-key" else "fixture-key"}
    data = ".".join(b64url(json.dumps(value).encode()) for value in [header, claims]).encode()
    signature = subprocess.check_output(["openssl", "dgst", "-sha256", "-sign", KEY], input=data)
    if scenario == "bad-signature":
        signature = bytes([signature[0] ^ 1]) + signature[1:]
    return data.decode() + "." + b64url(signature)


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, body, status=200, location=None):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        if location:
            self.send_header("Location", location)
        self.end_headers()
        self.wfile.write(data)

    def proxy(self):
        port = int(Path(BACKEND).read_text())
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        conn.request(self.command, self.path, body, dict(self.headers))
        result = conn.getresponse()
        data = result.read()
        self.send_response(result.status)
        for name, value in result.getheaders():
            if name.lower() not in {"content-length", "transfer-encoding", "connection"}:
                self.send_header(name, value)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
        conn.close()

    def do_GET(self):
        global SCENARIO
        if self.headers["Host"].startswith("runtap.test:"):
            self.proxy()
            return
        url = urlsplit(self.path)
        origin = f"https://{self.headers['Host']}"
        issuer = f"{origin}/company"
        with LOCK:
            if url.path == "/fixture/scenario":
                SCENARIO = parse_qs(url.query)["mode"][0]
                self.reply({})
            elif url.path == "/company/.well-known/openid-configuration":
                self.reply({
                    "issuer": issuer if SCENARIO != "bad-discovery" else f"{origin}/different",
                    "authorization_endpoint": f"{origin}/authorize",
                    "token_endpoint": f"{origin}/token",
                    "jwks_uri": f"{origin}/jwks",
                    "response_types_supported": ["code"],
                    "id_token_signing_alg_values_supported": ["RS256"],
                    "code_challenge_methods_supported": ["S256"],
                    "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
                })
            elif url.path == "/client.json/redirect":
                self.reply({}, 302, origin + "/client.json")
            elif url.path.startswith("/client.json"):
                self.reply({
                    "client_id": origin + ("/other" if url.path.endswith("/mismatch") else url.path),
                    "client_name": "Team assistant",
                    "redirect_uris": [f"https://runtap.test:{self.server.server_port}/apps"],
                    "token_endpoint_auth_method": "private_key_jwt",
                    "token_endpoint_auth_methods_supported": ["private_key_jwt"] if url.path.endswith("/confidential") else ["none", "private_key_jwt"],
                    "grant_types": ["authorization_code", "refresh_token", "urn:ietf:params:oauth:grant-type:jwt-bearer"],
                })
            elif url.path == "/jwks":
                self.reply({"keys": [{
                    "kty": "RSA", "n": b64url(bytes.fromhex(MODULUS.strip().split("=", 1)[1])),
                    "e": "AQAB", "kid": "fixture-key", "use": "sig", "alg": "RS256", "key_ops": ["verify"],
                }]})
            elif url.path == "/authorize":
                query = {key: values[0] for key, values in parse_qs(url.query).items()}
                valid = (
                    query.get("client_id") == CLIENT_ID
                    and query.get("scope") == "openid email"
                    and query.get("response_type") == "code"
                    and query.get("code_challenge_method") == "S256"
                    and len(query.get("code_challenge", "")) == 43
                    and len(query.get("nonce", "")) == 64
                    and query.get("redirect_uri") == f"https://runtap.test:{self.server.server_port}/api/sso/callback"
                )
                if not valid:
                    self.reply({"error": "invalid_request"}, 400)
                    return
                code = secrets.token_urlsafe(27)
                CODES[code] = (query, SCENARIO)
                callback = {"state": query["state"], "code": code, "iss": issuer}
                self.reply({}, 302, f"{query['redirect_uri']}?{urlencode(callback)}")
            else:
                self.reply({"error": "not_found"}, 404)

    do_DELETE = proxy

    def do_POST(self):
        if self.headers["Host"].startswith("runtap.test:"):
            self.proxy()
            return
        if self.path != "/token":
            self.reply({"error": "not_found"}, 404)
            return
        form = {key: values[0] for key, values in parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode()).items()}
        with LOCK:
            grant = CODES.pop(form.get("code"), None)
        if grant is None or form.get("grant_type") != "authorization_code":
            self.reply({"error": "invalid_grant"}, 400)
            return
        expected_auth = base64.b64encode(f"{CLIENT_ID}:{CLIENT_SECRET}".encode()).decode()
        if grant[1] == "registered-post":
            authenticated = form.get("client_id") == CLIENT_ID and form.get("client_secret") == CLIENT_SECRET and "Authorization" not in self.headers
        else:
            authenticated = self.headers.get("Authorization") == f"Basic {expected_auth}" and "client_secret" not in form
        if not authenticated:
            self.reply({"error": "invalid_client"}, 401)
            return
        query, scenario = grant
        challenge = b64url(hashlib.sha256(form.get("code_verifier", "").encode()).digest())
        if query["code_challenge"] != challenge or query["redirect_uri"] != form.get("redirect_uri"):
            self.reply({"error": "invalid_grant"}, 400)
            return
        now = int(time.time())
        claims = {
            "iss": f"https://{self.headers['Host']}/company",
            "sub": "browser-employee" if scenario == "browser" else "fixture-employee",
            "aud": CLIENT_ID, "nonce": query["nonce"], "iat": now, "exp": now + 120,
            "email": "employee@example.test", "email_verified": True,
        }
        if scenario == "wrong-issuer":
            claims["iss"] += "/evil"
        if scenario == "issuer-array":
            claims["iss"] = [claims["iss"], f"{claims['iss']}/untrusted"]
        if scenario == "wrong-audience":
            claims["aud"] = "different-client"
        if scenario == "extra-audience":
            claims["aud"] = [CLIENT_ID, "different-client"]
        if scenario == "wrong-nonce":
            claims["nonce"] = "wrong"
        if scenario == "unverified":
            claims["email_verified"] = False
        if scenario == "subdomain":
            claims["email"] = "employee@sub.example.test"
        if scenario == "suffix":
            claims["email"] = "employee@not-example.test"
        if scenario == "expired":
            claims["exp"] = now - 60
        if scenario == "new-email":
            claims["email"] = "renamed@example.test"
        self.reply({"id_token": jwt(claims, scenario), "access_token": "unused-fixture-token", "token_type": "Bearer"})


with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(CERT, KEY)
    server.socket = context.wrap_socket(server.socket, server_side=True)
    print(server.server_port, flush=True)
    server.serve_forever()
