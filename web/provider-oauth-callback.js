const query = new URLSearchParams(location.search);
history.replaceState(null, "", location.pathname);
const notice = document.querySelector("[role=status]");
const signIn = document.body.hasAttribute("data-sign-in");
const remote = location.pathname === "/api/remote/oauth/callback";
const fallback = signIn
  ? "Could not complete sign-in. Start again from Runtap."
  : "Could not connect your account. Start again from Connections → Integrations.";

async function finish() {
  const states = query.getAll("state");
  const codes = query.getAll("code");
  const issuers = query.getAll("iss");
  if (remote) {
    if (!codes[0] || !states[0]) {
      notice.textContent = "The provider did not authorize this connection.";
      return;
    }
  } else if (states.length !== 1 || codes.length > 1 || issuers.length > 1) {
    notice.textContent = fallback;
    return;
  }
  const response = await fetch(location.pathname, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ state: states[0], code: codes[0] ?? null, iss: issuers[0] ?? null }),
  });
  if (!response.ok) {
    const result = remote ? null : await response.json().catch(() => null);
    notice.textContent = result?.error ?? fallback;
    return;
  }
  if (signIn) return location.replace((await response.json()).page);
  notice.textContent = "Your account is connected.";
  if (remote) return;
  const result = await response.json();
  if (result.app) {
    const link = document.querySelector("main a");
    const route = new URLSearchParams({ app: result.app, view: "access", purpose: result.purpose });
    if (result.tool) route.set("tool", result.tool);
    link.href = `/apps?${route}`;
    link.textContent = "Return to app access";
  }
}

finish().catch(() => { notice.textContent = fallback; });
