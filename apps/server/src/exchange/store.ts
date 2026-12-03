/**
 * Open consultations, in server memory only (M6.5). Nothing here is ever written to the AOC
 * database: Exchange owns the state, and a restarted AOC simply polls again.
 *
 * Reachability: every successful poll replaces the whole set (a card missing from the open list
 * is gone). A failed poll keeps the cards but marks them stale, so they stay visible and cannot
 * be answered until Exchange answers again (spec 02 §4, §8).
 *
 * Tombstones: for a while after a card closes (this AOC answered it, Exchange said it is gone, or
 * it left the open list), the store remembers that it closed, how, and at which revision. A
 * second or late answer gets a visible 409 instead of a silent "unknown", and an older open-list
 * response that still lists the id (same or older revision) cannot bring the card back; only a
 * newer revision of that id does. Display state only, in memory, bounded.
 */
import type { ConsultationItem, ExchangeStatus } from "@aoc/protocol";
import { type ExchangeConsultation, LIMITS } from "./client";

interface Held {
  card: ExchangeConsultation;
  firstSeenAt: number;
}

/** How a consultation this AOC was showing closed. */
export type ClosedHow =
  /** This AOC stored the owner's answer (or deferral) in Exchange. */
  | "answered_here"
  | "deferred_here"
  /** It left Exchange's open list (answered elsewhere, expired, cancelled, superseded). */
  | "closed";

export interface Tombstone {
  how: ClosedHow;
  at: number;
  revision: number;
}

/** How long a closed consultation is remembered. */
export const TOMBSTONE_MS = 10 * 60_000;
const MAX_TOMBSTONES = 500;

export type AnswerableCheck =
  | { ok: true; card: ExchangeConsultation }
  | { ok: false; why: "unknown" | "stale" | "expired" }
  | { ok: false; why: "closed"; tombstone: Tombstone };

export class ConsultationStore {
  private cards = new Map<string, Held>();
  private closed = new Map<string, Tombstone>();
  private lastOkAt: number | null = null;
  private unreachableSince: number | null = null;
  private signature = "";

  /** A successful poll. Returns true when anything the wall shows changed. */
  applyList(list: ExchangeConsultation[], now: number): boolean {
    this.prune(now);
    const next = new Map<string, Held>();
    for (const card of list) {
      const tomb = this.closed.get(card.id);
      if (tomb) {
        // A lagging list still showing a closed card: suppressed for the tombstone's lifetime.
        if (card.revision <= tomb.revision) continue;
        // Exchange re-opened it with a newer revision: show it again.
        this.closed.delete(card.id);
      }
      next.set(card.id, { card, firstSeenAt: this.cards.get(card.id)?.firstSeenAt ?? now });
    }
    // A card missing from a complete list closed. (A list at the size cap may be truncated, so a
    // missing card there proves nothing.)
    if (list.length < LIMITS.consultations) {
      for (const [id, held] of this.cards) {
        if (!next.has(id)) this.tombstone(id, "closed", held.card.revision, now);
      }
    }
    this.cards = next;
    this.prune(now);
    const wasUnreachable = this.unreachableSince !== null || this.lastOkAt === null;
    this.lastOkAt = now;
    this.unreachableSince = null;
    return this.bump() || wasUnreachable;
  }

  /** A failed poll. Returns true when this turned the cards stale (or first marked the outage). */
  markFailure(now: number): boolean {
    if (this.unreachableSince !== null) return false;
    this.unreachableSince = now;
    return true;
  }

  /** Exchange stored this AOC's answer, or said the card is gone: drop it and remember how. */
  close(id: string, how: ClosedHow, now: number, revision?: number): boolean {
    const held = this.cards.get(id);
    // The tombstone records the revision the answer was made against. A late decision response
    // must not close a newer revision that polling already picked up.
    const closedRev = revision ?? held?.card.revision ?? this.closed.get(id)?.revision ?? 0;
    const had = Boolean(held && held.card.revision <= closedRev) && this.cards.delete(id);
    this.tombstone(id, how, closedRev, now, true);
    if (had) this.bump();
    return had;
  }

  /** A tombstone that covers this held revision (a newer revision is not covered). */
  private covered(id: string, revision: number, now: number): Tombstone | null {
    const t = this.closedInfo(id, now);
    return t && revision <= t.revision ? t : null;
  }

  /** The tombstone for a closed consultation, while remembered. */
  closedInfo(id: string, now: number): Tombstone | null {
    const t = this.closed.get(id);
    return t && now - t.at < TOMBSTONE_MS ? t : null;
  }

  /** Right before a push: is this exact card (id and revision) still open, answerable and shown? */
  stillOpen(id: string, revision: number, now: number): boolean {
    const held = this.cards.get(id);
    return Boolean(
      held &&
        held.card.revision === revision &&
        held.card.expiresAt > now &&
        this.reachable &&
        !this.covered(id, revision, now),
    );
  }

  get reachable(): boolean {
    return this.lastOkAt !== null && this.unreachableSince === null;
  }

  check(id: string, now: number): AnswerableCheck {
    const held = this.cards.get(id);
    const tomb = held ? this.covered(id, held.card.revision, now) : this.closedInfo(id, now);
    if (tomb) return { ok: false, why: "closed", tombstone: tomb };
    if (!held) return { ok: false, why: "unknown" };
    if (held.card.expiresAt <= now) return { ok: false, why: "expired" };
    if (!this.reachable) return { ok: false, why: "stale" };
    return { ok: true, card: held.card };
  }

  status(): ExchangeStatus {
    return {
      reachable: this.reachable,
      lastOkAt: this.lastOkAt,
      unreachableSince: this.unreachableSince,
    };
  }

  /** The wall's view: unexpired cards, oldest first, stale while Exchange is unreachable. */
  items(now: number): ConsultationItem[] {
    const stale = !this.reachable;
    return [...this.cards.values()]
      .filter((h) => h.card.expiresAt > now && !this.covered(h.card.id, h.card.revision, now))
      .map(({ card, firstSeenAt }): ConsultationItem => {
        const { createdAt, ...rest } = card;
        return { ...rest, since: createdAt ?? firstSeenAt, stale };
      })
      .sort((a, b) => a.since - b.since || a.id.localeCompare(b.id));
  }

  private tombstone(id: string, how: ClosedHow, revision: number, now: number, overwrite = false): void {
    const cur = this.closed.get(id);
    // Keep the more specific record (answered here) over a later "left the list".
    if (cur && !overwrite && cur.how !== "closed") return;
    if (cur) revision = Math.max(revision, cur.revision);
    this.closed.delete(id);
    this.closed.set(id, { how, at: now, revision });
    this.prune(now);
  }

  private prune(now: number): void {
    for (const [id, t] of this.closed) {
      if (now - t.at >= TOMBSTONE_MS || this.closed.size > MAX_TOMBSTONES) this.closed.delete(id);
      else break; // insertion order is time order
    }
  }

  private bump(): boolean {
    const sig = JSON.stringify([...this.cards.values()].map((h) => h.card));
    const changed = sig !== this.signature;
    this.signature = sig;
    return changed;
  }
}
