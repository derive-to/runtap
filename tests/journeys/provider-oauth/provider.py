import base64
import hashlib
import hmac
import json
import re
import secrets
import ssl
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit


READ_SCOPE = "work:read"
WRITE_SCOPE = "work:read work:write"
OFFLINE_WRITE_SCOPE = "offline " + WRITE_SCOPE
CODES = {}
REFRESH_TOKENS = {}
CUSTOM_USERS = {}
CUSTOM_SCOPES = {}
CUSTOM_CREDENTIALS = {}
REGISTERED_CUSTOM_CLIENTS = {}
SLACK_CLIENT = re.compile(r"fixture|slack-browser-[a-f0-9]{16}")
SLACK_INSTALLATIONS = {}
SLACK_ACCESS = {}
SLACK_RENEWALS = {}
REQUESTS = {
    "authorization_code": 0, "refresh_token": 0, "redirect_followed": 0,
    "waiting": 0,
    "registration": 0, "client_credentials": 0, "slack_refresh": 0,
}
LOCK = threading.Condition()
RELEASED = 0
MANAGED_HOOKS = {}
MANAGED_ATTEMPTS = {}
MANAGED_DELETES = {}
EVENT_KEYS = []
EVENT_MESSAGES = []


DISCOVERY_DRIFT = None
SHARED_SECRET = "original"

