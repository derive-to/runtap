import type { CatalogEntry } from "../Catalog.svelte";

const words = (value: string) => value.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, " ").trim();
const contains = (label: string, term: string) =>
  label.includes(term) || label.replaceAll(" ", "") === term;
const mentions = (phrase: string, name: string) => !!name && ` ${phrase} `.includes(` ${name} `);
const startsWord = (label: string, term: string) => label.split(" ").some(word => word.startsWith(term));

const queryText = (query: string) => query.trim().replace(/^find +(?=.*[\p{L}\p{N}])/iu, "");

export function suggestService(entries: CatalogEntry[], query: string) {
  const text = queryText(query);
  const phrase = words(text);
  if (!phrase.includes(" ") || text.includes("_") || /\.[^\s.]/.test(text)) return;
  const named = entries.filter(entry => mentions(phrase, words(entry.title)) || mentions(phrase, words(entry.id)));
  if (named.length === 1) return named[0];
}

function exactTool(names: string[], key: string) {
  if (names.includes(key)) return key;
  const folded = key.toLowerCase();
  const matches = names.filter(name => name.toLowerCase() === folded);
  return matches.length === 1 ? matches[0] : undefined;
}

type Searchable = Pick<CatalogEntry, "id" | "title" | "description" | "category" | "capabilities" | "without_account">
  & { alias?: string };

export function searchCatalog<T extends Searchable>(entries: T[], query: string) {
  const text = queryText(query);
  if (!text) return entries.map(entry => ({entry, tool: undefined}));
  const dotted = /^([^.]+)\.(\S+)$/.exec(text);
  if (dotted) {
    const id = dotted[1].toLowerCase();
    const key = entries.some(entry => entry.id === id) ? "id" : "alias";
    const targets = entries.filter(entry => entry[key] === id);
    if (targets.length) return targets.flatMap(entry => {
      const tool = exactTool(entry.capabilities ?? [], dotted[2]);
      return tool ? [{entry, tool}] : [];
    });
  }
  const phrase = words(text);
  if (!phrase) return [];
  if (!dotted && !text.includes("_")) {
    const group = entries.filter(entry => entry.category && words(entry.category) === phrase);
    if (group.length && !entries.some(entry => [entry.id, entry.title, entry.alias].some(value => value && words(value) === phrase))) {
      return group.map(entry => ({entry, tool: undefined})).sort((a,b) => a.entry.id.localeCompare(b.entry.id));
    }
  }
  const terms = [...new Set(phrase.split(" ").map(term => term === "email" ? "mail" : term))];
  const hits = entries.flatMap(entry => {
    const key = exactTool(entry.capabilities ?? [], text);
    if (key && text.includes("_")) return [{entry, tool: key, rank: 1}];
    const title = words(entry.title);
    const id = words(entry.id);
    const names = entry.alias ? [id, title, words(entry.alias)] : [id, title];
    const description = words(entry.description);
    const tools = (entry.capabilities ?? []).map(name => ({name, label: words(name)}));
    const scoped = names.some(name => mentions(phrase, name));
    const task = terms.filter(term => scoped
      ? !["a", "an", "the", "to"].includes(term) && !names.some(name => mentions(name, term))
        && !(term === "mail" && (names.some(name => name.includes(term)) || mentions(description, "email")))
      : !names.some(name => contains(name, term)));
    const matchesTerm = scoped ? startsWord : contains;
    const required: string[] = [];
    for (const term of task) {
      if (tools.some(tool => matchesTerm(tool.label, term))) required.push(term);
      else if (!description.includes(term)) return [];
    }
    let matches = tools.filter(tool => required.every(term => matchesTerm(tool.label, term)));
    if (required.length && !matches.length) {
      if (!description.includes(task.join(" "))) return [];
      matches = tools.filter(tool => matchesTerm(tool.label, required[0]) &&
        tool.label.split(" ").every(term => task.includes(term)));
    }
    const exact = matches.filter(tool => tool.label === phrase);
    const named = exact.length ? exact : matches.filter(tool => names.some(scope =>
      phrase === scope + " " + tool.label || phrase === tool.label + " " + scope));
    let choices = named.length ? named : matches;
    if (entry.without_account?.length && task.length > required.length + 1 && description.includes(task.join(" "))) {
      choices = tools.filter(tool => entry.without_account?.includes(tool.name) &&
        required.filter(term => !contains(tool.label, term)).length <= 1);
    } else if (scoped && task.length > required.length && (required.length < 2 || !description.includes(task.join(" ")))) {
      return [];
    }
    const tool = required.length ? key ?? (choices.length === 1 ? choices[0].name : undefined) : undefined;
    const rank = names.includes(phrase) ? 0
      : exact.length || names.some(name => name.startsWith(phrase)) ? 2
      : matches.some(tool => tool.label.includes(phrase)) || description.includes(phrase) ? 3 : 4;
    return [{entry, tool, rank}];
  });
  const exact = hits.some(hit => hit.rank === 1);
  return hits.filter(hit => !exact || hit.rank <= 1)
    .sort((a,b) => a.rank - b.rank || (a.entry.id < b.entry.id ? -1 : 1));
}
