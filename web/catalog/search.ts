import type { CatalogEntry } from "../Catalog.svelte";

const words = (value: string) => value.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, " ").trim();
const contains = (label: string, term: string) =>
  label.includes(term) || label.replaceAll(" ", "") === term;

function exactTool(names: string[], key: string) {
  if (names.includes(key)) return key;
  const folded = key.toLowerCase();
  const matches = names.filter(name => name.toLowerCase() === folded);
  return matches.length === 1 ? matches[0] : undefined;
}

export function searchCatalog(entries: CatalogEntry[], query: string) {
  const text = query.trim().replace(/^find +(?=.*[\p{L}\p{N}])/iu, "");
  if (!text) return entries.map(entry => ({entry, tool: undefined}));
  const dotted = /^([^.]+)\.(\S+)$/.exec(text);
  const target = dotted && entries.find(entry => entry.id === dotted[1].toLowerCase());
  if (target) {
    const tool = exactTool(target.capabilities ?? [], dotted[2]);
    return tool ? [{entry: target, tool}] : [];
  }
  const phrase = words(text);
  if (!phrase) return [];
  const terms = [...new Set(phrase.split(" ").map(term => term === "email" ? "mail" : term))];
  const hits = entries.flatMap(entry => {
    const key = text.includes("_") && exactTool(entry.capabilities ?? [], text);
    if (key) return [{entry, tool: key, rank: 1}];
    const title = words(entry.title);
    const id = words(entry.id);
    const description = words(entry.description);
    const tools = (entry.capabilities ?? []).map(name => ({name, label: words(name)}));
    const task = terms.filter(term => !contains(id, term) && !contains(title, term));
    const required: string[] = [];
    for (const term of task) {
      if (tools.some(tool => contains(tool.label, term))) required.push(term);
      else if (!description.includes(term)) return [];
    }
    let matches = tools.filter(tool => required.every(term => contains(tool.label, term)));
    if (required.length && !matches.length) {
      if (!description.includes(task.join(" "))) return [];
      matches = tools.filter(tool => contains(tool.label, required[0]));
    }
    const exact = matches.find(tool => tool.label === phrase);
    const partial = matches.find(tool => tool.label.includes(phrase));
    const tool = exact ?? partial ?? (required.length && matches.length === 1 ? matches[0] : undefined);
    const rank = title === phrase || id === phrase ? 0
      : exact || title.startsWith(phrase) || id.startsWith(phrase) ? 2
      : partial || description.includes(phrase) ? 3 : 4;
    return [{entry, tool: tool?.name, rank}];
  });
  const exact = hits.some(hit => hit.rank === 1);
  return hits.filter(hit => !exact || hit.rank <= 1)
    .sort((a,b) => a.rank - b.rank || (a.entry.id < b.entry.id ? -1 : 1));
}
