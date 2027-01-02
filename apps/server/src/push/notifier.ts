/**
 * Phone notifications (Web Push).
 *
 * The server watches the wall and pushes an alert to every subscribed browser/installed app
 * when something new lands in Needs you, when a machine stops reporting, and (per device,
 * opt-in) when a turn finishes (Your move). Delivery goes through the browser vendor's push
 * service (Apple/Google/Mozilla); payloads are end-to-end encrypted (RFC 8291), so the vendor
 * cannot read them. The server only needs outbound internet; the phone does not need to reach
 * the server to receive an alert.
 */
import type { WallQuota } from "../quota/store";
import type { ConsultationItem, QuotaAlert, WallSnapshot } from "@aoc/protocol";
import { eq, sql as dsql } from "drizzle-orm";
import { generateVapidKeys, sendNotification } from "./webpush";
import { db } from "../db";
import { pushSubscriptions, serverSettings } from "../db/schema";
import { PROVIDER_LABEL, SHORT_LABEL } from "../providers";
import { titleOf } from "../messages/fleet";
import { runtime } from "../state/runtime";
import { buildWallSnapshot } from "../wall/builder";
import { wallBroadcaster } from "../wall/sse";
import { quotaEnabled } from "../quota/config";
import { acknowledge, refreshEpisodes } from "../quota/episodes";

const VAPID_KEY = "vapid";
/** The VAPID contact: the wall's public HTTPS address. Apple rejects every push (403
 * BadJwtToken) when it is not a real https: or mailto: address, e.g. "mailto:x@localhost". */
const VAPID_SUBJECT = (() => {
  const url = process.env.AOC_PUBLIC_URL?.trim();
  if (url && /^(https:\/\/|mailto:)/.test(url) && !/localhost/i.test(url)) return url;
  console.warn(
    "[aoc-server] AOC_PUBLIC_URL is not set to the wall's https:// address; Apple will refuse web push",
  );
  return "mailto:aoc@localhost";
})();
const POLL_MS = 5_000;
/** More new items than this in one pass become a single summary alert. */
const MAX_INDIVIDUAL = 3;
/** Drop a subscription after this many consecutive failed sends. */
const MAX_FAILURES = 5;
const BODY_MAX = 160;

type Category = "needs_you" | "your_move" | "missing" | "quota";

export interface Alert {
  key: string;
  category: Category;
  title: string;
  body: string;
}

interface Vapid {
  publicKey: string;
  privateKey: string;
}

let vapid: Vapid | null = null;

/** Load the VAPID key pair, generating and storing it on first use. */
export async function getVapid(): Promise<Vapid> {
  if (vapid) return vapid;
  const rows = await db.select().from(serverSettings).where(eq(serverSettings.key, VAPID_KEY));
  const stored = rows[0]?.value as Vapid | undefined;
  if (stored?.publicKey && stored?.privateKey) {
    vapid = stored;
  } else {
    const keys = await generateVapidKeys();
    await db
      .insert(serverSettings)
      .values({ key: VAPID_KEY, value: keys })
      .onConflictDoNothing();
    // Another start may have won the race: read back what is stored.
    const again = await db.select().from(serverSettings).where(eq(serverSettings.key, VAPID_KEY));
    vapid = (again[0]?.value as Vapid | undefined) ?? keys;
  }
  return vapid;
}

export interface SubscribeInput {
  endpoint: string;
  keys: { p256dh: string; auth: string };
  yourMove?: boolean;
  missing?: boolean;
  quota?: boolean;
  userAgent?: string | null;
}

export async function saveSubscription(input: SubscribeInput): Promise<void> {
  const values = {
    endpoint: input.endpoint,
    p256dh: input.keys.p256dh,
    auth: input.keys.auth,
    yourMove: input.yourMove ?? false,
    missing: input.missing ?? true,
    quota: input.quota ?? true,
    userAgent: input.userAgent?.slice(0, 300) ?? null,
    failures: 0,
  };
  await db
    .insert(pushSubscriptions)
    .values(values)
    .onConflictDoUpdate({
      target: pushSubscriptions.endpoint,
      set: {
        p256dh: values.p256dh,
        auth: values.auth,
        yourMove: values.yourMove,
        missing: values.missing,
        quota: values.quota,
        userAgent: values.userAgent,
        failures: 0,
      },
    });
  ensureRunning();
}

