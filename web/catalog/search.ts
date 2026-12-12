import type { CatalogEntry } from "../Catalog.svelte";

const words = (value: string) => value
  .replace(/([a-z])([A-Z])/g, "$1 $2")
  .toLowerCase().replace(/[^\p{L}\p{N}]+/gu, " ").trim();

export function searchCatalog(entries: CatalogEntry[], query: string) {
  const phrase = words(query);
  if (!phrase) return entries.map(entry => ({entry, tool: undefined}));
  const terms = phrase.split(" ").map(term => term === "email" ? "mail" : term);
  const hits = entries.flatMap(entry => {
    const title = words(entry.title);
    const id = words(entry.id);
    const tools = (entry.capabilities ?? []).map(name => ({name, label: words(name)}));
    const fields = [title, id, words(entry.description), ...tools.map(tool => tool.label)];
    const text = fields.join(" ");
    if (!terms.every(term => text.includes(term) || fields.some(field => field.replaceAll(" ", "").includes(term)))) return [];
    const exact = tools.find(tool => tool.label === phrase);
    const tool = exact ?? tools.find(tool => tool.label.includes(phrase));
    const rank = title === phrase || id === phrase ? 0
      : title.startsWith(phrase) || id.startsWith(phrase) ? 1
      : exact ? 2 : text.includes(phrase) ? 3 : 4;
    return [{entry, tool:tool?.name, exact, rank}];
  });
  if (query.includes("_") && hits.some(hit => hit.exact)) return hits.filter(hit => hit.rank === 0 || hit.exact);
  return hits.sort((a,b) => a.rank - b.rank);
}
