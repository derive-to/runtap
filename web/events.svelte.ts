type TopicMatcher = string | readonly string[] | ((topic: string) => boolean);
type Listener = { match: (topic: string) => boolean; callback: (topic: string) => void };

const listeners = new Set<Listener>();
let source: EventSource | undefined;
let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
let attempt = 0;
let active = false;
let hasConnectedOnce = false;

export const events = $state({
  connected: false,
});

function toMatcher(topics: TopicMatcher): (topic: string) => boolean {
  if (typeof topics === "function") return topics;
  if (typeof topics === "string") return (topic) => topic === topics;
  const set = new Set(topics);
  return (topic) => set.has(topic);
}

function dispatch(topic: string) {
  for (const listener of [...listeners]) {
    if (listener.match(topic)) {
      try { listener.callback(topic); }
      catch { /* isolate subscriber errors */ }
    }
  }
}

function scheduleReconnect() {
  if (!active || reconnectTimer) return;
  const delay = Math.min(30_000, 1000 * 2 ** attempt) + Math.floor(Math.random() * 400);
  attempt = Math.min(attempt + 1, 5);
  reconnectTimer = setTimeout(() => {
    reconnectTimer = undefined;
    if (active) openStream();
  }, delay);
}

function openStream() {
  if (!active || typeof EventSource === "undefined") return;
  if (source) {
    source.close();
    source = undefined;
  }
  const stream = new EventSource("/api/events");
  source = stream;

  stream.addEventListener("open", () => {
    if (source !== stream) return;
    const reconnected = hasConnectedOnce;
    hasConnectedOnce = true;
    attempt = 0;
    events.connected = true;
    if (reconnected) dispatch("*");
  });

  stream.addEventListener("change", (event) => {
    if (source !== stream || !(event instanceof MessageEvent)) return;
    try {
      const payload = JSON.parse(event.data) as { topic?: unknown };
      if (typeof payload?.topic === "string" && payload.topic) {
        dispatch(payload.topic);
      }
    } catch { /* ignore malformed event frames */ }
  });

  stream.addEventListener("error", () => {
    if (source !== stream) return;
    events.connected = false;
    stream.close();
    source = undefined;
    scheduleReconnect();
  });
}

export function startEvents() {
  if (active) return;
  active = true;
  attempt = 0;
  openStream();
}

export function stopEvents() {
  active = false;
  hasConnectedOnce = false;
  events.connected = false;
  if (reconnectTimer) {
    clearTimeout(reconnectTimer);
    reconnectTimer = undefined;
  }
  if (source) {
    source.close();
    source = undefined;
  }
}

export function onTopic(topics: TopicMatcher, callback: (topic: string) => void): () => void {
  const base = toMatcher(topics);
  const entry: Listener = {
    match: (topic) => topic === "*" || topic === "resync" || base(topic),
    callback,
  };
  listeners.add(entry);
  return () => {
    listeners.delete(entry);
  };
}
