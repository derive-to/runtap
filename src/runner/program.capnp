using Workerd = import "/workerd/workerd.capnp";
const config :Workerd.Config = (
  v8Flags = ["--jitless", "--max-old-space-size=64", "--max-semi-space-size=4"],
  services = [
    (name = "program", worker = (
      modules = [
        (name = "worker.mjs", esModule = embed "worker.mjs"),
        (name = "source.mjs", esModule = embed "source.mjs")
      ],
      compatibilityDate = "2026-07-29",
      globalOutbound = "broker"
    )),
    (name = "broker", external = (http = (style = proxy))),
    (name = "internet", network = (allow = [], deny = ["0.0.0.0/0", "::/0"]))
  ],
  sockets = [(name = "app", http = (), service = "program")]
);
