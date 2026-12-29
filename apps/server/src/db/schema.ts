import type {
  EventEnvelope,
  Evidence,
  ExtraUsage,
  Fact,
  MessageStatus,
  MinimalInventory,
  ObserverRole,
  Provider,
  QuotaLimit,
  QuotaReading,
  SwitchReason,
  WallMessageKind,
} from "@aoc/protocol";
import { sql } from "drizzle-orm";
import type { StoredSnapshot } from "../quota/accounts";
import type { Episode } from "../quota/episodes";
import {
  bigint,
  boolean,
  index,
  integer,
  jsonb,
  numeric,
  pgTable,
  primaryKey,
  real,
  text,
  timestamp,
  uniqueIndex,
  uuid,
} from "drizzle-orm/pg-core";

/**
 * Core PostgreSQL schema (`plans/protocol-v0.md` §9).
 *
 * 8 tables:
 *   users, web_sessions, machines, enrollment_requests,
 *   observer_registrations, agent_sessions, telemetry_events, conditions.
 *
 * All primary keys and internal foreign keys are UUIDs; all timestamps are timestamptz.
 */

export const users = pgTable("users", {
  id: uuid("id").defaultRandom().primaryKey(),
  username: text("username").notNull().unique(),
  passwordHash: text("password_hash").notNull(),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

export const webSessions = pgTable(
  "web_sessions",
  {
    id: uuid("id").defaultRandom().primaryKey(),
    userId: uuid("user_id")
      .notNull()
      .references(() => users.id, { onDelete: "cascade" }),
    tokenHash: text("token_hash").notNull().unique(),
    expiresAt: timestamp("expires_at", { withTimezone: true }).notNull(),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (table) => [
    index("idx_web_sessions_user_id").on(table.userId),
    index("idx_web_sessions_expires_at").on(table.expiresAt),
  ],
);

export const machines = pgTable(
  "machines",
  {
    id: uuid("id").defaultRandom().primaryKey(),
    alias: text("alias").notNull(),
    role: text("role").$type<ObserverRole>().notNull().default("machine"),
    hostname: text("hostname"),
    os: text("os").notNull(),
    osVersion: text("os_version"),
    arch: text("arch"),
    observerVersion: text("observer_version"),
    rustdeskId: text("rustdesk_id"),
    connectivity: text("connectivity").notNull().default("unreachable"),
    offlineSilenced: boolean("offline_silenced").notNull().default(false),
    lastHeartbeatAt: timestamp("last_heartbeat_at", { withTimezone: true }),
    lastSnapshotAt: timestamp("last_snapshot_at", { withTimezone: true }),
    lastStreamId: text("last_stream_id"),
    reconciledThroughSeq: bigint("reconciled_through_seq", { mode: "number" }),
    latestSnapshot: jsonb("latest_snapshot").$type<StoredSnapshot>(),
    /** First utilization sample ever recorded (kept when old history is pruned). */
    metricsSince: timestamp("metrics_since", { withTimezone: true }),
    /** Low-disk warnings already sent: drive name to the level (GB) it was warned at. */
    diskWarned: jsonb("disk_warned").$type<Record<string, number>>().notNull().default({}),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (table) => [index("idx_machines_connectivity").on(table.connectivity)],
);

export const enrollmentRequests = pgTable(
  "enrollment_requests",
  {
    id: uuid("id").defaultRandom().primaryKey(),
    installationId: text("installation_id").notNull(),
    pubkey: text("pubkey").notNull(),
    keyFingerprint: text("key_fingerprint").notNull(),
    challenge: text("challenge").notNull().unique(),
    challengeExpiresAt: timestamp("challenge_expires_at", {
      withTimezone: true,
    }).notNull(),
    verificationCode: text("verification_code").notNull(),
    status: text("status").notNull().default("pending"),
    claimedHostname: text("claimed_hostname").notNull(),
    claimedOs: text("claimed_os").notNull(),
    claimedInventory: jsonb("claimed_inventory")
      .$type<MinimalInventory & { role?: ObserverRole }>()
      .notNull(),
    expiresAt: timestamp("expires_at", { withTimezone: true }).notNull(),
    decidedByUserId: uuid("decided_by_user_id").references(() => users.id, {
      onDelete: "set null",
    }),
    decidedAt: timestamp("decided_at", { withTimezone: true }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (table) => [
    index("idx_enrollment_requests_status").on(table.status),
    index("idx_enrollment_requests_install_key").on(
      table.installationId,
      table.keyFingerprint,
    ),
  ],
);

export const observerRegistrations = pgTable(
  "observer_registrations",
  {
    id: uuid("id").defaultRandom().primaryKey(),
    machineId: uuid("machine_id")
      .notNull()
      .references(() => machines.id, { onDelete: "cascade" }),
    enrollmentRequestId: uuid("enrollment_request_id").references(
      () => enrollmentRequests.id,
      { onDelete: "set null" },
    ),
    installationId: text("installation_id").notNull(),
    pubkey: text("pubkey").notNull().unique(),
    keyFingerprint: text("key_fingerprint").notNull().unique(),
    status: text("status").notNull().default("approved"),
    approvedByUserId: uuid("approved_by_user_id").references(() => users.id, {
      onDelete: "set null",
    }),
    approvedAt: timestamp("approved_at", { withTimezone: true })
      .notNull()
      .defaultNow(),
    revokedAt: timestamp("revoked_at", { withTimezone: true }),
    lastSeenAt: timestamp("last_seen_at", { withTimezone: true }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (table) => [
    index("idx_observer_registrations_machine_id").on(table.machineId),
    index("idx_observer_registrations_status").on(table.status),
  ],
);

export interface SessionBackgroundState {
  items: { kind: string; count: number; oldestStartedAt: number | null }[];
  /** When the session last went from not busy to busy (epoch ms). */
  busySince: number | null;
  /** occurred_at of the report (epoch ms), for ordering across stream resets. */
  at: number;
  /** Observer stream/seq of the report, for ordering within a stream. */
  streamId?: string;
  seq?: number;
}

export const agentSessions = pgTable(
  "agent_sessions",
  {
    id: uuid("id").defaultRandom().primaryKey(),
    machineId: uuid("machine_id")
      .notNull()
      .references(() => machines.id, { onDelete: "cascade" }),
    provider: text("provider").notNull(),
    providerSessionId: text("provider_session_id").notNull(),
    project: text("project").notNull(),
    branch: text("branch"),
    hostApp: text("host_app").notNull().default("unknown"),
    attended: boolean("attended").notNull().default(true),
    state: text("state").notNull().default("working"),
    stateSince: timestamp("state_since", { withTimezone: true })
      .notNull()
      .defaultNow(),
    turnId: text("turn_id"),
    turnStartedAt: timestamp("turn_started_at", { withTimezone: true }),
    lastEventAt: timestamp("last_event_at", { withTimezone: true }),
    endedAt: timestamp("ended_at", { withTimezone: true }),
    confidence: text("confidence").notNull().default("confirmed"),
    subagentsActive: integer("subagents_active").notNull().default(0),
    coverage: text("coverage").notNull().default("full"),
    evidence: jsonb("evidence").$type<Evidence[]>().notNull().default([]),
    facts: jsonb("facts").$type<Fact[]>().notNull().default([]),
    /** M2: latest `session.background` report (agent CLIs, shells, subagents still running). */
    background: jsonb("background").$type<SessionBackgroundState | null>(),
    /** M2: the session that launched this run (agent-spawned workers), as provider + id. */
    parentProvider: text("parent_provider"),
    parentProviderSessionId: text("parent_provider_session_id"),
    /** M2 `session.context`: the agent's own title, the first and latest prompt, its last reply. */
    title: text("title"),
    firstPrompt: text("first_prompt"),
    lastPrompt: text("last_prompt"),
    lastMessage: text("last_message"),
    /** When the agent wrote `lastMessage` (mid-turn included); null from older observers. */
    lastMessageAt: timestamp("last_message_at", { withTimezone: true }),
    /** GitHub organization of the repository it works in. */
    org: text("org"),
    /** What the agent says it is on (`aoc task`). */
    labelProject: text("label_project"),
    labelTask: text("label_task"),
    /** Check-ins in a row that got nothing moving, set once AOC stops asking. */
    stuckCheckIns: integer("stuck_check_ins"),
    lastStreamId: text("last_stream_id"),
    lastSeq: bigint("last_seq", { mode: "number" }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (table) => [
    uniqueIndex("uq_agent_sessions_machine_provider_session").on(
      table.machineId,
      table.provider,
      table.providerSessionId,
    ),
    index("idx_agent_sessions_state").on(table.state),
    index("idx_agent_sessions_machine_id").on(table.machineId),
    index("idx_agent_sessions_no_org").on(table.project).where(sql`${table.org} is null`),
  ],
);

/** The owner's workspace names, by lowercased GitHub organization or folder. The folder's wins. */
export const workspaceNames = pgTable(
  "workspace_names",
  {
    kind: text("kind").$type<"org" | "folder">().notNull(),
    key: text("key").notNull(),
    name: text("name").notNull(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (table) => [primaryKey({ columns: [table.kind, table.key] })],
);

/** Text put into an agent session's inbox: from another agent, or AOC's own nudges. */
export const messages = pgTable(
  "messages",
  {
    id: uuid("id").defaultRandom().primaryKey(),
    kind: text("kind").$type<WallMessageKind>().notNull(),
    fromSessionId: uuid("from_session_id").references(() => agentSessions.id, { onDelete: "set null" }),
    /** Names as they were when it was sent: thread titles change. */
    fromTitle: text("from_title"),
    fromMachine: text("from_machine"),
    toSessionId: uuid("to_session_id")
      .notNull()
      .references(() => agentSessions.id, { onDelete: "cascade" }),
    toMachineId: uuid("to_machine_id")
      .notNull()
      .references(() => machines.id, { onDelete: "cascade" }),
    toTitle: text("to_title").notNull(),
    /** What was asked, and the full text the agent receives. */
    body: text("body").notNull(),
    text: text("text").notNull(),
    /** Check-ins only: how many in a row this one makes. */
    streak: integer("streak"),
    status: text("status").$type<MessageStatus>().notNull().default("queued"),
    error: text("error"),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    /** Last handed to the machine; it is handed over again if no result comes back. */
    sentAt: timestamp("sent_at", { withTimezone: true }),
    settledAt: timestamp("settled_at", { withTimezone: true }),
  },
  (table) => [
    index("idx_messages_machine_status").on(table.toMachineId, table.status),
    index("idx_messages_to_session").on(table.toSessionId, table.createdAt),
    index("idx_messages_from_session").on(table.fromSessionId, table.createdAt),
    index("idx_messages_created").on(table.createdAt),
  ],
);

export const telemetryEvents = pgTable(
  "telemetry_events",
  {
    id: uuid("id").defaultRandom().primaryKey(),
    registrationId: uuid("registration_id")
      .notNull()
      .references(() => observerRegistrations.id, { onDelete: "cascade" }),
    machineId: uuid("machine_id")
      .notNull()
      .references(() => machines.id, { onDelete: "cascade" }),
    eventId: text("event_id").notNull(),
    streamId: text("stream_id").notNull(),
    seq: bigint("seq", { mode: "number" }).notNull(),
    eventType: text("event_type").notNull(),
    occurredAt: timestamp("occurred_at", { withTimezone: true }).notNull(),
    receivedAt: timestamp("received_at", { withTimezone: true })
      .notNull()
      .defaultNow(),
    envelope: jsonb("envelope").$type<EventEnvelope>().notNull(),
  },
  (table) => [
    uniqueIndex("uq_telemetry_events_reg_event").on(
      table.registrationId,
      table.eventId,
    ),
    // `aoc find` reads only these.
    index("idx_telemetry_events_context").on(table.receivedAt).where(sql`${table.eventType} = 'session.context'`),
    index("idx_telemetry_events_machine_received").on(
      table.machineId,
      table.receivedAt,
    ),
    index("idx_telemetry_events_stream_seq").on(
      table.registrationId,
      table.streamId,
      table.seq,
    ),
  ],
);

export const conditions = pgTable(
  "conditions",
  {
    id: uuid("id").defaultRandom().primaryKey(),
    machineId: uuid("machine_id")
      .notNull()
      .references(() => machines.id, { onDelete: "cascade" }),
    sessionId: uuid("session_id").references(() => agentSessions.id, {
      onDelete: "cascade",
    }),
    dedupeKey: text("dedupe_key").notNull(),
    kind: text("kind").notNull(),
    tier: text("tier").notNull(),
    status: text("status").notNull().default("open"),
    title: text("title").notNull(),
    detail: text("detail"),
    toolName: text("tool_name"),
    confidence: text("confidence").notNull().default("confirmed"),
    sourceLabel: text("source_label").notNull(),
    clearsOn: text("clears_on"),
    evidence: jsonb("evidence").$type<Evidence[]>().notNull().default([]),
    since: timestamp("since", { withTimezone: true }).notNull(),
    acknowledgedAt: timestamp("acknowledged_at", { withTimezone: true }),
    resolvedAt: timestamp("resolved_at", { withTimezone: true }),
    resolvedByEventId: text("resolved_by_event_id"),
    resolutionOutcome: text("resolution_outcome"),
    highWaterStreamId: text("high_water_stream_id").notNull(),
    highWaterSeq: bigint("high_water_seq", { mode: "number" }).notNull(),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (table) => [
    uniqueIndex("uq_conditions_machine_dedupe").on(
      table.machineId,
      table.dedupeKey,
    ),
    index("idx_conditions_status_tier_since").on(
      table.status,
      table.tier,
      table.since,
    ),
    index("idx_conditions_session_status").on(table.sessionId, table.status),
  ],
);

/**
 * Durable clear watermarks / tombstones for replay reconciliation (`M2.md`, M0 carryover #2).
 * Keyed by `(machine_id, dedupe_key)` where `dedupe_key` is either a condition's exact key or
 * a scope watermark (`tombstone:perm:tool:...`, `tombstone:perm:session:...`,
 * `tombstone:signal:session:...`, `tombstone:signal:machine:...`, `tombstone:your_move:session:...`).
 */
export const conditionTombstones = pgTable(
  "condition_tombstones",
  {
    id: uuid("id").defaultRandom().primaryKey(),
    machineId: uuid("machine_id")
      .notNull()
      .references(() => machines.id, { onDelete: "cascade" }),
    dedupeKey: text("dedupe_key").notNull(),
    highWaterStreamId: text("high_water_stream_id").notNull(),
    highWaterSeq: bigint("high_water_seq", { mode: "number" }).notNull(),
    resolvedAt: timestamp("resolved_at", { withTimezone: true }).notNull(),
    resolvedByEventId: text("resolved_by_event_id"),
    resolutionOutcome: text("resolution_outcome").notNull(),
    updatedAt: timestamp("updated_at", { withTimezone: true })
      .notNull()
      .defaultNow(),
  },
  (table) => [
    uniqueIndex("uq_condition_tombstones_machine_key").on(
      table.machineId,
      table.dedupeKey,
    ),
  ],
);

/** Server-wide settings that are generated once and kept (e.g. the Web Push VAPID key pair). */
export const serverSettings = pgTable("server_settings", {
  key: text("key").primaryKey(),
  value: jsonb("value").notNull(),
  updatedAt: timestamp("updated_at", { withTimezone: true })
    .notNull()
    .defaultNow(),
});

/** Browsers/installed apps that asked for phone notifications (Web Push). */
export const pushSubscriptions = pgTable(
  "push_subscriptions",
  {
    id: uuid("id").defaultRandom().primaryKey(),
    endpoint: text("endpoint").notNull(),
    p256dh: text("p256dh").notNull(),
    auth: text("auth").notNull(),
    /** Also alert on Your move (a turn finished), not only Needs you and missing machines. */
    yourMove: boolean("your_move").notNull().default(false),
    /** Alert when a machine stops reporting (laptops going to sleep count too). */
    missing: boolean("missing").notNull().default(true),
    /** Alert on low provider quota and exhausted account weeks. */
    quota: boolean("quota").notNull().default(true),
    userAgent: text("user_agent"),
    createdAt: timestamp("created_at", { withTimezone: true })
      .notNull()
      .defaultNow(),
    lastSentAt: timestamp("last_sent_at", { withTimezone: true }),
    failures: integer("failures").notNull().default(0),
  },
  (table) => [uniqueIndex("uq_push_subscriptions_endpoint").on(table.endpoint)],
);

/**
 * Machine utilization history: one row per machine per minute, built from the ~10 s samples
 * (host metrics from the observer snapshot + agent counts as the wall shows them). Each row
 * keeps sums, peaks and *counts of samples* at or above the warm/saturated thresholds, overall
 * and while busy (1+ agent working), so shares stay exact at any chart resolution.
 * `*_n` columns count samples where that metric was reported (older observers, no GPU).
 */
export const machineMetricMinutes = pgTable(
  "machine_metric_minutes",
  {
    machineId: uuid("machine_id")
      .notNull()
      .references(() => machines.id, { onDelete: "cascade" }),
    bucketAt: timestamp("bucket_at", { withTimezone: true }).notNull(),
    samples: integer("samples").notNull().default(0),
    busySamples: integer("busy_samples").notNull().default(0),
    /** Busy samples that reported each resource: the denominators for busy shares. */
    busyCpuN: integer("busy_cpu_n").notNull().default(0),
    busyMemN: integer("busy_mem_n").notNull().default(0),
    busyGpuN: integer("busy_gpu_n").notNull().default(0),
    cpuN: integer("cpu_n").notNull().default(0),
    cpuSum: real("cpu_sum").notNull().default(0),
    cpuMax: real("cpu_max"),
    cpuWarm: integer("cpu_warm").notNull().default(0),
    cpuSat: integer("cpu_sat").notNull().default(0),
    busyCpuWarm: integer("busy_cpu_warm").notNull().default(0),
    busyCpuSat: integer("busy_cpu_sat").notNull().default(0),
    coreMax: real("core_max"),
    memN: integer("mem_n").notNull().default(0),
    memPctSum: real("mem_pct_sum").notNull().default(0),
    memPctMax: real("mem_pct_max"),
    memSat: integer("mem_sat").notNull().default(0),
    busyMemSat: integer("busy_mem_sat").notNull().default(0),
    memTotalMb: integer("mem_total_mb"),
    swapUsedMaxMb: integer("swap_used_max_mb"),
    swapTotalMb: integer("swap_total_mb"),
    gpuN: integer("gpu_n").notNull().default(0),
    gpuSum: real("gpu_sum").notNull().default(0),
    gpuMax: real("gpu_max"),
    gpuSat: integer("gpu_sat").notNull().default(0),
    busyGpuSat: integer("busy_gpu_sat").notNull().default(0),
    vramPctMax: real("vram_pct_max"),
    vramTotalMb: integer("vram_total_mb"),
    diskFreeMinMb: bigint("disk_free_min_mb", { mode: "number" }),
    diskFreeLastMb: bigint("disk_free_last_mb", { mode: "number" }),
    workingSum: integer("working_sum").notNull().default(0),
    workingMax: integer("working_max").notNull().default(0),
    waitingSum: integer("waiting_sum").notNull().default(0),
    waitingMax: integer("waiting_max").notNull().default(0),
  },
  (table) => [
    primaryKey({ columns: [table.machineId, table.bucketAt] }),
    index("idx_machine_metric_minutes_bucket_at").on(table.bucketAt),
  ],
);

/**
 * Fleet-wide agent totals per minute, from one wall snapshot per ~10 s tick, so peaks and
 * averages are of simultaneous counts (summing per-machine peaks would overstate them).
 */
export const fleetMetricMinutes = pgTable("fleet_metric_minutes", {
  bucketAt: timestamp("bucket_at", { withTimezone: true }).primaryKey(),
  samples: integer("samples").notNull().default(0),
  workingSum: integer("working_sum").notNull().default(0),
  workingMax: integer("working_max").notNull().default(0),
  waitingSum: integer("waiting_sum").notNull().default(0),
  waitingMax: integer("waiting_max").notNull().default(0),
});

/**
 * Weekly usage quota per agent account: the newest reading any observer reported. `account` is
 * the observer's opaque key (a hash of the provider's account id); `label` its email. An account
 * with several weekly quotas (Antigravity) has a row per `pool`; `''` for one with a single quota
 * (null on the wire), so it can be part of the key.
 */
export const accountQuotas = pgTable(
  "account_quotas",
  {
    provider: text("provider").notNull(),
    account: text("account").notNull(),
    pool: text("pool").notNull().default(""),
    label: text("label"),
    plan: text("plan"),
    /** When the plan last changed. Older usage says nothing about the size of the new one. */
    planSince: timestamp("plan_since", { withTimezone: true }),
    /** When the provider itself last named the plan. Null if only a saved login has. */
    planAt: timestamp("plan_at", { withTimezone: true }),
    /** Null until a machine signed in to the account reports a figure. */
    usedPct: real("used_pct"),
    resetsAt: timestamp("resets_at", { withTimezone: true }),
    limits: jsonb("limits").$type<QuotaLimit[]>(),
    extraUsage: jsonb("extra_usage").$type<ExtraUsage>(),
    /** When the provider reported this figure (not when the server heard it). */
    observedAt: timestamp("observed_at", { withTimezone: true }),
    source: text("source").notNull(),
    firstSeenAt: timestamp("first_seen_at", { withTimezone: true }).notNull().defaultNow(),
    /** Last time any observer reported this account. */
    lastSeenAt: timestamp("last_seen_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (table) => [primaryKey({ columns: [table.provider, table.account, table.pool] })],
);

/** Short history by reporting role for pace, resets and collector preference. */
export const quotaSamples = pgTable(
  "quota_samples",
  {
    provider: text("provider").notNull(),
    account: text("account").notNull(),
    role: text("role").$type<ObserverRole>().notNull(),
    observedAt: timestamp("observed_at", { withTimezone: true }).notNull(),
    figure: jsonb("figure").$type<Pick<QuotaReading, "used_pct" | "resets_at" | "limits" | "extra_usage">>().notNull(),
  },
  (table) => [primaryKey({ columns: [table.provider, table.observedAt, table.account, table.role] })],
);

/** Moves the planner asked for, and what came of them. */
export const quotaDecisions = pgTable(
  "quota_decisions",
  {
    provider: text("provider").notNull(),
    /** Null for decisions made before machines were planned one by one. */
    machineId: uuid("machine_id").references(() => machines.id, { onDelete: "cascade" }),
    changedAt: timestamp("changed_at", { withTimezone: true }).notNull(),
    fromAccount: text("from_account"),
    toAccount: text("to_account").notNull(),
    reason: text("reason").notNull(),
    figures: jsonb("figures").notNull(),
    /** Null while the machine has yet to move. */
    outcome: text("outcome").$type<"landed" | "changed" | "failed" | "withdrawn">(),
  },
  (table) => [primaryKey({ columns: [table.provider, table.changedAt] })],
);

export const accountSwitches = pgTable(
  "account_switches",
  {
    machineId: uuid("machine_id").notNull().references(() => machines.id, { onDelete: "cascade" }),
    provider: text("provider").$type<Provider>().notNull(),
    at: timestamp("at", { withTimezone: true }).notNull(),
    fromAccount: text("from_account"),
    toAccount: text("to_account").notNull(),
    reason: text("reason").$type<SwitchReason>().notNull(),
    /** When this server heard of it. `at` is the machine's own clock. */
    receivedAt: timestamp("received_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (table) => [primaryKey({ columns: [table.machineId, table.provider, table.at] })],
);

/** One row per provider. No labels or push endpoints. */
export const quotaEpisodes = pgTable("quota_episodes", {
  provider: text("provider").$type<Provider>().primaryKey(),
  state: jsonb("state").$type<Episode>().notNull(),
  pending: uuid("pending").array().notNull(),
});

/** Health belongs to one collector login. The winning quota figure is shared. */
export const collectorLogins = pgTable(
  "collector_logins",
  {
    provider: text("provider").notNull(),
    account: text("account").notNull(),
    pool: text("pool").notNull().default(""),
    collectorId: uuid("collector_id").notNull().references(() => machines.id, { onDelete: "cascade" }),
    collectorSince: timestamp("collector_since", { withTimezone: true }).notNull(),
    collectedAt: timestamp("collected_at", { withTimezone: true }),
    loginExpiresAt: timestamp("login_expires_at", { withTimezone: true }),
    signedOut: boolean("signed_out").notNull().default(false),
  },
  (table) => [primaryKey({ columns: [table.collectorId, table.provider, table.account, table.pool] })],
);

/** Which account each machine is signed in to, per provider and pool, as of its last snapshot. */
export const machineAccounts = pgTable(
  "machine_accounts",
  {
    machineId: uuid("machine_id")
      .notNull()
      .references(() => machines.id, { onDelete: "cascade" }),
    provider: text("provider").notNull(),
    pool: text("pool").notNull().default(""),
    account: text("account").notNull(),
    seenAt: timestamp("seen_at", { withTimezone: true }).notNull(),
  },
  (table) => [primaryKey({ columns: [table.machineId, table.provider, table.pool] })],
);

/** Quota history: per account (and pool) per minute, the highest figure reported for that minute. */
export const accountQuotaMinutes = pgTable(
  "account_quota_minutes",
  {
    provider: text("provider").notNull(),
    account: text("account").notNull(),
    pool: text("pool").notNull().default(""),
    bucketAt: timestamp("bucket_at", { withTimezone: true }).notNull(),
    usedPctMax: real("used_pct_max").notNull(),
    /** Some window had reached its limit. Null if the reading didn't say. */
    full: boolean("full"),
  },
  (table) => [
    primaryKey({ columns: [table.provider, table.account, table.pool, table.bucketAt] }),
    index("idx_account_quota_minutes_bucket_at").on(table.bucketAt),
  ],
);

/**
 * Per-minute token usage totals per observer installation, provider, account, model and speed tier.
 * Keyed by the observer's stable `installation_id` (sourced from the authenticated registration,
 * never the payload) so re-enrollment to the same server under a new `machine_id` replaces the
 * same rows instead of double counting; `machine_id` records the latest machine that reported it.
 * Observers report absolute totals per dirty bucket via `usage.tokens`, so ingest replaces the
 * row on conflict. `account` is `''` for unattributed rows (e.g. no signed-in account known).
 * `reasoning` is informational (already inside `output`, never billed separately).
 */
export const tokenUsageMinutes = pgTable(
  "token_usage_minutes",
  {
    installationId: text("installation_id").notNull(),
    machineId: uuid("machine_id").notNull(),
    provider: text("provider").notNull(),
    account: text("account").notNull(),
    model: text("model").notNull(),
    speed: text("speed").notNull(),
    bucketAt: timestamp("bucket_at", { withTimezone: true }).notNull(),
    uncachedInput: bigint("uncached_input", { mode: "number" }).notNull().default(0),
    cacheRead: bigint("cache_read", { mode: "number" }).notNull().default(0),
    cacheWrite5m: bigint("cache_write_5m", { mode: "number" }).notNull().default(0),
    cacheWrite1h: bigint("cache_write_1h", { mode: "number" }).notNull().default(0),
    output: bigint("output", { mode: "number" }).notNull().default(0),
    reasoning: bigint("reasoning", { mode: "number" }).notNull().default(0),
    requests: integer("requests").notNull().default(0),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (table) => [
    primaryKey({
      columns: [
        table.installationId,
        table.provider,
        table.account,
        table.model,
        table.speed,
        table.bucketAt,
      ],
    }),
    index("idx_token_usage_minutes_provider_account_bucket_at").on(
      table.provider,
      table.account,
      table.bucketAt,
    ),
  ],
);

/**
 * Per-token API prices (USD) per `(model, speed)` tier (`standard`, `fast`, `ultrafast`) sourced
 * from LiteLLM's public model price table so subscription usage can be valued in API-equivalent
 * dollars. Long-context tiers are out of scope (bucket aggregation loses per-request prompt size).
 */
export const modelPrices = pgTable(
  "model_prices",
  {
    model: text("model").notNull(),
    speed: text("speed").notNull().default("standard"),
    input: numeric("input").notNull(),
    output: numeric("output").notNull(),
    cacheRead: numeric("cache_read").notNull(),
    cacheWrite5m: numeric("cache_write_5m").notNull(),
    cacheWrite1h: numeric("cache_write_1h").notNull(),
    source: text("source").notNull(),
    fetchedAt: timestamp("fetched_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (table) => [primaryKey({ columns: [table.model, table.speed] })],
);
