// Shapes sent by crates/app/src/core.rs. Kept loose where the backend is loose.

export type AgentState =
  | "queued"
  | "thinking"
  | "tool"
  | "checking"
  | "verified"
  | "failed"
  | "blocked"
  | "done"
  | "stopped";

/** Index matches AgentState::code() in the harness; the field stream sends these digits. */
export const STATE_BY_CODE: AgentState[] = ["queued", "thinking", "tool", "checking", "verified", "failed", "blocked", "done", "stopped"];

export interface UnitBrief {
  unit: string;
  ok: boolean;
  exit_code: number;
  passed: number;
  failed: number;
  cached: boolean;
  ran_for: string;
  ran_at_ms: number;
  failing: string[];
  flaky: string[];
  output_tail: string;
}

export interface CheckBrief {
  profile: string;
  ok: boolean;
  outcome: string;
  summary: string;
  wait_ms: number;
  state_id: string;
  units: UnitBrief[];
}

export interface AgentRow {
  id: string;
  idx: number;
  role: string;
  state: AgentState;
  task: string;
  steps: number;
  tokens: number;
  last_tool: string;
  detail: string;
  summary: string;
  files: number;
  added: number;
  removed: number;
  checks: number;
  check_ok: boolean | null;
  blocked: number;
}

export interface SwarmSnapshot {
  id: string;
  goal: string;
  pattern: string;
  status: string;
  agents: AgentRow[];
  started_ms: number;
}

export interface SwarmResult {
  id: string;
  status: string;
  winner: string | null;
  branch: string | null;
  patch: string | null;
  applied: boolean;
  verified: CheckBrief | null;
  agents: number;
  verified_agents: number;
  wall_ms: number;
  tokens: number;
  cost_usd: number;
  summary: string;
  run_dir: string;
}

export interface Lane {
  index: number;
  core: number;
  class: number;
  perf: boolean;
  sibling: boolean;
}

export interface Topology {
  lanes: Lane[];
  fast_first: number[];
}

export interface EnvInfo {
  version: string;
  topology: Topology;
  memory: { avail: number; total: number } | null;
  ollama: { url: string; reachable: boolean; models: string[] };
  keys: { anthropic: boolean; openai: boolean };
  data_dir: string;
  default_models: Record<string, string>;
  /** The model this machine can use without setup (keys, signed-in Claude Code, running Ollama), if any. */
  detected?: { provider: string; model: string; reason: string } | null;
}

export interface Metrics {
  t: "metrics";
  uptime_ms: number;
  llm: {
    requests: number;
    retries: number;
    dedup_hits: number;
    breaker_trips: number;
    errors: number;
    input_tokens: number;
    output_tokens: number;
    cache_read_tokens: number;
    cache_write_tokens: number;
    inflight: number;
    waiting: number;
    tokens_per_sec: number;
  };
  engine: {
    requests: number;
    hits: number;
    coalesced: number;
    partial: number;
    ran: number;
    units_run: number;
    units_cached: number;
    jobs_cancelled: number;
    cpu_ms: number;
    saved_ms: number;
    commands: number;
  };
  cache_entries: number;
  jobs_running: number;
  jobs_queued: number;
  swarm: {
    id: string;
    status: string;
    total: number;
    alive: number;
    verified: number;
    failed: number;
    blocked: number;
    tokens: number;
    cost: number;
    budget_tokens: number | null;
    budget_usd: number | null;
    stop_reason: string | null;
    elapsed_ms: number;
  } | null;
  mem: { avail: number; total: number } | null;
  process_mem: { working_set: number; private: number } | null;
}

export type Priority = "Blocking" | "Speculative";

export type EngineEvent =
  | { type: "job_queued"; job: number; agent: string; profile: string; priority: Priority; units: string[] }
  | { type: "job_started"; job: number; slot: number; lanes: number[] }
  | { type: "lanes"; map: [number, number[]][] }
  | { type: "job_phase"; job: number; phase: string }
  | { type: "job_finished"; job: number; ok: boolean; ms: number; cpu_ms: number; units: number; cancelled: boolean }
  | { type: "promoted"; job: number }
  | { type: "cache_hit"; agent: string; profile: string; units: number; saved_ms: number }
  | { type: "coalesced"; agent: string; job: number }
  | { type: "project_ready"; project: string; units: number; ms: number };

