/**
 * Open consultations, in server memory only (M6.5). Nothing here is ever written to the AOC
 * database: Exchange owns the state, and a restarted AOC simply polls again.
 *
 * Reachability: every successful poll replaces the whole set (a card missing from the open list
 * is gone). A failed poll keeps the cards but marks them stale, so they stay visible and cannot
 * be answered until Exchange answers again (spec 02 §4, §8).
 */
import type { ConsultationItem, ExchangeStatus } from "@aoc/protocol";
import type { ExchangeConsultation } from "./client";

interface Held {
  card: ExchangeConsultation;
  firstSeenAt: number;
}

export type AnswerableCheck =
  | { ok: true; card: ExchangeConsultation }
  | { ok: false; why: "unknown" | "stale" | "expired" };

export class ConsultationStore {
  private cards = new Map<string, Held>();
  private lastOkAt: number | null = null;
  private unreachableSince: number | null = null;
  private signature = "";

  /** A successful poll. Returns true when anything the wall shows changed. */
  applyList(list: ExchangeConsultation[], now: number): boolean {
    const next = new Map<string, Held>();
    for (const card of list) {
      next.set(card.id, { card, firstSeenAt: this.cards.get(card.id)?.firstSeenAt ?? now });
    }
    this.cards = next;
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

  /** After Exchange said the card is gone (expired, cancelled, answered). */
  remove(id: string): boolean {
    const had = this.cards.delete(id);
    if (had) this.bump();
    return had;
  }

  get reachable(): boolean {
    return this.lastOkAt !== null && this.unreachableSince === null;
  }

  check(id: string, now: number): AnswerableCheck {
    const held = this.cards.get(id);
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
      .filter((h) => h.card.expiresAt > now)
      .map(({ card, firstSeenAt }): ConsultationItem => {
        const { createdAt, ...rest } = card;
        return { ...rest, since: createdAt ?? firstSeenAt, stale };
      })
      .sort((a, b) => a.since - b.since || a.id.localeCompare(b.id));
  }

  private bump(): boolean {
    const sig = JSON.stringify([...this.cards.values()].map((h) => h.card));
    const changed = sig !== this.signature;
    this.signature = sig;
    return changed;
  }
}