class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, body, status=200, location=None, headers=()):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        if location:
            self.send_header("Location", location)
        for name, value in headers:
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        global DISCOVERY_DRIFT, SHARED_SECRET
        url = urlsplit(self.path)
        with LOCK:
            if url.path in {"/test-retire-shared-secret", "/test-restore-shared-secret"}:
                SHARED_SECRET = "replacement" if url.path == "/test-retire-shared-secret" else "original"
                self.reply({})
                return
            if url.path.startswith("/test-oauth-discovery/"):
                mode = url.path.rsplit("/", 1)[-1]
                assert mode in {"original", "token", "registration"}
                DISCOVERY_DRIFT = None if mode == "original" else mode
                self.reply({})
                return
            if url.path == "/.well-known/oauth-authorization-server/tenant":
                origin = f"https://{self.headers['Host']}"
                self.reply({
                    "issuer": origin + "/tenant",
                    "authorization_endpoint": origin + "/authorize/custom",
                    "token_endpoint": origin + ("/changed-token" if DISCOVERY_DRIFT == "token" else "/token/custom"),
                    "registration_endpoint": origin + ("/changed-registration" if DISCOVERY_DRIFT == "registration" else "/register/custom"),
                    "code_challenge_methods_supported": ["S256"],
                    "authorization_response_iss_parameter_supported": True,
                })
                return
            if url.path == "/weekly":
                attempt = REQUESTS.get("weekly", 0) + 1
                REQUESTS["weekly"] = attempt
                self.reply({"attempt": attempt}, 429 if attempt == 1 else 200)
                return
            if url.path == "/account-health":
                authorization = self.headers.get("Authorization", "")
                known = {"Owner-A", "Owner-B", "Member", "Browser"}
                identity = authorization.removeprefix("Bearer health-")
                if identity not in known:
                    self.reply({}, 401)
                else:
                    self.reply({"name": identity.replace("-", " ")})
                return
            if url.path == "/test-account-health":
                self.reply({"writes": REQUESTS.get("health_writes", 0)})
                return
            if url.path == "/botbrowser-fixture-token/path-token" and self.headers.get("Authorization") is None:
                self.reply({"identity": "path-token fixture"})
                return
            if url.path == "/custom/profile":
                user = CUSTOM_USERS.get(self.headers.get("Authorization"))
                self.reply({"sub": user, "scope": CUSTOM_SCOPES.get(self.headers.get("Authorization"))} if user else {}, 200 if user else 401)
                return
            if self.headers["Host"] == "slack.com" and url.path in {"/api/auth.test", "/api/conversations.list"}:
                scopes = SLACK_ACCESS.get(self.headers.get("Authorization"))
                if not scopes:
                    self.reply({"ok": False}, 401)
                elif url.path == "/api/auth.test":
                    self.reply({"ok": True, "user": "Updates"})
                elif "channels:read" in scopes:
                    self.reply({"ok": True, "channels": [{"id": "C1", "name": "support"}]})
                else:
                    self.reply({"ok": False}, 403)
                return
            if url.path == "/release":
                global RELEASED
                RELEASED += 1
                LOCK.notify_all()
                self.reply({})
                return
            if url.path == "/test-mcp-events":
                self.reply(EVENT_MESSAGES)
                return
            if url.path.startswith("/test-managed-hooks/"):
                identity = url.path.rsplit("/", 1)[-1]
                self.reply({
                    "registered": identity in MANAGED_HOOKS,
                    "attempts": MANAGED_ATTEMPTS.get(identity, 0),
                    "deletes": MANAGED_DELETES.get(identity, 0),
                })
                return
            if url.path == "/workflow-received":
                received = LOCK.wait_for(lambda: REQUESTS.get("/workflow-slow", 0) > 0, timeout=4)
                self.reply({}, 200 if received else 503)
                return
            if url.path == "/requests":
                self.reply(REQUESTS)
                return
            if url.path == "/leak":
                REQUESTS["redirect_followed"] += 1
                self.reply({})
                return
            try:
                slack = url.path == "/oauth/v2/authorize"
                assert slack or url.path == "/authorize/custom"
                query = {key: values[0] for key, values in parse_qs(url.query).items()}
                client = query["client_id"]
                if slack:
                    assert self.headers["Host"] == "slack.com" and SLACK_CLIENT.fullmatch(client)
                else:
                    assert client in {"custom-client", "public-custom", "shared-client"} or client in REGISTERED_CUSTOM_CLIENTS
                assert re.fullmatch(r"https://runtap\.test/api/provider-oauth/custom/callback/[a-f0-9]{64}", query["redirect_uri"])
                if client in REGISTERED_CUSTOM_CLIENTS:
                    assert query["redirect_uri"] == REGISTERED_CUSTOM_CLIENTS[client]
                    assert query["resource"] == f"https://{self.headers['Host']}"
                assert query["response_type"] == "code"
                if slack:
                    assert query["scope"] and "user_scope" not in query
                elif query.get("scenario") in {"implicit", "implicit_named"}:
                    assert "scope" not in query
                else:
                    assert query["scope"] in {READ_SCOPE, WRITE_SCOPE, OFFLINE_WRITE_SCOPE}
                assert query["code_challenge_method"] == "S256"
                assert len(query["code_challenge"]) == 43
                code = secrets.token_urlsafe(27)
                CODES[code] = query
                response = {"state": query["state"], "code": code}
                if not slack:
                    response["iss"] = f"https://{self.headers['Host']}/tenant"
                self.reply(response)
            except (AssertionError, KeyError, ValueError):
                self.reply({"error": "invalid_request"}, 400)

    def managed_hook(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        try:
            if self.path.endswith("/signature"):
                identity = self.path.split("/")[-2]
                key = MANAGED_HOOKS[identity]["secret"].encode()
                self.reply({"signature": hmac.new(key, body, hashlib.sha256).hexdigest()})
                return
            assert self.path == "/test-managed-hooks"
            assert self.headers["Authorization"] == "Bearer managed-fixture-token"
            data = json.loads(body)
            identity = data["subscriptionId"]
            assert self.headers["Idempotency-Key"] == identity
            assert data["callbackUrl"] == f"https://runtap.test/api/webhooks/managed-fixture/{identity}"
            assert data["project"] in {"example", "cleanup-fails"} and len(data["secret"]) == 64
            attempts = MANAGED_ATTEMPTS.get(identity, 0) + 1
            MANAGED_ATTEMPTS[identity] = attempts
            if attempts == 1:
                self.reply({"retry": True}, 503)
                return
            MANAGED_HOOKS[identity] = data
            self.reply({"provider_id": identity}, 201)
        except (ValueError, KeyError, TypeError, AssertionError):
            self.reply({"error": "invalid_webhook_request"}, 400)

    def do_DELETE(self):
        with LOCK:
            identity = self.path.rsplit("/", 1)[-1]
            if (self.path != f"/test-managed-hooks/{identity}"
                    or self.headers.get("Authorization") != "Bearer managed-fixture-token"
                    or self.headers.get("Idempotency-Key") != identity
                    or identity not in MANAGED_HOOKS):
                self.reply({"error": "invalid_webhook_removal"}, 400)
                return
            if MANAGED_HOOKS[identity]["project"] == "cleanup-fails":
                self.reply({"retry": True}, 503)
                return
            del MANAGED_HOOKS[identity]
            MANAGED_DELETES[identity] = MANAGED_DELETES.get(identity, 0) + 1
            self.reply({"removed": True})

    def receive_event(self):
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        if self.path == "/test-mcp-event-keys":
            EVENT_KEYS[:] = [base64.b64decode(key.removeprefix("whsec_"), validate=True)
                             for key in json.loads(raw)["keys"]]
            EVENT_MESSAGES.clear()
            self.reply({})
            return
        try:
            event_id = self.headers["webhook-id"]
            timestamp = self.headers["webhook-timestamp"]
            subscription = self.headers["x-mcp-subscription-id"]
            assert abs(int(timestamp) - int(time.time())) < 60
            supplied = self.headers["webhook-signature"].split()
            plain = f"{event_id}.{timestamp}.".encode() + raw
            valid = [index for index, key in enumerate(EVENT_KEYS)
                     if any(hmac.compare_digest(signature, "v1," + base64.b64encode(
                         hmac.new(key, plain, hashlib.sha256).digest()).decode()) for signature in supplied)]
            assert valid
            assert len(subscription) == 64
            payload = json.loads(raw)
            if payload.get("type") == "verification":
                assert event_id.startswith("msg_verification_")
                EVENT_MESSAGES.append({"kind": "verification", "subscription": subscription, "valid": valid})
                self.reply({"challenge": payload["challenge"]})
                return
            assert payload["eventId"] == event_id
            entry = {"kind": "event", "subscription": subscription, "valid": valid, "body": payload}
            retry = payload["data"].get("note") == "written and delivered" and entry not in EVENT_MESSAGES
            EVENT_MESSAGES.append(entry)
            self.reply({}, 503 if retry else 200)
        except (TypeError, KeyError, ValueError, AssertionError, AttributeError):
            self.reply({"error": "invalid_signature"}, 401)

    def do_POST(self):
        if self.path in {"/changed-token", "/changed-registration"}:
            with LOCK:
                REQUESTS["unreviewed_endpoint"] = REQUESTS.get("unreviewed_endpoint", 0) + 1
            self.reply({"error":"unreviewed_endpoint"}, 400)
            return
        if urlsplit(self.path).path == "/account-health":
            with LOCK:
                REQUESTS["health_writes"] = REQUESTS.get("health_writes", 0) + 1
                self.reply({}, 200)
            return
        with LOCK:
            if self.path in {"/workflow-retry", "/workflow-exhaust", "/workflow-refuse",
                             "/workflow-first", "/workflow-second", "/workflow-laterRefusal"}:
                writes = REQUESTS.setdefault(self.path, [])
                body = self.rfile.read(int(self.headers["Content-Length"])).decode()
                writes.append([self.headers.get("Idempotency-Key"), body])
                if self.path == "/workflow-laterRefusal" and len(writes) > 1:
                    self.reply({}, 412)
                elif self.path in {"/workflow-retry", "/workflow-first"} and len(writes) > 1:
                    self.reply({}, 201)
                else:
                    self.close_connection = True
                return
            if self.path in {"/workflow-lost", "/workflow-ack", "/workflow-slow"}:
                REQUESTS[self.path] = REQUESTS.get(self.path, 0) + 1
                if self.path == "/workflow-ack":
                    self.reply({}, 201)
                else:
                    if self.path == "/workflow-slow":
                        generation = RELEASED
                        LOCK.notify_all()
                        LOCK.wait_for(lambda: RELEASED > generation, timeout=6)
                    self.close_connection = True
                return
            if self.path == "/test-publish":
                assert self.headers["Authorization"] == "Bearer fixture-token"
                generation = RELEASED
                REQUESTS["published"] = REQUESTS.get("published", 0) + 1
                released = LOCK.wait_for(lambda: RELEASED > generation, timeout=6)
                self.reply({}, 201 if released else 503)
                return
            if self.path == "/register/custom":
                try:
                    assert self.headers["Content-Type"] == "application/json"
                    metadata = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                    [redirect] = metadata["redirect_uris"]
                    assert re.fullmatch(r"https://runtap\.test/api/provider-oauth/custom/callback/[a-f0-9]{64}", redirect)
                    assert metadata["grant_types"] == ["authorization_code", "refresh_token"]
                    assert metadata["token_endpoint_auth_method"] == "none"
                    client = "dynamic-" + secrets.token_urlsafe(27)
                    REGISTERED_CUSTOM_CLIENTS[client] = redirect
                    REQUESTS["registration"] += 1
                    self.reply({"client_id": client, **metadata}, 201)
                except (AssertionError, KeyError, ValueError):
                    self.reply({"error": "invalid_client_metadata"}, 400)
                return
            if self.path.startswith("/test-managed-hooks"):
                self.managed_hook()
                return
            if self.path in {"/test-mcp-events", "/test-mcp-event-keys"}:
                self.receive_event()
                return
            if self.path == "/leak":
                REQUESTS["redirect_followed"] += 1
                self.reply({})
                return
            try:
                slack = self.path == "/api/oauth.v2.access"
                assert slack or self.path == "/token/custom"
                content_type = self.headers["Content-Type"]
                body = self.rfile.read(int(self.headers["Content-Length"]))
                if content_type == "application/json":
                    form = json.loads(body)
                else:
                    assert content_type == "application/x-www-form-urlencoded"
                    form = {key: values[0] for key, values in parse_qs(body.decode()).items()}
                authorization = self.headers.get("Authorization", "")
                if slack:
                    assert self.headers["Host"] == "slack.com" and authorization
                    assert form["grant_type"] in {"authorization_code", "refresh_token"}
                    assert content_type == "application/x-www-form-urlencoded"
                if authorization:
                    assert "client_id" not in form and "client_secret" not in form
                    assert authorization.startswith("Basic ")
                    client, secret = base64.b64decode(authorization[6:], validate=True).decode().split(":", 1)
                    if slack:
                        assert SLACK_CLIENT.fullmatch(client) and secret == "fixture"
                    elif client == "shared-client":
                        if secret != SHARED_SECRET:
                            self.reply({"error":"invalid_client"}, 401)
                            return
                    else:
                        assert (client, secret) == ("custom-client", "custom-fixture-secret")
                else:
                    client = form["client_id"]
                    if client == "machine-custom":
                        assert form["client_secret"] == "machine-fixture-secret"
                        assert form["grant_type"] == "client_credentials"
                        assert form["scope"] == READ_SCOPE
                        REQUESTS["client_credentials"] += 1
                        access = f"fixture-access-machine-{secrets.token_urlsafe(18)}"
                        CUSTOM_USERS[f"Bearer {access}"] = "machine-fixture-user"
                        expire = 1 if REQUESTS["client_credentials"] % 2 == 1 else 3600
                        self.reply({"access_token": access, "token_type": "Bearer", "scope": READ_SCOPE, "expires_in": expire})
                        return
                    assert client == "public-custom" or client in REGISTERED_CUSTOM_CLIENTS
                    assert "client_secret" not in form
                    if client in REGISTERED_CUSTOM_CLIENTS:
                        assert form["resource"] == f"https://{self.headers['Host']}"
                grant = form["grant_type"]
                if grant == "authorization_code":
                    auth = CODES.pop(form["code"])
                    assert auth["client_id"] == client
                    assert form["redirect_uri"] == auth["redirect_uri"]
                    challenge = base64.urlsafe_b64encode(hashlib.sha256(form["code_verifier"].encode()).digest()).decode().rstrip("=")
                    assert challenge == auth["code_challenge"]
                    if slack:
                        self.issue_slack(auth)
                        return
                    if auth.get("access_type") == "offline":
                        assert content_type == "application/json"
                        assert self.headers["API-Version"] == "1"
                        assert form["scope"] == auth["scope"].removeprefix("offline ")
                    REQUESTS[grant] += 1
                    scenario = auth.get("scenario", "ok")
                    if scenario == "redirect":
                        self.reply({}, 307, f"https://{self.headers['Host']}/leak")
                        return
                    if scenario == "unavailable":
                        self.reply({"error": "temporarily_unavailable"}, 503)
                        return
                    if scenario == "denied":
                        self.reply({"ok": False, "error": "access_denied"})
                        return
                    if scenario == "pause_exchange":
                        generation = RELEASED
                        REQUESTS["waiting"] += 1
                        resumed = LOCK.wait_for(lambda: RELEASED > generation, timeout=5)
                        REQUESTS["waiting"] -= 1
                        if not resumed:
                            self.reply({"error":"fixture_timeout"}, 503)
                            return
                    self.issue(scenario, "connected", 1, client, auth.get("scope", READ_SCOPE))
                    return
                assert grant == "refresh_token" and "code_verifier" not in form
                assert "redirect_uri" not in form
                if slack:
                    REQUESTS["slack_refresh"] += 1
                    original, scope = SLACK_RENEWALS.pop(form["refresh_token"])
                    assert original == client
                    self.issue_slack({"client_id": client, "scope": scope, "scenario": "renewed"})
                    return
                scenario, access = REFRESH_TOKENS.pop(form["refresh_token"])
                assert CUSTOM_CREDENTIALS.pop(form["refresh_token"]) == client
                if content_type == "application/json":
                    assert form["scope"] == CUSTOM_SCOPES[f"Bearer {access}"]
                REQUESTS[grant] += 1
                if scenario == "pause_refresh":
                    generation = RELEASED
                    REQUESTS["waiting"] += 1
                    assert LOCK.wait_for(lambda: RELEASED > generation, timeout=5)
                    REQUESTS["waiting"] -= 1
                self.issue(scenario, "renewed", 3600, client, CUSTOM_SCOPES[f"Bearer {access}"])
            except (AssertionError, KeyError, ValueError):
                self.reply({"error": "invalid_grant"}, 400)

    def issue_slack(self, auth):
        scenario = auth.get("scenario", "ok")
        team = "T2" if scenario == "different_identity" else "T1"
        installed = SLACK_INSTALLATIONS.setdefault((team, auth["client_id"]), set())
        granted = installed.union(auth["scope"].split(","))
        if scenario == "partial_scope":
            granted.discard("chat:write")
        elif scenario == "excess_scope":
            granted.add("reactions:write")
        elif scenario in {"ok", "rotate", "renewed"}:
            installed.update(granted)
        tokens = {"ok": True, "token_type": "bot", "team": {"id": team, "name": "Acme Labs"},
                  "access_token": "fixture-slack-" + secrets.token_urlsafe(18)}
        if scenario == "renewed":
            del tokens["team"]["name"]
        if scenario != "missing_scope":
            tokens["scope"] = ",".join(sorted(granted))
        if scenario in {"rotate", "renewed"}:
            refresh = secrets.token_urlsafe(27)
            tokens.update(refresh_token=refresh, expires_in=1 if scenario == "rotate" else 3600)
            SLACK_RENEWALS[refresh] = (auth["client_id"], tokens["scope"])
        SLACK_ACCESS["Bearer " + tokens["access_token"]] = granted
        self.reply(tokens)

    def issue(self, scenario, stage, expire, client, scope):
        if scope == OFFLINE_WRITE_SCOPE:
            scope = WRITE_SCOPE
        if scenario == "wrong_scope":
            scope = "wrong:scope"
        if scenario == "excess_scope":
            scope = WRITE_SCOPE
        access = f"fixture-access-custom-{stage}-{secrets.token_urlsafe(18)}"
        tokens = {"access_token": access, "scope": scope, "token_type": "Bearer"}
        if scenario == "wrong_type":
            tokens["token_type"] = "user"
        if scenario in {"missing_scope", "implicit"}:
            del tokens["scope"]
        CUSTOM_USERS[f"Bearer {access}"] = "second-fixture-user" if scenario == "different_identity" else "first-fixture-user"
        CUSTOM_SCOPES[f"Bearer {access}"] = scope
        if scenario == "short_lived":
            tokens["expires_in"] = 1
        elif scenario != "permanent":
            refresh = "fixture-refresh-" + secrets.token_urlsafe(27)
            REFRESH_TOKENS[refresh] = (scenario, access)
            CUSTOM_CREDENTIALS[refresh] = client
            tokens.update(expires_in=20 if client == "shared-client" else expire, refresh_token=refresh)
        self.reply(tokens)


with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(sys.argv[1], sys.argv[2])
    server.socket = context.wrap_socket(server.socket, server_side=True)
    print(server.server_port, flush=True)
    server.serve_forever()
