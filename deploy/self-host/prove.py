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
import ssl
import subprocess
import tempfile
import time
from urllib.parse import parse_qs, urlencode, urlsplit

RELEASE = os.environ.get("RUNTAP_TEST_RELEASE")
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
        if "RUNTAP_TEST_SKIP_BUILD" in os.environ or "RUNTAP_TEST_IMAGE" in os.environ:
            raise ValueError("Use the release alone, without image overrides.")
        return Path(RELEASE).resolve()

    source = Path(__file__).resolve().parent
    image = os.environ.get("RUNTAP_TEST_IMAGE", "runtap:compose-proof")
    if os.environ.get("RUNTAP_TEST_SKIP_BUILD") != "1":
        docker("build", "-f", source / "Dockerfile", "-t", image, source.parents[1])
    release = shutil.copytree(source, data / "release")
    platform = docker("image", "inspect", "--format", "{{.Os}}/{{.Architecture}}", image, capture=True)
    (release / "IMAGE").write_text(image)
    (release / "PLATFORM").write_text(platform)
    archive = release / "image.tar.gz"
    with gzip.open(archive, "wb", compresslevel=1) as output:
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
    deployment = data / "instance"
    recovered = data / "recovered"
    backup = data / "backup.tgz"
    apparmor = os.environ.get("RUNTAP_TEST_APPARMOR") == "1"

    def operator(*args, capture=False, check=True, **options):
        return subprocess.run(
            [release / "runtap-host", *args], check=check, text=True, capture_output=capture,
            env={**os.environ, "RUNTAP_DATA": str(deployment), **options},
        )

    def compose(*args, capture=False):
        digest = hashlib.sha256(os.fsencode(deployment)).hexdigest()[:16]
        env = {"PATH": os.environ["PATH"], "HOME": os.environ["HOME"], "RUNTAP_DATA": str(deployment)}
        return docker(
            "compose", "-p", f"runtap-{digest}",
            "-f", str(release / "compose.yaml"), "--env-file", str(deployment / "runtap.env"),
            *args, capture=capture, env=env,
        )

    started = time.monotonic()
    edge = Edge(compose, operator)
    try:
        operator("install", ORIGIN, RUNTAP_HTTP_PORT=str(HTTP_PORT))
        old_id = compose("ps", "--all", "-q", "runtap", capture=True).strip()
        inspect = json.loads(docker("inspect", old_id, capture=True))[0]
        if apparmor:
            policy = hashlib.sha256((release / "runner/apparmor").read_bytes()).hexdigest()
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
        operator("upgrade")
        initial_id = old_id
        old_id = compose("ps", "-q", "runtap", capture=True).strip()
        assert old_id != initial_id
        assert edge.tools(token)("ledger.list", {}) == RECORD
        pending = deployment / "upgrade.env"
        wrong_image = "RUNTAP_IMAGE=runtap:other\n"
        pending.touch(mode=0o600)
        pending.write_text(wrong_image)
        refusal = operator("upgrade", capture=True, check=False)
        assert refusal.returncode != 0 and "same release" in refusal.stderr
        assert pending.read_text() == wrong_image
        shutil.copyfile(deployment / "runtap.env", pending)
        refusal = operator("backup", str(backup), capture=True, check=False)
        assert refusal.returncode != 0 and "Upgrade interrupted" in refusal.stderr
        assert not backup.exists()
        with (deployment / "runtap.env").open("a") as settings:
            settings.write("RUNTAP_NO_UPDATE_CHECK=1")
        due = int(time.time() * 1000) + 75000
        _, scheduled = edge.request("POST", "/api/apps/ledger/jobs", 201, headers=edge.session, data={
            "tool": "record", "input": {"message": "job survived Compose recreation"},
            "due_at": due, "run_as": "app",
        })
        assert scheduled["state"] == "pending"
        operator("upgrade")
        assert not (deployment / "upgrade.env").exists()
        assert "RUNTAP_NO_UPDATE_CHECK=1" in (deployment / "runtap.env").read_text().splitlines()
        print(f"Trusted HTTPS recovered in {edge.ready():.3f}s after container recreate", flush=True)
        new_id = compose("ps", "-q", "runtap", capture=True).strip()
        assert old_id != new_id
        assert json.loads(docker("inspect", new_id, capture=True))[0]["Image"] == inspect["Image"]
        edge.request("GET", "/api/session", 200, headers=edge.session)
        tool = edge.tools(token)
        expected = {"notes": [
            {"id": 2, "message": "job survived Compose recreation"},
            *RECORD["notes"],
        ]}
        _, jobs = edge.request("GET", "/api/apps/ledger/jobs", 200, headers=edge.session)
        assert next(job["state"] for job in jobs if job["id"] == scheduled["id"]) == "pending"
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

        operator("backup", str(backup))
        assert backup.stat().st_mode & 0o777 == 0o600
        edge.ready()
        assert edge.tools(token)("ledger.list", {}) == expected
        operator("stop")
        deployment = recovered
        assert not deployment.exists()
        operator("restore", str(backup))
        refusal = operator("restore", str(backup), capture=True, check=False)
        assert refusal.returncode != 0 and "Data directory already exists" in refusal.stderr
        operator("start")
        print(f"Trusted HTTPS recovered in {edge.ready():.3f}s on the restored data directory", flush=True)
        assert compose("ps", "-q", "runtap", capture=True).strip() != new_id
        _, user = edge.request("GET", "/api/session", 200, headers=edge.session)
        assert user["role"] == "operator"
        assert edge.tools(token)("ledger.list", {}) == expected
        _, jobs = edge.request("GET", "/api/apps/ledger/jobs", 200, headers=edge.session)
        assert next(job["state"] for job in jobs if job["id"] == scheduled["id"]) == "completed"
        edge.sign_in()
        print("PASS private backup resumes service and restores TLS trust, vault, operator sign-in and session, OAuth grant, app rows and job history to a new directory", flush=True)
    except Exception:
        if deployment.exists():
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
