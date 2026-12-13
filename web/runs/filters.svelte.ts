import { session } from "../session.svelte";

export function listFilters() {
  const subject = session.user?.subject;
  const previous = subject && history.state?.subject === subject ? history.state : undefined;
  const filters = $state<{text: string; status: string}>({
    text: previous?.text ?? "",
    status: previous?.status ?? "",
  });
  $effect(() => history.replaceState({subject, ...filters}, ""));
  return filters;
}
