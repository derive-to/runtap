import { brandIcon } from "./brand";
import { appUrl } from "./api";

document.querySelector(".brand").prepend(brandIcon("24"));

const frame = document.querySelector("iframe");
const version = frame.dataset.version;
const assets = frame.dataset.assets;
const app = location.pathname.split("/")[2];
document.getElementById("details").href = appUrl(app);
const channel = crypto.randomUUID();
const MAX_INPUT_BYTES = 4 * 1024 * 1024;
let disposed = false;

addEventListener("message", async event => {
  const request = event.data;
  if (event.source !== frame.contentWindow || event.origin !== "null" || request?.type !== "runtap:call") return;
  const { id, tool, input } = request;
  const [port] = event.ports;
  if (!port || request.channel !== channel) return;
  if (
    typeof id !== "string" || id.length > 64 ||
    typeof tool !== "string" || !/^[a-zA-Z0-9._-]{1,128}$/.test(tool) ||
    tool === "." || tool === ".."
  ) return;
  const reply = result => {
    port.postMessage({ id, ...result });
    port.close();
  };
  try {
    const body = JSON.stringify(input);
    if (!body || body.length > MAX_INPUT_BYTES) {
      reply({ error: "Tool input is invalid or exceeds the 4 MiB limit." });
      return;
    }
    const response = await fetch(`/api/apps/${app}/tools/${encodeURIComponent(tool)}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-Runtap-App-Version": version },
      body,
    });
    const result = await response.json();
    reply(response.ok ? { result } : { error: result.error });
  } catch {
    reply({ error: "The tool call could not complete." });
  }
});

frame.src = `${location.pathname}/${version}/${assets}/#${channel}`;

function markUnavailable() {
  if (disposed) return;
  disposed = true;
  closeEvents();
  frame.remove();
  const notice = document.querySelector("#app-page-status");
  notice.hidden = false;
  notice.textContent = "This app page is no longer available. Return to Runtap apps.";
}

async function checkVersion() {
  if (disposed || document.hidden) return;
  try {
    const response = await fetch(`${location.pathname}-version?key=${assets}`, { signal: AbortSignal.timeout(2500) });
    if (response.ok && await response.json() !== version) location.reload();
    else if ([401, 403, 404].includes(response.status)) markUnavailable();
  } catch {
    return;
  }
}

let stream;
let reconnectTimer;
let attempt = 0;

function closeEvents() {
  if (reconnectTimer) {
    clearTimeout(reconnectTimer);
    reconnectTimer = undefined;
  }
  if (stream) {
    stream.close();
    stream = undefined;
  }
}

function connectEvents() {
  if (disposed || typeof EventSource === "undefined") return;
  closeEvents();
  const es = new EventSource("/api/events");
  stream = es;

  es.addEventListener("open", () => {
    if (stream !== es) return;
    if (attempt > 0) void checkVersion();
    attempt = 0;
  });

  es.addEventListener("change", event => {
    if (stream !== es) return;
    try {
      const payload = JSON.parse(event.data);
      const topic = typeof payload?.topic === "string" ? payload.topic : "";
      if (!topic) return;
      if (topic === `app:${app}` || topic === "apps") {
        void checkVersion();
        frame.contentWindow?.postMessage({ type: "runtap:event", topic }, "*");
      }
    } catch {
      return;
    }
  });

  es.addEventListener("error", () => {
    if (stream !== es) return;
    es.close();
    stream = undefined;
    const delay = Math.min(30_000, 1000 * 2 ** attempt) + Math.floor(Math.random() * 400);
    attempt = Math.min(attempt + 1, 5);
    reconnectTimer = setTimeout(() => {
      reconnectTimer = undefined;
      connectEvents();
    }, delay);
  });
}

connectEvents();
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) void checkVersion();
});
addEventListener("pagehide", closeEvents);