export async function getSubscription(endpoint: string) {
  const rows = await db
    .select({
      yourMove: pushSubscriptions.yourMove,
      missing: pushSubscriptions.missing,
      quota: pushSubscriptions.quota,
    })
    .from(pushSubscriptions)
    .where(eq(pushSubscriptions.endpoint, endpoint));
  return rows[0] ?? null;
}

export async function removeSubscription(endpoint: string): Promise<void> {
  await db.delete(pushSubscriptions).where(eq(pushSubscriptions.endpoint, endpoint));
}

/** Send a test alert to one subscription. Returns false when the push service refused it. */
export async function sendTest(endpoint: string): Promise<boolean> {
  const rows = await db.select().from(pushSubscriptions).where(eq(pushSubscriptions.endpoint, endpoint));
  const sub = rows[0];
  if (!sub) return false;
  return send(sub, {
    key: `test:${Date.now()}`,
    category: "needs_you",
    title: "AOC notifications are on",
    body: "You'll get an alert here when an agent needs you.",
  });
}

// ---------------------------------------------------------------------------
// Watching the wall
// ---------------------------------------------------------------------------

/** Keys of alertable items seen on the previous pass; null until the first (seeding) pass. */
let seen: Set<string> | null = null;
/** Quota pools currently latched as out, with the reset time of the week they ran out in; null
 *  until the first (seeding) pass. */
let quotaOut: Map<string, number | null> | null = null;
let timer: ReturnType<typeof setInterval> | null = null;
let polling = false;

function clip(text: string, max = BODY_MAX): string {
  const t = text.replace(/\s+/g, " ").trim();
  return t.length > max ? `${t.slice(0, max - 1)}…` : t;
}

/** Everything on the wall right now that could deserve an alert. */
export function alertsFrom(snapshot: WallSnapshot): Alert[] {
  const machineName = new Map(snapshot.machines.map((m) => [m.machineId, m.name]));
  const out: Alert[] = [];
  for (const item of snapshot.attention) {
    if (item.freshness !== "live") continue;
    const machine = machineName.get(item.machineId) ?? "unknown machine";
    const where = `${machine} · ${item.project}`;
    if (item.tier === "needs_you") {
      const what = item.kind === "permission" && item.toolName ? `${item.title}: ${item.toolName}` : item.title;
      out.push({
        key: `a:${item.id}`,
        category: "needs_you",
        title: `Needs you · ${what}`,
        body: clip(item.detail ? `${where} — ${item.detail}` : where),
      });
    } else if (item.tier === "your_move") {
      out.push({
        key: `a:${item.id}`,
        category: "your_move",
        title: `Your move · ${item.project}`,
        body: clip(`${machine} — turn finished`),
      });
    }
  }
  for (const item of snapshot.machineAttention ?? []) {
    if (item.freshness !== "live") continue;
    const machine = machineName.get(item.machineId) ?? "unknown machine";
    out.push({
      key: `m:${item.id}`,
      category: "needs_you",
      title: `Needs you · ${item.title}`,
      body: clip(item.detail ? `${machine} — ${item.detail}` : machine),
    });
  }
  for (const s of snapshot.sessions) {
    if (s.stuckCheckIns === undefined || s.state !== "working" || s.freshness !== "live") continue;
    out.push({
      key: `st:${s.sessionId}`,
      category: "needs_you",
      title: `Needs you · ${titleOf(s)}`,
      body: clip(`${machineName.get(s.machineId) ?? "unknown machine"} · ${s.project} — no progress after ${s.stuckCheckIns} check-ins`),
    });
  }
  // M6.5 Exchange consultations are not sampled here: the Exchange poller pushes them the moment
  // it first sees them open (`pushConsultations`), so a card that opens and closes between two
  // passes of this timer is still pushed, and none is folded into a summary.
  for (const m of snapshot.machines) {
    if (m.connectivity !== "unreachable" || m.offlineSilenced) continue;
    out.push({
      // Keyed by the last heartbeat, so the next drop after it comes back alerts again.
      key: `mm:${m.machineId}:${m.lastHeartbeatAt}`,
      category: "missing",
      title: `Machine missing · ${m.name}`,
      body: "Its observer stopped reporting.",
    });
  }
  return out;
}

