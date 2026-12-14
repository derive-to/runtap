import type { PlanStep } from "./workflows";

export type Cadence = { cron: { expression: string; timezone: string } } | { cron?: never; every_seconds: number };

export type Schedule = Cadence & {
  id: string; name?: string; automatic_approval?: boolean; tool: string; run_as: string; version: string; next_due: number | null; cancelled_at?: number;
  steps?: PlanStep[]; last_job?: string; last_workflow?: string; edited_since_last_run?: boolean;
  selected_accounts: boolean; account_changed?: boolean; version_unavailable?: boolean;
  requires_owner_access?: boolean;
  suspended: boolean; manually_paused: boolean; paused: boolean; last_state: string | null; last_failure?: string | null;
};

export function cadence(s: Cadence) {
  if (s.cron) {
    const { expression, timezone = "UTC" } = s.cron;
    const match = /^(\d{1,2}) (\d{1,2}) \* \* (MON|TUE|WED|THU|FRI|SAT|SUN|\*)$/i.exec(expression);
    if (!match) return `${expression} (${timezone})`;
    const [, minute, hour, day] = match;
    const repeat = day === "*" ? "Daily" : "Every " + day[0].toUpperCase() + day.slice(1).toLowerCase();
    return `${repeat} at ${hour.padStart(2, "0")}:${minute.padStart(2, "0")} (${timezone})`;
  }
  if (s.every_seconds === 604800) return "Weekly";
  if (s.every_seconds === 86400) return "Daily";
  if (s.every_seconds === 3600) return "Hourly";
  return s.every_seconds % 60 ? `Every ${s.every_seconds} sec` : `Every ${s.every_seconds / 60} min`;
}

const weekdays = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

export function weekdayTerms(schedule: Cadence) {
  const field = schedule.cron?.expression.trim().split(/\s+/)[4];
  if (!field || field === "*") return "";
  const day = (part: string) => /^\d+$/.test(part) ? Number(part)
    : weekdays.findIndex(name => name.slice(0, 3).toUpperCase() === part.toUpperCase());
  return field.split(",").flatMap(part => {
    const [range, step = "1"] = part.split("/");
    const [first, last = first] = range === "*" ? ["0", "6"] : range.split("-");
    const start = day(first);
    const end = last.toUpperCase() === "SUN" && first.toUpperCase() !== "SUN" ? 7 : day(last);
    return weekdays.slice(start, end + 1).filter((_, offset) => offset % Number(step) === 0);
  }).join(" ");
}
