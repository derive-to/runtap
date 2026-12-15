import claude from "./logos/claude-color.svg";
import code from "./logos/claudecode-color.svg";
import codex from "./logos/codex-color.svg";
import gpt from "./logos/openai.svg";
import cursor from "./logos/cursor.svg";
import agy from "./logos/antigravity-color.svg";
import copilot from "./logos/githubcopilot.svg";
import opencode from "./logos/opencode.svg";
import mcp from "./logos/mcp.svg";

export const clientLogos = { Codex: codex, "Claude Code": code, Claude: claude, "MCP JSON": mcp };

export const agents = [
  { name: "Claude", detail: "Chat on desktop and web", logo: claude },
  { name: "Claude Code", detail: "Terminal and Desktop Code tab", logo: code },
  { name: "Codex", detail: "CLI, app and IDE", logo: codex },
  { name: "ChatGPT", detail: "Web", logo: gpt },
  { name: "Cursor", detail: "Editor", logo: cursor },
  { name: "VS Code", detail: "GitHub Copilot", logo: copilot },
  { name: "Google Antigravity", detail: "CLI and editor", logo: agy },
  { name: "OpenCode", detail: "Terminal", logo: opencode },
  { name: "Other MCP clients", detail: "Server URL", logo: mcp },
] as const;

export type Agent = typeof agents[number];

export function serverName(workspace: string, override: string) {
  const custom = override.trim();
  const normalized = (custom || workspace)
    .normalize("NFKD").toLowerCase().replace(/\p{M}/gu, "")
    .replace(/[^a-z0-9]+/g, "-").replace(/^-/, "")
    .replace(/^(runtap-)+/, "").replace(/-$/, "");
  if (custom && (!normalized || normalized.length > 40 ||
    (normalized === "runtap" && custom.toLowerCase() !== "runtap"))) return "";
  const suffix = normalized.slice(0, 40).replace(/-$/, "");
  return suffix && suffix !== "runtap" ? "runtap-" + suffix : "runtap";
}

export function terminal(agent: Agent["name"], name: string, url: string) {
  const endpoint = "'" + url.replaceAll("'", "'\\''") + "'";
  switch (agent) {
    case "Claude Code": {
      const login = `claude mcp login ${name}`;
      return { command: `claude mcp add --scope user --transport http ${name} ${endpoint} && ${login}`, login };
    }
    case "Codex":
      return { command: `codex mcp add ${name} --url ${endpoint}`, login: `codex mcp login ${name}` };
    case "Google Antigravity":
      return { command: `agy mcp add ${name} ${endpoint}` };
    case "OpenCode": {
      const login = `opencode mcp auth ${name}`;
      return { command: `opencode mcp add ${name} --url ${endpoint} && ${login}`, login };
    }
  }
}