/**
 * Which alerts to send this pass, and the new seen set. The first pass (`seen` null, after a
 * restart or a first subscriber) only seeds.
 */
export function selectFresh(
  seen: ReadonlySet<string> | null,
  current: Alert[],
): { fresh: Alert[]; seen: Set<string> } {
  const fresh = seen ? current.filter((a) => !seen.has(a.key)) : [];
  return { fresh, seen: new Set(current.map((a) => a.key)) };
}

/** Usage at or below this re-arms a quota pool after it ran out (ignores 100 -> 99 -> 100 flap). */
const QUOTA_REARM_PCT = 95;

const QUOTA_POOL_LABEL: Record<string, string> = {
  gemini: "Gemini",
  "3p": "Claude + GPT",
};

function fmtResetsIn(ms: number): string {
  const mins = Math.floor(ms / 60_000);
  if (mins < 1) return "<1m";
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) {
    const m = mins % 60;
    return m > 0 ? `${hours}h ${m}m` : `${hours}h`;
  }
  const days = Math.floor(hours / 24);
  const h = hours % 24;
  return h > 0 ? `${days}d ${h}h` : `${days}d`;
}

/**
 * Alerts for agent account pools whose weekly quota just ran out (0% left), and the next set of
 * latched-out pools, each with the reset time of the week it ran out in. The first pass (`out`
 * null, after a restart or a first subscriber) only seeds pools that are already out without
 * alerting. A pool stays latched until its usage drops to <= 95%, the week it ran out in ends
 * (even when the next reading already belongs to a new, nearly used week), or it leaves the wall.
 */
export function quotaOutAlerts(
  quotas: readonly WallQuota[],
  now: number,
  out: ReadonlyMap<string, number | null> | null,
): { alerts: Alert[]; out: Map<string, number | null> } {
  const alerts: Alert[] = [];
  const next = new Map<string, number | null>();
  for (const q of quotas) {
    const month = q.usedPct === null && q.month;
    const { usedPct, resetsAt } = month || q;
    const poolKey = `${q.provider}:${q.account}:${month ? "month" : q.pool ?? ""}`;
    const latchedReset = out?.get(poolKey) ?? null;
    const latched = out !== null && out.has(poolKey) && !(latchedReset !== null && latchedReset <= now);
    const over = resetsAt !== null && resetsAt <= now;
    const isOut = usedPct !== null && usedPct >= 100 && q.observedAt !== null && !over;
    if (isOut) {
      const newlyOut = out !== null && !latched && !next.has(poolKey);
      next.set(poolKey, resetsAt);
      if (newlyOut) {
        const providerLabel = PROVIDER_LABEL[q.provider] ?? q.provider;
        const baseName = q.label ?? `${providerLabel} account`;
        const poolLabel = q.pool ? (QUOTA_POOL_LABEL[q.pool] ?? q.pool) : null;
        const name = poolLabel ? `${baseName} (${poolLabel})` : baseName;
        const resets = resetsAt !== null ? ` · resets in ${fmtResetsIn(resetsAt - now)}` : "";
        alerts.push({
          key: `q:${poolKey}:${now}`,
          category: "quota",
          title: `Quota out · ${name}`,
          body: clip(`${providerLabel} ${month ? "monthly" : "weekly"} quota used up${resets}`),
        });
      }
    } else if (latched && !over && !(usedPct !== null && usedPct <= QUOTA_REARM_PCT)) {
      next.set(poolKey, latchedReset);
    }
  }
  return { alerts, out: next };
}

/** One consultation's alert: the question only, never request content (spec 02 §6). */
export function consultationAlert(c: Pick<ConsultationItem, "id" | "revision" | "question">): Alert {
  return {
    key: `c:${c.id}:${c.revision}`,
    category: "needs_you",
    title: "Needs you · Exchange question",
    body: clip(c.question),
  };
}

