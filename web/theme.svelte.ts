export type ThemePreference = "system" | "light" | "dark";
export type ResolvedTheme = "light" | "dark";

const STORAGE_KEY = "runtap.theme";

function readPreference(): ThemePreference {
  try {
    const saved = localStorage.getItem(STORAGE_KEY);
    if (saved === "light" || saved === "dark" || saved === "system") return saved;
  } catch { /* ignore storage restrictions */ }
  return "system";
}

function systemPrefersDark(): boolean {
  return typeof matchMedia === "function" && matchMedia("(prefers-color-scheme: dark)").matches;
}

function resolveTheme(pref: ThemePreference, systemDark: boolean): ResolvedTheme {
  return pref === "system" ? (systemDark ? "dark" : "light") : pref;
}

function applyTheme(resolved: ResolvedTheme) {
  if (typeof document !== "undefined") {
    document.documentElement.dataset.theme = resolved;
  }
}

const initialPreference = readPreference();
const initialSystemDark = systemPrefersDark();
let preference = $state<ThemePreference>(initialPreference);
let systemDark = $state<boolean>(initialSystemDark);

applyTheme(resolveTheme(initialPreference, initialSystemDark));

if (typeof matchMedia === "function") {
  const media = matchMedia("(prefers-color-scheme: dark)");
  media.addEventListener("change", (event) => {
    systemDark = event.matches;
    applyTheme(resolveTheme(preference, systemDark));
  });
}

export const theme = {
  get preference(): ThemePreference {
    return preference;
  },
  get resolved(): ResolvedTheme {
    return resolveTheme(preference, systemDark);
  },
  set(next: ThemePreference) {
    preference = next;
    try {
      if (next === "system") localStorage.removeItem(STORAGE_KEY);
      else localStorage.setItem(STORAGE_KEY, next);
    } catch { /* ignore storage restrictions */ }
    applyTheme(resolveTheme(preference, systemDark));
  },
  cycle() {
    const order: ThemePreference[] = ["system", "light", "dark"];
    this.set(order[(order.indexOf(preference) + 1) % order.length]);
  },
};
