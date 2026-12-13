#!/usr/bin/env python3
"""Exercise the production Compose services through a locally trusted HTTPS edge."""

import base64
import gzip
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import ssl
import subprocess
import tempfile
import time
from urllib.parse import parse_qs, urlencode, urlsplit

RELEASE = os.environ.get("RUNTAP_TEST_RELEASE")
PREVIOUS = os.environ.get("RUNTAP_TEST_PREVIOUS")
HTTPS_PORT = int(os.environ.get("RUNTAP_TEST_HTTPS_PORT", "443"))
HTTP_PORT = int(os.environ.get("RUNTAP_TEST_HTTP_PORT", "80"))
ORIGIN = "https://localhost" + (f":{HTTPS_PORT}" if HTTPS_PORT != 443 else "")
MCP = "/mcp"
RECORD = {"notes": [{"id": 1, "message": "persistent HTTPS Compose fixture"}]}


def docker(*args, capture=False, **options):
    return subprocess.run(
        ["docker", "--context", "default", *args],
        check=True, text=True, capture_output=capture, **options,
    ).stdout


class Edge:
    def __init__(self, compose, operator):
        self.compose = compose
        self.operator = operator
        self.tls = None
        self.session = None
        self.credential = None

    def request(self, method, path, status, *, data=None, headers=None, form=False, sse=False):
        headers = dict(headers or {})
        if data is not None:
            headers["Content-Type"] = (
                "application/x-www-form-urlencoded" if form else "application/json"
            )
            data = urlencode(data) if form else json.dumps(data)
        conn = http.client.HTTPSConnection("localhost", HTTPS_PORT, context=self.tls, timeout=5)
        try:
            conn.request(method, path, body=data, headers=headers)
            response = conn.getresponse()
            assert response.status == status, (method, path.split("?")[0], response.status, status)
            if sse and response.getheader("Content-Type", "").startswith("text/event-stream"):
                while line := response.readline():
                    if line.startswith(b"data:"):
                        return response.headers, json.loads(line[5:])
                raise AssertionError("MCP event stream returned no response")
            body = response.read()
            if "application/json" in response.getheader("Content-Type", ""):
                body = json.loads(body)
            return response.headers, body
        finally:
            conn.close()

    def ready(self):
        started = time.monotonic()
        while time.monotonic() - started < 10:
            try:
                if self.tls is None:
                    pem = self.compose(
                        "exec", "-T", "edge", "cat", "/data/caddy/pki/authorities/local/root.crt",
                        capture=True,
                    )
                    self.tls = ssl.create_default_context(cadata=pem)
                self.request("GET", "/health", 204)
                return time.monotonic() - started
            except (OSError, AssertionError, subprocess.CalledProcessError):
                time.sleep(0.1)
        raise AssertionError("Trusted HTTPS did not become ready")

    def queue_recovery(self, profile):
        def expect(status, timeout):
            deadline = time.monotonic() + timeout
            while True:
                try:
                    self.request("GET", "/ready", status)
                    return
                except AssertionError:
                    if time.monotonic() >= deadline:
                        raise
                    time.sleep(0.25)

        self.request("GET", "/ready", 204)
        queue = profile / "jobs.sqlite"
        mode = queue.stat().st_mode & 0o777
        try:
            queue.chmod(0)
            expect(503, 40)
            self.request("GET", "/health", 204)
        finally:
            queue.chmod(mode)
        expect(204, 5)
        print("PASS inaccessible queue changes readiness without losing liveness and recovers in place", flush=True)

    def sign_in_and_install(self):
        self.request("GET", "/", 200)
        self.request("GET", "/api/session", 401)
        self.request("POST", MCP, 401, data={"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
        invite = self.operator("invite", capture=True).stdout
        invite = urlsplit(invite.strip())
        assert f"{invite.scheme}://{invite.netloc}" == ORIGIN
        fragment = parse_qs(invite.fragment)
        enrollment = {"subject": fragment["enroll"][0], "key": fragment["invite"][0]}
        self.request(
            "POST", "/api/enroll", 403, data=enrollment, headers={"Origin": "https://example.test"}
        )
        _, account = self.request(
            "POST", "/api/enroll", 201, data=enrollment, headers={"Origin": ORIGIN}
        )
        self.request("POST", "/api/enroll", 401, data=enrollment, headers={"Origin": ORIGIN})
        self.credential = {"subject": enrollment["subject"], "key": account["key"]}
        self.sign_in()
        self.request(
            "POST", "/api/catalog/install", 200, headers=self.session,
            data={"entry": "ledger", "id": "ledger"},
        )

    def check_catalog(self):
        _, catalog = self.request("GET", "/api/catalog?feed=local", 200, headers=self.session)
        entries = {item["id"]: item for item in catalog}
        assert "https://eu.posthog.com" in entries["posthog"]["configuration"]["choices"]
        for entry, tool, origin in [
            ("github", "get_public_repository", None),
            ("posthog", "get_feature_flag", "https://eu.posthog.com"),
        ]:
            _, app = self.request("POST", "/api/catalog/inspect", 200, headers=self.session, data={
                "feed": "local", "entry": entry, "id": entry, "origin": origin,
                "index_digest": entries[entry]["index_digest"],
            })
            assert app["reviewed"] and tool in {t["name"] for t in app["tools"]}
        print("PASS independent GitHub and PostHog catalog entries build from the release image", flush=True)

    def sign_in(self):
        headers, _ = self.request(
            "POST", "/api/sign-in", 204, data=self.credential, headers={"Origin": ORIGIN},
        )
        cookie = headers["Set-Cookie"]
        assert all(flag in cookie for flag in ["__Host-runtap=", "Secure", "HttpOnly", "SameSite=Strict"])
        self.session = {"Origin": ORIGIN, "Cookie": cookie.split(";", 1)[0]}
        _, user = self.request("GET", "/api/session", 200, headers=self.session)
        assert user["role"] == "operator"

    def authorize(self):
        resource = ORIGIN + MCP
        redirect = "http://127.0.0.1:49197/callback"
        _, metadata = self.request("GET", "/.well-known/oauth-protected-resource/mcp", 200)
        assert metadata["resource"] == resource and metadata["authorization_servers"] == [ORIGIN]
        _, client = self.request(
            "POST", "/api/oauth/clients", 201, headers=self.session, data={
                "name": "Compose proof", "redirect_uri": redirect,
                "tools": [{"app": "ledger", "tool": "record"}, {"app": "ledger", "tool": "list"}],
            },
        )
        verifier, state = secrets.token_hex(32), secrets.token_hex(16)
        grant = {
            "client_id": client["client_id"], "redirect_uri": redirect, "resource": resource,
        }
        challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=")
        query = urlencode({
            **grant, "response_type": "code", "state": state,
            "code_challenge_method": "S256", "code_challenge": challenge.decode(),
        })
        _, consent = self.request("GET", "/oauth/authorize?" + query, 200, headers=self.session)
        ticket = re.search(rb'name="request" value="([a-f0-9]{64})"', consent)[1].decode()
        headers, _ = self.request(
            "POST", "/oauth/authorize", 303, headers=self.session,
            data={"request": ticket, "decision": "allow"}, form=True,
        )
        result = urlsplit(headers["Location"])
        parameters = parse_qs(result.query)
        assert result._replace(query="").geturl() == redirect
        assert parameters["state"] == [state] and parameters["iss"] == [ORIGIN]
        _, token = self.request("POST", "/oauth/token", 200, form=True, data={
            **grant, "grant_type": "authorization_code", "code": parameters["code"][0],
            "code_verifier": verifier,
        })
        return token["access_token"]

    def tools(self, token):
        headers = {"Accept": "application/json, text/event-stream", "Authorization": "Bearer " + token}

        def send(method, params, ident, status=200):
            message = {"jsonrpc": "2.0", "method": method, "params": params}
            if ident is not None:
                message["id"] = ident
            response_headers, response = self.request(
                "POST", MCP, status, data=message, headers=headers, sse=True
            )
            if ident is None:
                return None
            assert response["id"] == ident and "error" not in response
            return response_headers, response["result"]

        response_headers, initialized = send("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "compose-proof", "version": "0.1.0"},
        }, 1)
        headers["MCP-Protocol-Version"] = initialized["protocolVersion"]
        session = response_headers.get("Mcp-Session-Id")
        if session:
            headers["Mcp-Session-Id"] = session
        send("notifications/initialized", {}, None, 202)
        _, available = send("tools/list", {}, 2)
        expected = {
            "ledger.list", "ledger.record", "__runtap.inspect",
        }
        expected.update({"__runtap.execute", "__runtap.resume"})
        assert {tool["name"] for tool in available["tools"]} == expected

        def call(name, arguments):
            _, result = send("tools/call", {"name": name, "arguments": arguments}, 3)
            assert not result.get("isError")
            return result["structuredContent"]

        return call


def release_directory(data):
    if RELEASE:
        return Path(RELEASE).resolve()

    source = Path(__file__).resolve().parent
    image = "runtap:compose-proof-" + secrets.token_hex(8)
    docker("build", "-f", source / "Dockerfile", "-t", image, source.parents[1])
    release = shutil.copytree(source, data / "release")
    platform = docker("image", "inspect", "--format", "{{.Os}}/{{.Architecture}}", image, capture=True)
    identity = docker("run", "--rm", "--network=none", image, "--version", capture=True)
    (release / "VERSION").write_text(identity.removeprefix("runtap "))
    (release / "IMAGE").write_text(image)
    (release / "PLATFORM").write_text(platform)
    archive = release / "image.tar.gz"
    with gzip.GzipFile(archive, "wb", compresslevel=1, mtime=0) as output:
        with subprocess.Popen(["docker", "--context", "default", "save", image], stdout=subprocess.PIPE) as proc:
            shutil.copyfileobj(proc.stdout, output)
            if proc.wait():
                raise RuntimeError("Could not save proof image")
    with archive.open("rb") as stream:
        checksum = hashlib.file_digest(stream, "sha256").hexdigest()
    (release / "SHA256SUMS").write_text(f"{checksum}  image.tar.gz\n")
    return release


def prove(data):
    release = release_directory(data)
    baseline = Path(PREVIOUS).resolve() if PREVIOUS else release
    version = (release / "VERSION").read_text().strip()
    initial_version = (baseline / "VERSION").read_text().strip()
    if PREVIOUS and (not RELEASE or initial_version == version):
        raise ValueError("Supply two different releases for the upgrade proof.")
    deployment = data / "instance"
    recovered = data / "recovered"
    backup = data / "backup.tgz"
    stale = data / "pending.tgz"
    previous_backup = data / "previous.tgz"
    apparmor = os.environ.get("RUNTAP_TEST_APPARMOR") == "1"

    def operator(*args, bundle=None, capture=False, check=True, **options):
        return subprocess.run(
            [(bundle or deployment) / "runtap-host", *args], check=check, text=True, capture_output=capture,
            env={**os.environ, **({"RUNTAP_DATA": str(deployment)} if bundle else {}), **options},
        )

    def compose(*args, capture=False):
        digest = hashlib.sha256(os.fsencode(deployment)).hexdigest()[:16]
        control = (deployment / "runtap-host").resolve().parent
        checksum = (control / "SHA256SUMS").read_text().split()[0]
        env = {"PATH": os.environ["PATH"], "HOME": os.environ["HOME"],
               "RUNTAP_DATA": str(deployment), "RUNTAP_IMAGE": "runtap:" + checksum}
        return docker(
            "compose", "-p", f"runtap-{digest}",
            "-f", str(control / "compose.yaml"), "--env-file", str(deployment / "runtap.env"),
            *args, capture=capture, env=env,
        )

    started = time.monotonic()
    edge = Edge(compose, operator)
    try:
        with tempfile.TemporaryDirectory(dir=data) as extraction:
            extracted = shutil.copytree(baseline, Path(extraction) / "Runtap")
            operator("install", ORIGIN, bundle=extracted, RUNTAP_HTTP_PORT=str(HTTP_PORT))
        installed = operator("status", capture=True).stdout
        assert "Installed " + initial_version in installed
        if RELEASE:
            assert "Running " + initial_version in installed
        print("PASS stable operator commands and installed version after deleting the extraction", flush=True)
        old_id = compose("ps", "--all", "-q", "runtap", capture=True).strip()
        inspect = json.loads(docker("inspect", old_id, capture=True))[0]
        if apparmor:
            policy = hashlib.sha256((baseline / "runner/apparmor").read_bytes()).hexdigest()
            profile = "runtap-container-" + policy[:16]
            assert inspect["AppArmorProfile"] == profile, {
                "container_profile": inspect["AppArmorProfile"],
                "engine_security": docker("info", "--format", "{{json .SecurityOptions}}", capture=True).strip(),
            }
        print(f"Trusted HTTPS responded in {edge.ready():.3f}s after Compose start", flush=True)
        if apparmor:
            label = compose("exec", "-T", "runtap", "cat", "/proc/1/attr/current", capture=True).strip()
            assert label == f"{profile} (enforce)", label
        host = inspect["HostConfig"]
        assert host["ReadonlyRootfs"] and not host["Privileged"] and host["CapDrop"] == ["ALL"]
        assert not host["PortBindings"] and host["PidsLimit"] == 128
        assert {mount["Destination"] for mount in inspect["Mounts"]} == {
            "/profile", "/run/runtap/vault.key",
        }
        assert any("pivot_root" in setting for setting in host["SecurityOpt"])
        edge_id = compose("ps", "-q", "edge", capture=True).strip()
        edge_host = json.loads(docker("inspect", edge_id, capture=True))[0]["HostConfig"]
        assert set(edge_host["PortBindings"]) == {"80/tcp", f"{HTTPS_PORT}/tcp"}
        assert all(
            binding["HostIp"] == "127.0.0.1"
            for bindings in edge_host["PortBindings"].values() for binding in bindings
        )
        edge.sign_in_and_install()
        if RELEASE:
            edge.check_catalog()
        print(f"Started, enrolled and installed Ledger in {time.monotonic() - started:.3f}s", flush=True)
        token = edge.authorize()
        tool = edge.tools(token)
        message = RECORD["notes"][0]["message"]
        assert tool("ledger.record", {"message": message}) == {"saved": message, "id": 1}
        assert tool("ledger.list", {}) == RECORD
        print(f"Completed the first Ledger MCP task in {time.monotonic() - started:.3f}s", flush=True)
        if PREVIOUS:
            operator("backup", str(previous_backup))
            edge.ready()
        marker = deployment / "profile/instance-mode"
        original = marker.read_bytes()
        try:
            marker.write_bytes(b"unknown")
            refusal = operator("upgrade", bundle=release, capture=True, check=False)
            assert refusal.returncode != 0 and "profile format" in refusal.stderr, refusal
            assert not (deployment / "upgrade").is_symlink()
            assert compose("ps", "-q", "runtap", capture=True).strip() == old_id
            assert tool("ledger.list", {}) == RECORD
        finally:
            marker.write_bytes(original)
        print("PASS incompatible upgrade refused before stopping the live instance", flush=True)

        def refuse_empty_profile(action, *, bundle=None):
            path = deployment / "profile"
            saved = path.rename(deployment / "saved-profile")
            try:
                path.mkdir(mode=0o700)
                os.chown(path, saved.stat().st_uid, saved.stat().st_gid)
                refusal = operator(action, bundle=bundle, capture=True, check=False)
                assert refusal.returncode != 0 and "No initialized Runtap profile" in refusal.stderr, refusal
                assert not (deployment / "upgrade").is_symlink() and not list(path.iterdir())
            finally:
                path.rmdir()
                saved.rename(path)

        refuse_empty_profile("upgrade", bundle=release)
        assert compose("ps", "-q", "runtap", capture=True).strip() == old_id
        assert tool("ledger.list", {}) == RECORD
        print("PASS empty profile refused without reinitializing or replacing the daemon", flush=True)
        operator("upgrade", bundle=release)
        initial_id = old_id
        old_id = compose("ps", "-q", "runtap", capture=True).strip()
        assert old_id != initial_id
        image = json.loads(docker("inspect", old_id, capture=True))[0]["Image"]
        assert (image != inspect["Image"]) == bool(PREVIOUS)
        if RELEASE:
            assert "Running " + version in operator("status", capture=True).stdout
            if PREVIOUS:
                edge.check_catalog()
        assert edge.tools(token)("ledger.list", {}) == RECORD
        print(f"PASS scoped MCP grant and Ledger row after {initial_version} to {version}", flush=True)
        def start_time():
            return docker("inspect", "--format", "{{.State.StartedAt}}", old_id, capture=True)

        started_at = start_time()
        assert not (deployment / "installing").exists()
        operator("start")
        assert compose("ps", "-q", "runtap", capture=True).strip() == old_id
        assert start_time() == started_at
        print("PASS start verified a healthy deployment without restarting it", flush=True)
        settings = deployment / "runtap.env"

        def refuse_wrong_origin(action):
            original_settings = settings.read_text()
            try:
                settings.write_text(original_settings.replace(ORIGIN, "https://other.example"))
                refusal = operator(action, capture=True, check=False)
                assert refusal.returncode != 0 and "different instance mode or HTTPS origin" in refusal.stderr, refusal
                assert compose("ps", "-q", "runtap", capture=True).strip() == old_id
            finally:
                settings.write_text(original_settings)

        refuse_wrong_origin("start")
        installing = deployment / "installing"
        installing.touch(mode=0o600)
        refuse_wrong_origin("start")
        refuse_empty_profile("start")
        assert installing.exists() and start_time() == started_at
        operator("start")
        assert not installing.exists() and start_time() == started_at
        print("PASS retrying an interrupted install checks the running instance before reconfiguration", flush=True)
        key = deployment / "vault.key"
        original_key = key.read_bytes()
        try:
            key.write_text(secrets.token_hex(32))
            refusal = operator("backup", str(backup), capture=True, check=False)
            assert refusal.returncode != 0 and "original key" in refusal.stderr, refusal
            assert not backup.exists()
            assert compose("ps", "-q", "runtap", capture=True).strip() == old_id
            assert edge.tools(token)("ledger.list", {}) == RECORD
        finally:
            key.write_bytes(original_key)
        print("PASS wrong origin and vault key refused before live reconfiguration or backup", flush=True)
        pending = deployment / "upgrade"
        with subprocess.Popen(
            [release / "runtap-host", "upgrade"], start_new_session=True,
            env={**os.environ, "RUNTAP_DATA": str(deployment)},
        ) as process:
            limit = time.monotonic() + 60
            while not pending.is_symlink() and process.poll() is None and time.monotonic() < limit:
                time.sleep(0.01)
            os.killpg(process.pid, signal.SIGTERM)
            assert process.wait(timeout=10) != 0
        assert pending.is_symlink()
        assert "Upgrade interrupted" in operator("status", capture=True).stdout
        wrong = data / "different-build"
        wrong.mkdir()
        shutil.copy2(release / "runtap-host", wrong)
        (wrong / "SHA256SUMS").write_text("0" * 64 + "  image.tar.gz\n")
        target = pending.readlink()
        refusal = operator("upgrade", bundle=wrong, capture=True, check=False)
        assert refusal.returncode != 0 and "same release" in refusal.stderr
        assert pending.readlink() == target
        refusal = operator("backup", str(backup), capture=True, check=False)
        assert refusal.returncode != 0 and "Upgrade interrupted" in refusal.stderr
        assert not backup.exists()
        refuse_wrong_origin("upgrade")
        assert pending.readlink() == target
        settings.write_text(settings.read_text().replace(ORIGIN, f'"{ORIGIN}"') + "RUNTAP_NO_UPDATE_CHECK=1")
        due = int(time.time() * 1000) + 75000
        _, scheduled = edge.request("POST", "/api/apps/ledger/jobs", 201, headers=edge.session, data={
            "tool": "record", "input": {"message": "job survived Compose recreation"},
            "due_at": due, "run_as": "app",
        })
        assert scheduled["state"] == "pending"
        operator("upgrade")
        assert not pending.is_symlink()
        status = operator("status", capture=True).stdout
        assert status.startswith("Installed " + version)
        assert not re.search(r"runtap:[a-f0-9]{64}", status)
        print("PASS real interrupted upgrade, refused different image and backup, resumed without extraction", flush=True)
        assert "RUNTAP_NO_UPDATE_CHECK=1" in (deployment / "runtap.env").read_text().splitlines()
        print(f"Trusted HTTPS recovered in {edge.ready():.3f}s after container recreate", flush=True)
        new_id = compose("ps", "-q", "runtap", capture=True).strip()
        assert old_id != new_id
        assert json.loads(docker("inspect", new_id, capture=True))[0]["Image"] == image
        edge.request("GET", "/api/session", 200, headers=edge.session)
        tool = edge.tools(token)
        expected = {"notes": [
            {"id": 2, "message": "job survived Compose recreation"},
            *RECORD["notes"],
        ]}
        _, jobs = edge.request("GET", "/api/apps/ledger/jobs", 200, headers=edge.session)
        assert next(job["state"] for job in jobs if job["id"] == scheduled["id"]) == "pending"
        operator("backup", str(stale))
        edge.ready()
        tool = edge.tools(token)
        edge.queue_recovery(deployment / "profile")
        expires = time.monotonic() + max(0, due / 1000 - time.time()) + 16
        while time.monotonic() < expires:
            _, jobs = edge.request("GET", "/api/apps/ledger/jobs", 200, headers=edge.session)
            state = next(job["state"] for job in jobs if job["id"] == scheduled["id"])
            if state == "completed":
                break
            assert state in ("pending", "claimed", "dispatched"), state
            time.sleep(0.25)
        else:
            raise AssertionError("Scheduled job did not finish")
        assert tool("ledger.list", {}) == expected
        program = tool("__runtap.execute", {
            "tools": ["ledger.list"], "code": "return (await tools.ledger.list()).notes;",
        })
        deadline = time.monotonic() + 10
        while program["status"] == "running" and time.monotonic() < deadline:
            time.sleep(0.1)
            program = tool("__runtap.resume", {"id": program["program_id"]})
        assert program["status"] == "completed", program
        assert program["result"] == expected["notes"]
        assert program["calls"] == [{"tool": "ledger.list", "status": "succeeded"}]
        print("PASS bounded agent code executes a scoped MCP tool through the production Linux runner", flush=True)
        print("PASS hosted login, OAuth MCP, enforced isolation, one durable scheduled run, and persisted session, grant and rows")

        began = time.monotonic()
        operator("backup", str(backup))
        assert backup.stat().st_mode & 0o777 == 0o600
        edge.ready()
        print(f"Backup to healthy HTTPS in {time.monotonic()-began:.3f}s for {backup.stat().st_size} bytes", flush=True)
        assert edge.tools(token)("ledger.list", {}) == expected
        operator("stop")
        migration = data / "migration.tgz"
        operator("backup", str(migration))
        assert not compose("ps", "-aq", capture=True).strip()
        print("PASS backup after stop leaves the migration source offline", flush=True)

        deployment = data / "stale"
        operator("restore", str(stale), bundle=release)
        operator("start")
        edge.ready()
        edge.request("GET", "/ready", 503)
        original_session = edge.session
        edge.sign_in()
        _, user = edge.request("GET", "/api/session", 200, headers=edge.session)
        assert user["restoring"] is True
        edge.request("POST", MCP, 503, data={})
        edge.request("POST", "/api/apps/ledger/tools/record", 503, headers=edge.session, data={})
        edge.request("POST", "/webhooks/example", 503, data={})
        edge.request("GET", "/api/webhooks/ledger/example", 503)
        edge.request("POST", "/api/webhooks/ledger/example", 503, data={})
        refusal = operator("upgrade", bundle=release, capture=True, check=False)
        assert refusal.returncode != 0 and "resume-restored" in refusal.stderr, refusal
        operator("stop")
        operator("start")
        edge.ready()
        edge.request("GET", "/ready", 503)
        assert "resume-restored" in operator("status", capture=True).stdout
        path = "/api/apps/ledger/jobs/" + scheduled["id"]
        _, result = edge.request("GET", path, 200, headers=edge.session)
        assert result["job"]["state"] == "pending"
        edge.request("DELETE", path, 401, headers={"Origin": ORIGIN})
        edge.request("DELETE", path, 204, headers=edge.session)
        operator("resume-restored")
        edge.ready()
        edge.request("GET", "/ready", 204)
        _, result = edge.request("GET", path, 200, headers=edge.session)
        assert result["job"]["state"] == "cancelled"
        assert edge.tools(token)("ledger.list", {}) == RECORD
        print("PASS stale restored work stays pending across restart until cancelled before resume", flush=True)
        operator("stop")
        edge.session = original_session

        deployment = recovered
        assert not deployment.exists()
        refusal = operator("restore", str(backup), bundle=wrong, capture=True, check=False)
        assert refusal.returncode != 0 and "release matching" in refusal.stderr
        assert not deployment.exists()
        damaged = data / "damaged"
        damaged.mkdir(mode=0o700)
        subprocess.run(["tar", "-xzf", backup, "-C", damaged], check=True)
        broken = data / "damaged.tgz"
        for name, message in [("jobs.sqlite", "profile format"), ("apps/ledger.sqlite3", "app database")]:
            missing = damaged / "profile" / name
            saved = missing.rename(data / "excluded")
            subprocess.run(["tar", "-czf", broken, "-C", damaged, "."], check=True)
            saved.rename(missing)
            refusal = operator("restore", str(broken), bundle=release, capture=True, check=False)
            assert refusal.returncode != 0 and message in refusal.stderr, refusal
            assert not deployment.exists()
        print("PASS missing queue or app refused before publishing a restored directory", flush=True)
        operator("restore", str(backup), bundle=release)
        status = operator("status", capture=True).stdout
        assert f"Run {deployment}/runtap-host start." in status
        refusal = operator("restore", str(backup), bundle=release, capture=True, check=False)
        assert refusal.returncode != 0 and "Data directory already exists" in refusal.stderr
        refuse_empty_profile("start")
        refuse_empty_profile("resume-restored")
        assert not compose("ps", "-aq", "runtap", capture=True).strip()
        print("PASS start refused an empty restored profile before creating a container", flush=True)
        operator("start")
        print(f"Trusted HTTPS recovered in {edge.ready():.3f}s on the restored data directory", flush=True)
        assert compose("ps", "-q", "runtap", capture=True).strip() != new_id
        _, user = edge.request("GET", "/api/session", 200, headers=edge.session)
        assert user["role"] == "operator"
        assert user["restoring"] is True
        operator("resume-restored")
        edge.ready()
        edge.request("GET", "/ready", 204)
        assert edge.tools(token)("ledger.list", {}) == expected
        _, jobs = edge.request("GET", "/api/apps/ledger/jobs", 200, headers=edge.session)
        assert next(job["state"] for job in jobs if job["id"] == scheduled["id"]) == "completed"
        edge.sign_in()
        print("PASS private backup resumes service and restores TLS trust, vault, operator sign-in and session, OAuth grant, app rows and job history to a new directory", flush=True)
        operator("stop")
        deployment = data / "migrated"
        operator("restore", str(migration), bundle=release)
        operator("resume-restored")
        edge.ready()
        assert edge.tools(token)("ledger.list", {}) == expected
        print("PASS explicit cutover from a stopped source keeps the completed job and records", flush=True)
        if PREVIOUS:
            operator("stop")
            deployment = data / "rollback"
            operator("restore", str(previous_backup), bundle=baseline)
            operator("start")
            if "resume-restored" in operator("status", capture=True).stdout:
                operator("resume-restored")
            edge.ready()
            assert "Running " + initial_version in operator("status", capture=True).stdout
            assert edge.tools(token)("ledger.list", {}) == RECORD
            print("PASS rollback to the previous image and backup with the original grant and exact rows", flush=True)
    except Exception:
        if (deployment / "runtap-host").is_file():
            compose("logs", "--tail", "20")
        raise
    finally:
        if deployment.exists():
            operator("stop")


if __name__ == "__main__":
    if os.geteuid() != 0:
        raise SystemExit("Run this proof as root on the native Linux Docker host.")
    with tempfile.TemporaryDirectory(prefix="runtap-compose-") as directory:
        prove(Path(directory).resolve())
