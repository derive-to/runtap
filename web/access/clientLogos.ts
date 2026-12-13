import codex from "./logos/codex-color.svg";
import code from "./logos/claudecode-color.svg";
import claude from "./logos/claude-color.svg";
import mcp from "./logos/mcp.svg";

export const clientLogos = {
  Codex: codex,
  "Claude Code": code,
  "Claude Desktop": claude,
  "MCP JSON": mcp,
};

export const callbacks = {
  Codex: "http://127.0.0.1/callback",
  "Claude Code": "http://localhost:36297/callback",
  "Claude Desktop": "https://claude.ai/api/mcp/auth_callback",
};
export type Agent = keyof typeof callbacks;
