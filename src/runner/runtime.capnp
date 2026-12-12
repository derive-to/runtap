using Workerd = import "/workerd/workerd.capnp";
const config :Workerd.Config = (
  services = [
    (name = "app", worker = (
      modules = [(name = "worker.mjs", esModule = embed "worker.mjs")],
      compatibilityDate = "2026-07-29",
      globalOutbound = "broker"
    )),
    (name = "broker", external = (http = (style = proxy))),
    (name = "internet", network = (allow = [], deny = ["0.0.0.0/0", "::/0"]))
  ],
  sockets = [(name = "app", http = (), service = "app")]
);
