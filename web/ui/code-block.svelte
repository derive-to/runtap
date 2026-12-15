<script lang="ts">
  import { Check, Copy } from "@lucide/svelte";
  import { cn } from "./utils";

  type TokenKind = "plain" | "key" | "string" | "number" | "keyword" | "comment" | "punct";
  type Token = { kind: TokenKind; text: string };

  let {
    code,
    lang,
    filename,
    id,
    maxHeight = "max-h-[55vh]",
    lineNumbers = true,
    copyable = true,
    class: className,
  }: {
    code: string;
    lang?: string;
    filename?: string;
    id?: string;
    maxHeight?: string;
    lineNumbers?: boolean;
    copyable?: boolean;
    class?: string;
  } = $props();

  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;

  const detectedLang = $derived.by(() => {
    if (lang) return lang.toLowerCase();
    const ext = filename?.split(".").pop()?.toLowerCase();
    switch (ext) {
      case "json": case "jsonc": return "json";
      case "ts": case "tsx": case "mts": return "ts";
      case "js": case "jsx": case "mjs": case "cjs": return "js";
      case "css": return "css";
      case "html": case "htm": case "svg": case "xml": return "html";
      case "sql": return "sql";
      case "md": case "markdown": return "md";
      case "toml": case "yaml": case "yml": return "config";
      default: return "text";
    }
  });

  const KEYWORDS = new Set([
    "import", "export", "from", "default", "const", "let", "var", "function", "async", "await",
    "return", "if", "else", "for", "while", "switch", "case", "break", "continue", "try", "catch",
    "finally", "throw", "new", "typeof", "instanceof", "in", "of", "type", "interface", "enum",
    "class", "extends", "implements", "public", "private", "readonly", "as", "satisfies", "true",
    "false", "null", "undefined", "void", "select", "where", "insert", "into", "values", "update",
    "delete", "create", "table", "index", "primary", "key", "not", "and", "or", "order", "by",
    "limit", "join", "left", "on", "group", "having", "distinct", "alter", "drop",
  ]);

  function tokenizeLine(line: string, language: string): Token[] {
    if (!line) return [{ kind: "plain", text: "" }];
    if (language === "text" || language === "md") return [{ kind: "plain", text: line }];

    const tokens: Token[] = [];
    let i = 0;
    const len = line.length;

    const push = (kind: TokenKind, text: string) => {
      if (!text) return;
      const last = tokens[tokens.length - 1];
      if (last && last.kind === kind) last.text += text;
      else tokens.push({ kind, text });
    };

    while (i < len) {
      const ch = line[i];

      // Line comments
      if ((language === "ts" || language === "js" || language === "css" || language === "json") && ch === "/" && line[i + 1] === "/") {
        push("comment", line.slice(i));
        break;
      }
      if ((language === "sql" && ch === "-" && line[i + 1] === "-") || (language === "config" && ch === "#")) {
        push("comment", line.slice(i));
        break;
      }

      // Strings
      if (ch === '"' || ch === "'" || ch === "`") {
        let j = i + 1;
        while (j < len) {
          if (line[j] === "\\" && j + 1 < len) { j += 2; continue; }
          if (line[j] === ch) { j++; break; }
          j++;
        }
        const slice = line.slice(i, j);
        // Check if JSON object key
        if (language === "json" && ch === '"') {
          let k = j;
          while (k < len && (line[k] === " " || line[k] === "\t")) k++;
          push(line[k] === ":" ? "key" : "string", slice);
        } else {
          push("string", slice);
        }
        i = j;
        continue;
      }

      // HTML tags
      if (language === "html" && ch === "<") {
        const end = line.indexOf(">", i);
        if (end !== -1) {
          push("keyword", line.slice(i, end + 1));
          i = end + 1;
          continue;
        }
      }

      // Numbers
      if ((ch >= "0" && ch <= "9") || (ch === "-" && i + 1 < len && line[i + 1] >= "0" && line[i + 1] <= "9" && (i === 0 || /[\s:,(\[=]/.test(line[i - 1])))) {
        let j = i + 1;
        while (j < len && /[0-9a-fA-FxX._eE+-]/.test(line[j])) j++;
        push("number", line.slice(i, j));
        i = j;
        continue;
      }

      // Identifiers & keywords
      if (/[a-zA-Z_$]/.test(ch)) {
        let j = i + 1;
        while (j < len && /[a-zA-Z0-9_$-]/.test(line[j])) j++;
        const word = line.slice(i, j);
        const lower = language === "sql" ? word.toLowerCase() : word;
        if (KEYWORDS.has(lower)) {
          push("keyword", word);
        } else if (language === "config" && line[j] === ":") {
          push("key", word);
        } else {
          push("plain", word);
        }
        i = j;
        continue;
      }

      // Punctuation
      if (/[{}\[\]():,;.=<>!+\-*/|&?]/.test(ch)) {
        push("punct", ch);
        i++;
        continue;
      }

      push("plain", ch);
      i++;
    }

    return tokens;
  }

  const HIGHLIGHT_CHAR_LIMIT = 64 * 1024;
  const HIGHLIGHT_LINE_LIMIT = 1500;

  const rawLines = $derived(code.replace(/\r\n/g, "\n").split("\n"));
  const plainMode = $derived(code.length > HIGHLIGHT_CHAR_LIMIT || rawLines.length > HIGHLIGHT_LINE_LIMIT);

  const lines = $derived.by(() => {
    if (plainMode) return [];
    const langKey = detectedLang;
    return rawLines.map(line => tokenizeLine(line, langKey));
  });

  const tokenClass: Record<TokenKind, string> = {
    plain: "text-foreground",
    key: "text-(--syntax-key)",
    string: "text-(--syntax-string)",
    number: "text-(--syntax-number)",
    keyword: "text-(--syntax-keyword) font-medium",
    comment: "text-(--syntax-comment) italic",
    punct: "text-(--syntax-punct)",
  };

  async function copy() {
    try {
      await navigator.clipboard.writeText(code);
      copied = true;
      clearTimeout(copyTimer);
      copyTimer = setTimeout(() => { copied = false; }, 2000);
    } catch { /* ignore clipboard errors */ }
  }
</script>

<div class={cn("overflow-hidden rounded-lg border bg-paper", className)}>
  {#if filename || copyable}
    <div class="flex items-center justify-between gap-2 border-b bg-card/70 px-3 py-1.5 text-xs text-muted-foreground">
      <div class="flex min-w-0 items-center gap-2">
        {#if filename}<span class="truncate font-mono text-foreground">{filename}</span>{/if}
        {#if detectedLang !== "text"}
          <span class="rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] uppercase tracking-wider text-muted-foreground">{detectedLang}</span>
        {/if}
        <span class="tabular-nums text-[11px]">{rawLines.length} {rawLines.length === 1 ? "line" : "lines"}</span>
      </div>
      {#if copyable}
        <button
          type="button"
          class="inline-flex h-7 items-center gap-1.5 rounded-md px-2 text-xs font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
          aria-label={copied ? "Copied code" : "Copy code"}
          onclick={copy}
        >
          {#if copied}<Check size={13} class="text-success" aria-hidden="true" />Copied{:else}<Copy size={13} aria-hidden="true" />Copy{/if}
        </button>
      {/if}
    </div>
  {/if}
  <div class={cn("thin-scroll overflow-auto font-mono text-[12.5px] leading-[1.6]", maxHeight)}>
    {#if plainMode}
      <pre {id} class="m-0 max-h-none rounded-none border-0 bg-transparent px-3 py-2 whitespace-pre"><code>{code}</code></pre>
    {:else}
      <div class="flex min-w-max">
        {#if lineNumbers}
          <div class="select-none border-r border-border/50 px-3 py-1 text-right tabular-nums text-muted-foreground/65" aria-hidden="true">
            {#each lines as _, index (index)}<div>{index + 1}</div>{/each}
          </div>
        {/if}
        <pre {id} class="m-0 min-w-0 flex-1 max-h-none rounded-none border-0 bg-transparent px-3 py-1 whitespace-pre"><code>{#each lines as tokens, index (index)}<span class="block hover:bg-accent/35">{#each tokens as token}<span class={tokenClass[token.kind]}>{token.text}</span>{/each}{index < lines.length - 1 ? "\n" : ""}</span>{/each}</code></pre>
      </div>
    {/if}
  </div>
</div>