export interface ConsultationPushDeps {
  listSubscriptions: () => Promise<SubRow[]>;
  /** Must call `hooks.proceed()` immediately before the transport call (skip when false), and
   * `hooks.accepted()` as soon as the push service accepted it. */
  sendOne: (sub: SubRow, alert: Alert, hooks: SendHooks) => Promise<boolean>;
  /** Application deadline per send; past it the send counts as failed and is retried later. */
  deadlineMs?: number;
}

/** Per-send application deadline (Web Push requests also carry this as their socket timeout). */
export const PUSH_DEADLINE_MS = 10_000;
const MAX_DELIVERED_PER_CARD = 1_000;

class DeadlineError extends Error {
  override name = "DeadlineError";
}

function withDeadline<T>(p: Promise<T>, ms: number): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const deadline = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new DeadlineError(`push send exceeded ${ms} ms`)), ms);
  });
  return Promise.race([p, deadline]).finally(() => clearTimeout(timer));
}

const defaultPushDeps: ConsultationPushDeps = {
  listSubscriptions: () => db.select().from(pushSubscriptions),
  sendOne: (sub, alert, hooks) => send(sub, alert, hooks),
};

export interface ConsultationPusher {
  /** The Exchange poller's push sink (never awaited by the poll loop). */
  offer: (cards: ConsultationItem[], stillOpen: (id: string, revision: number) => boolean) => Promise<void>;
  /** Tests: endpoints that have this card (`c:<id>:<revision>`). */
  deliveredTo: (key: string) => ReadonlySet<string>;
}

/**
 * M6.5: Web Push for Exchange consultations, each its own notification (never a summary).
 *
 * Delivery is tracked per card per subscriber, in memory and bounded (pruned to the open cards on
 * every offer): a send that failed or timed out is retried on the next poll, to that subscriber
 * only. Right before each send the card is re-checked (`stillOpen`), so an answered, closed or
 * re-revised card is never pushed late. A restart forgets deliveries, so a card still open may be
 * pushed once more (spec 02 §4); a new subscriber gets the cards that are open now.
 */
export function createConsultationPusher(deps: ConsultationPushDeps = defaultPushDeps): ConsultationPusher {
  const deadlineMs = deps.deadlineMs ?? PUSH_DEADLINE_MS;
  const delivered = new Map<string, Set<string>>();
  const inFlight = new Set<string>();

  async function offer(cards: ConsultationItem[], stillOpen: (id: string, revision: number) => boolean) {
    const open = new Map(cards.map((c) => [consultationAlert(c).key, c]));
    for (const key of delivered.keys()) if (!open.has(key)) delivered.delete(key);
    if (open.size === 0) return;

    const subs = await deps.listSubscriptions();
    await Promise.all(
      subs.map(async (sub) => {
        for (const [key, card] of open) {
          const got = delivered.get(key);
          const slot = `${key} ${sub.endpoint}`;
          if (got?.has(sub.endpoint) || inFlight.has(slot)) continue;
          if (!stillOpen(card.id, card.revision)) continue;
          inFlight.add(slot);
          let abandoned = false;
          const hooks: SendHooks = {
            // An attempt past its deadline must not send later (a retry may be under way).
            proceed: () => !abandoned && stillOpen(card.id, card.revision),
            accepted: () => {
              const set = delivered.get(key) ?? new Set<string>();
              if (set.size < MAX_DELIVERED_PER_CARD) set.add(sub.endpoint);
              delivered.set(key, set);
            },
          };
          try {
            await withDeadline(deps.sendOne(sub, consultationAlert(card), hooks), deadlineMs);
          } catch (err) {
            abandoned = true;
            if (!(err instanceof DeadlineError)) throw err;
            console.warn(`[aoc-server] Push send timed out after ${deadlineMs} ms; retrying next poll`);
          } finally {
            inFlight.delete(slot);
          }
        }
      }),
    );
  }

  return { offer, deliveredTo: (key) => delivered.get(key) ?? new Set() };
}

