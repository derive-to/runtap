import type { Version } from "./model";

export type Work = { count: number; sample: { id: string; tool: string }[] };
export type Impact = { jobs: Work; schedules: Work; paused_schedules: number; webhooks: Work };
export type Review = {
  token: string;
  version: Version;
  changes: { kind: string; name: string; action: string; before?: string; after?: string; previous?: unknown; proposed?: unknown }[];
  affected: Impact;
  resumes: Impact;
  migrations: string[];
  continues_schedules: boolean;
};
