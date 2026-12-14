import { brandIcon } from "./brand";
import { appUrl } from "./api";

document.querySelector(".brand").prepend(brandIcon("24"));

const frame = document.querySelector("iframe");
const version = frame.dataset.version;
const assets = frame.dataset.assets;
const app = location.pathname.split("/")[2];
document.getElementById("details").href = appUrl(app);
const channel = crypto.randomUUID();
let busy = false;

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
  if (busy) {
    reply({ error: "The app is already running a tool." });
    return;
  }
  busy = true;
  try {
    const body = JSON.stringify(input);
    if (!body || body.length > 64 * 1024) throw new Error("Invalid tool input.");
    const response = await fetch(`/api/apps/${app}/tools/${encodeURIComponent(tool)}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-Runtap-App-Version": version },
      body,
    });
    const result = await response.json();
    reply(response.ok ? { result } : { error: result.error });
  } catch {
    reply({ error: "The tool call could not complete." });
  } finally {
    busy = false;
  }
});

frame.src = `${location.pathname}/${version}/${assets}/#${channel}`;

const changes = setInterval(async () => {
  if (document.hidden) return;
  try {
    const response = await fetch(`${location.pathname}-version?key=${assets}`, { signal: AbortSignal.timeout(2000) });
    if (response.ok && await response.json() !== version) location.reload();
    if ([401, 403, 404].includes(response.status)) {
      frame.remove();
      const notice = document.querySelector("#app-page-status");
      notice.hidden = false;
      notice.textContent = "This app page is no longer available. Return to Runtap apps.";
      clearInterval(changes);
    }
  } catch {
    return;
  }
}, 2500);