export interface EpisodePushDeps {
  sendOne: (sub: SubRow, alert: Alert, hooks: SendHooks) => Promise<boolean>;
  acknowledge: (alert: QuotaAlert, id: string) => Promise<unknown>;
}

/** Each device gets the alert once. A failed send waits longer each time and never affects the
 * other alerts; a failed acknowledgement is retried without sending again. */
export function createEpisodePusher(deps: EpisodePushDeps) {
  const tries = new Map<string, { failed: number; next: number; accepted: boolean }>();
  return async (alert: QuotaAlert, subs: SubRow[], now: number) => {
    await Promise.all(subs.map(async (sub) => {
      const key = `${alert.provider}:${alert.since}:${sub.id}`;
      const t = tries.get(key) ?? { failed: 0, next: 0, accepted: false };
      if (now < t.next) return;
      tries.set(key, t);
      try {
        if (!t.accepted) {
          await deps.sendOne(sub, allOutAlert(alert, now), {
            proceed: quotaEnabled, accepted: () => { t.accepted = true; }, retried: true,
          });
        }
        if (t.accepted) {
          await deps.acknowledge(alert, sub.id);
          tries.delete(key);
          return;
        }
      } catch (err) {
        console.warn(`[quota] Account alert not finished, will retry (${(err as Error).name})`);
      }
      t.next = now + Math.min(60_000 * 2 ** t.failed++, 30 * 60_000);
    }));
  };
}

const pushEpisode = createEpisodePusher({ sendOne: send, acknowledge: (alert, id) => acknowledge(db, alert, id) });

export function allOutAlert(a: QuotaAlert, now: number): Alert {
  const name = clip(a.label ?? a.account.slice(0, 6), 100);
  const reset = a.resetsAt === null ? "· reset time unknown" : `resets in ${fmtResetsIn(a.resetsAt - now)}`;
  const unread = a.unread ? ` · Couldn't read ${a.unread} account${a.unread === 1 ? "" : "s"}` : "";
  const billing = a.billingMachines.length ? `\nExtra usage can bill on: ${clip(a.billingMachines.join(", "), 600)}` : "";
  return {
    key: `all-out:${a.provider}:${a.since}`, category: "quota",
    title: `All ${SHORT_LABEL[a.provider]} accounts are nearly out`,
    body: `${name} ${reset}${unread}${billing}`,
  };
}

async function poll(): Promise<void> {
  if (polling) return;
  polling = true;
  try {
    const subs = await db.select().from(pushSubscriptions);
    const devices = subs.filter(s => s.quota).map(s => s.id);
    const episodes = await db.transaction(tx => refreshEpisodes(tx, new Date(), devices), {
      isolationLevel: "repeatable read",
    }).catch(() => {
      console.error("[quota] Could not evaluate account alerts");
      return { changed: false, deliveries: [] };
    });
    if (episodes.changed) wallBroadcaster.notifyChange();
    if (subs.length === 0) {
      // Nothing to notify; forget state so a new subscriber does not get a backlog.
      seen = null;
      quotaOut = null;
      if (!quotaEnabled()) stop();
      return;
    }
    const snapshot = await buildWallSnapshot(runtime.currentSeq());
    // These have their own delivery record and never enter the summary or startup seed.
    for (const { provider, state, pending } of episodes.deliveries) {
      const alert = snapshot.quotaAlerts?.find(a => a.provider === provider && a.since === state.since);
      if (!alert) continue;
      await pushEpisode(alert, subs.filter(s => pending.includes(s.id)), Date.now());
    }
    const next = selectFresh(seen, alertsFrom(snapshot));
    const quota = quotaOutAlerts(snapshot.quotas ?? [], Date.now(), quotaOut);
    const fresh = [...next.fresh, ...quota.alerts];
    seen = next.seen;
    quotaOut = quota.out;
    if (fresh.length === 0) return;

    await Promise.all(
      subs.map(async (sub) => {
        const wanted = fresh.filter(
          (a) =>
            a.category === "needs_you" ||
            (a.category === "your_move" && sub.yourMove) ||
            (a.category === "missing" && sub.missing) ||
            (a.category === "quota" && sub.quota),
        );
        if (wanted.length === 0) return;
        if (wanted.length > MAX_INDIVIDUAL) {
          const ny = wanted.filter((a) => a.category === "needs_you").length;
          await send(sub, {
            key: `summary:${Date.now()}`,
            category: ny > 0 ? "needs_you" : wanted[0]!.category,
            title: ny > 0 ? `${ny} agent${ny === 1 ? "" : "s"} need you` : `${wanted.length} updates`,
            body: clip(wanted.map((a) => a.title.replace(/^[^·]+· /, "")).join(" · ")),
          });
          return;
        }
        for (const alert of wanted) {
          await send(sub, alert);
        }
      }),
    );
  } catch (err) {
    console.error("[aoc-server] Push notifier pass failed:", err);
  } finally {
    polling = false;
  }
}