export interface GuardEvent {
  ts_ms: number;
  agent: string;
  rule: string;
  action: string;
  detail: string;
  blocked: boolean;
}

export interface BusMessage {
  seq: number;
  ts_ms: number;
  from: string;
  to: string;
  text: string;
}

export type SwarmEvent = { swarm: string } & (
  | { type: "swarm_started"; goal: string; pattern: string; agents: number; repo: string; provider: string; model: string }
  | { type: "agent_spawned"; agent: string; idx: number; role: string; task: string }
  | { type: "agent_state"; agent: string; state: AgentState; detail: string }
  | { type: "tool_call"; agent: string; call_id: string; name: string; args: string }
  | { type: "tool_result"; agent: string; call_id: string; name: string; ok: boolean; preview: string; diff: string | null }
  | { type: "check"; agent: string; check: CheckBrief }
  | { type: "guard"; event: GuardEvent }
  | { type: "bus"; message: BusMessage }
  | { type: "agent_done"; agent: string; state: AgentState; summary: string; files_changed: number; added: number; removed: number; steps: number; tokens: number }
  | { type: "merge"; agents: string[]; ok: boolean; detail: string }
  | { type: "learned"; agent: string; lessons: string[]; added: number }
  | { type: "tool_requested"; agent: string; name: string; why: string; install: string; votes: number }
  | { type: "compacted"; agent: string; before_chars: number; after_chars: number }
  | { type: "log"; level: string; text: string }
  | { type: "swarm_done"; status: string; winner: string | null; branch: string | null; summary: string; verified: CheckBrief | null; wall_ms: number }
);

export interface Batch {
  t: "batch";
  events: SwarmEvent[];
  tokens: { swarm: string; agent: string; text: string }[];
  engine: EngineEvent[];
}

export interface FieldFrame {
  t: "field";
  swarm: string;
  ids: string[];
  states: string;
  activity: string;
}

export type Push = Batch | FieldFrame | Metrics;

export type HistoryItem =
  | { kind: "text"; text: string }
  | { kind: "tool"; call_id: string; name: string; args: string; ok?: boolean; result?: string; diff?: string | null }
  | { kind: "check"; check: CheckBrief }
  | { kind: "state"; state: AgentState; detail: string }
  | { kind: "guard"; event: GuardEvent }
  | { kind: "task"; task: string; role: string }
  | { kind: "done"; state: AgentState; summary: string }
  | { kind: "learned"; lessons: string[]; added: number };

export interface ToolRequest {
  id: string;
  name: string;
  install: string;
  reasons: string[];
  asked_by: string[];
  first_ms: number;
  last_ms: number;
  status: "open" | "installed" | "dismissed";
}

export interface KLesson {
  id: string;
  text: string;
  source: string;
  files: string[];
  retired: boolean;
  echoes: number;
  shown: number;
  shown_ok: number;
  held: number;
  held_ok: number;
  effect: number;
}

export interface KAttempt {
  ts_ms: number;
  swarm: string;
  cycle: number;
  agent: string;
  task: string;
  outcome: string;
  files: string[];
  failing: string[];
  reason: string;
}

export interface KnowledgeView {
  dir: string;
  agents: number;
  verified: number;
  cycles: number;
  lessons: KLesson[];
  attempts: KAttempt[];
  breaks: Record<string, Record<string, number>>;
  flaky: Record<string, number>;
}

// ---------- added for the redesigned UI ----------

export type { Mode, ModeRequest as StartRequest } from "./modes";

export interface PastRun {
  id: string;
  goal: string | null;
  repo: string | null;
  pattern: string | null;
  agents: number | null;
  model: string;
  status: string;
  modified_ms: number;
  verified_agents: number | null;
}

export interface SnapshotReply {
  swarm: SwarmSnapshot;
  result: SwarmResult | null;
  patch_text: string | null;
  spec?: { repo: string; provider: string; model: string; agents: number; pattern: string; budget?: { max_tokens: number | null; max_cost_usd: number | null } };
}
