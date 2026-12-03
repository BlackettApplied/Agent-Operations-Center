/**
 * Wiring for the optional Exchange integration (M6.5): config -> client -> in-memory store ->
 * poller. `getExchange()` is null when Exchange is not configured, and every caller treats null
 * as "behave exactly as before M6.5".
 */
import type { ConsultationItem, ExchangeStatus } from "@aoc/protocol";
import { createExchangeClient, type ExchangeClient } from "./client";
import { type ExchangeConfig, readExchangeConfig } from "./config";
import { ConsultationStore } from "./store";

/** Backoff after consecutive failed polls: pollMs × 2^n, capped. */
export const MAX_BACKOFF_MS = 60_000;

/**
 * Delivers Web Push for open consultations. Called (never awaited) after every successful poll
 * with every open, answerable card; the sink tracks per subscriber what it already delivered, so
 * it only sends what is missing. `stillOpen` is re-checked right before each send.
 */
export type ConsultationPushSink = (
  cards: ConsultationItem[],
  stillOpen: (id: string, revision: number) => boolean,
) => Promise<void>;

export interface PollerOptions {
  pollMs: number;
  now?: () => number;
  onChange?: () => void;
  /** Event-driven pushes: called from the poll that first sees a card open (spec 02 §4, §6). */
  push?: () => ConsultationPushSink | null;
}

/** A consultation's push identity: a re-ask (new id) or a new revision pushes again. */
export const pushKey = (c: { id: string; revision: number }) => `c:${c.id}:${c.revision}`;

export class ExchangePoller {
  private timer: ReturnType<typeof setTimeout> | null = null;
  private running = false;
  private inflight: Promise<void> | null = null;
  private again = false;
  /** The latest push dispatch (tests wait on it; the poll loop never does). */
  private lastPush: Promise<void> = Promise.resolve();
  failures = 0;

  constructor(
    private readonly client: ExchangeClient,
    private readonly store: ConsultationStore,
    private readonly opts: PollerOptions,
  ) {}

  start(): void {
    if (this.running) return;
    this.running = true;
    void this.pollNow();
  }

  stop(): void {
    this.running = false;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
  }

  /** The delay before the next poll: the interval, or the backoff after failures. */
  nextDelayMs(): number {
    if (this.failures === 0) return this.opts.pollMs;
    return Math.min(MAX_BACKOFF_MS, this.opts.pollMs * 2 ** Math.min(this.failures, 10));
  }

  /** Poll now (after an answer, or on start). Concurrent calls share one in-flight poll + one rerun. */
  pollNow(): Promise<void> {
    if (this.inflight) {
      this.again = true;
      return this.inflight;
    }
    if (this.timer) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    this.inflight = (async () => {
      do {
        this.again = false;
        await this.once();
      } while (this.again);
    })().finally(() => {
      this.inflight = null;
      if (this.running) this.timer = setTimeout(() => void this.pollNow(), this.nextDelayMs());
    });
    return this.inflight;
  }

  private async once(): Promise<void> {
    const now = this.opts.now ?? Date.now;
    let list: Awaited<ReturnType<ExchangeClient["listOpenConsultations"]>>;
    try {
      list = await this.client.listOpenConsultations();
    } catch (err) {
      this.failures += 1;
      if (this.store.markFailure(now())) this.opts.onChange?.();
      if (this.failures === 1 || this.failures % 20 === 0) {
        console.warn(`[aoc-server] Exchange poll failed (${(err as Error).message}); cards marked stale`);
      }
      return;
    }
    this.failures = 0;
    if (this.store.applyList(list, now())) this.opts.onChange?.();
    this.dispatchPush(now());
  }

  /**
   * Hand every open, answerable card to the push sink without waiting: a slow or hung push
   * service never delays the next poll or outage detection. Runs only after a successful poll,
   * so nothing is pushed while Exchange is unreachable.
   */
  private dispatchPush(now: number): void {
    const sink = this.opts.push?.() ?? null;
    if (!sink) return;
    const cards = this.store.items(now).filter((c) => !c.stale);
    const clock = this.opts.now ?? Date.now;
    const run = sink(cards, (id, revision) => this.store.stillOpen(id, revision, clock())).catch((err) => {
      console.warn(`[aoc-server] Exchange consultation push failed; retrying next poll (${(err as Error).name})`);
    });
    this.lastPush = run;
  }

  /** Tests: resolves when the latest push dispatch settled. */
  pushSettled(): Promise<void> {
    return this.lastPush;
  }
}

export interface ExchangeService {
  client: ExchangeClient;
  store: ConsultationStore;
  poller: ExchangePoller;
}

export function createExchangeService(
  config: ExchangeConfig,
  deps: {
    fetchFn?: (input: string, init: RequestInit) => Promise<Response>;
    now?: () => number;
    onChange?: () => void;
    push?: ConsultationPushSink;
  } = {},
): ExchangeService {
  const client = createExchangeClient(config, deps.fetchFn);
  const store = new ConsultationStore();
  const poller = new ExchangePoller(client, store, {
    pollMs: config.pollMs,
    now: deps.now,
    onChange: deps.onChange ?? (() => changeListener?.()),
    push: () => deps.push ?? pushSink,
  });
  return { client, store, poller };
}

let service: ExchangeService | null | undefined;
let changeListener: (() => void) | null = null;
let pushSink: ConsultationPushSink | null = null;

/** The configured service, or null when Exchange is off. Built from the environment once. */
export function getExchange(): ExchangeService | null {
  if (service === undefined) {
    const cfg = readExchangeConfig();
    if (!cfg.enabled && cfg.reason) {
      console.warn(`[aoc-server] Exchange integration is off: ${cfg.reason}`);
    }
    service = cfg.enabled ? createExchangeService(cfg.config) : null;
  }
  return service;
}

/** Tests: install a service (or null for "not configured"); `undefined` re-reads the env. */
export function setExchangeForTests(next: ExchangeService | null | undefined): void {
  service?.poller.stop();
  service = next;
}

/** Startup: begin polling (no-op when off). `onChange` re-broadcasts the wall; `push` delivers
 * Web Push for newly seen consultations. */
export function startExchange(onChange: () => void, push?: ConsultationPushSink): boolean {
  changeListener = onChange;
  pushSink = push ?? null;
  const svc = getExchange();
  if (!svc) return false;
  svc.poller.start();
  return true;
}

/** The wall snapshot's Exchange fields: empty (no keys at all) when Exchange is off. */
export function exchangeWallFields(now: number): {
  consultations?: ConsultationItem[];
  exchange?: ExchangeStatus;
} {
  const svc = getExchange();
  if (!svc) return {};
  return { consultations: svc.store.items(now), exchange: svc.store.status() };
}