type SubRow = typeof pushSubscriptions.$inferSelect;

/** The encrypted payload a phone receives for one alert. */
export function payloadFor(alert: Alert): string {
  return JSON.stringify({ title: alert.title, body: alert.body, tag: alert.key, url: "/" });
}

/** For pushes with their own delivery record: a last check right before the transport call, and a
 * hook that records provider acceptance before any bookkeeping. */
export interface SendHooks {
  proceed: () => boolean;
  accepted: () => void;
  /** Sent again on failure, so one outage must not count as several towards removing the device. */
  retried?: boolean;
}

async function send(sub: SubRow, alert: Alert, hooks?: SendHooks): Promise<boolean> {
  const keys = await getVapid();
  const payload = payloadFor(alert);
  // After every await, immediately before the transport call: the card may have closed, or the
  // caller may have given up on this attempt (deadline) and retried.
  if (hooks && !hooks.proceed()) return false;
  try {
    await sendNotification(
      { endpoint: sub.endpoint, keys: { p256dh: sub.p256dh, auth: sub.auth } },
      payload,
      {
        vapidDetails: { subject: VAPID_SUBJECT, publicKey: keys.publicKey, privateKey: keys.privateKey },
        TTL: 60 * 60,
        urgency: alert.category === "needs_you" ? "high" : "normal",
        timeout: PUSH_DEADLINE_MS,
      },
    );
  } catch (err) {
    const status = (err as { statusCode?: number }).statusCode;
    if (status === 404 || status === 410) {
      // The browser dropped this subscription (app removed, permission revoked).
      await removeSubscription(sub.endpoint);
      console.log("[aoc-server] Removed expired push subscription");
      return false;
    }
    // The push service's own reason (Apple: {"reason":"BadJwtToken"}) says what to fix.
    const reason = String((err as { body?: unknown }).body ?? "").slice(0, 200).trim();
    console.warn(
      `[aoc-server] Push send failed (${status ?? "network"}): ${(err as Error).message}${reason ? ` ${reason}` : ""}`,
    );
    if (hooks?.retried) return false;
    await db
      .update(pushSubscriptions)
      .set({ failures: dsql`${pushSubscriptions.failures} + 1` })
      .where(eq(pushSubscriptions.id, sub.id));
    if (sub.failures + 1 >= MAX_FAILURES) {
      await removeSubscription(sub.endpoint);
      console.log("[aoc-server] Removed push subscription after repeated failures");
    }
    return false;
  }
  // The push service accepted it: record that first, so a bookkeeping failure never causes a resend.
  hooks?.accepted();
  try {
    await db
      .update(pushSubscriptions)
      .set({ lastSentAt: new Date(), failures: 0 })
      .where(eq(pushSubscriptions.id, sub.id));
  } catch (err) {
    console.warn(`[aoc-server] Push bookkeeping failed after a delivered send (${(err as Error).name})`);
  }
  return true;
}

function stop(): void {
  if (timer) {
    clearInterval(timer);
    timer = null;
  }
}

/** Quota episodes also drive the wall when there are no subscribers. */
export function ensureRunning(): void {
  if (timer) return;
  timer = setInterval(() => void poll(), POLL_MS);
  void poll();
}
