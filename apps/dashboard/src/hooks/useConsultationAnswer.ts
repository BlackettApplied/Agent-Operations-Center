import type { ConsultationItem } from "@aoc/protocol";
import { useCallback, useEffect, useRef, useState } from "react";
import { type AnswerInput, type AnswerResult, answerBody, answerUrl, classifyAnswerResponse } from "../lib/consultations";

/** How long a conflict or error note stays on a card. */
const NOTE_MS = 10_000;
/** How long an answered or deferred card stays on the wall, marked resolved, after Exchange stored it. */
const RESOLVED_MS = 4_000;

export type AnswerPhase =
  | { phase: "sending" }
  | { phase: "answered"; deferred: boolean }
  | { phase: "conflict"; message: string; revision: number }
  | { phase: "error"; message: string };

export interface ResolvedCard {
  card: ConsultationItem;
  deferred: boolean;
}

/**
 * A conflict or a lost answer, kept until the owner dismisses it. It outlives the card (which a
 * refresh may replace or remove), so a rejected answer is never silent.
 */
export interface ConsultationNotice {
  key: string;
  consultationId: string;
  /** Which question: display id and the question text at the time. */
  label: string;
  question: string;
  message: string;
  at: number;
}

const MAX_NOTICES = 5;

export interface ConsultationAnswers {
  /** Per card id: what happened to the owner's last answer. */
  state: ReadonlyMap<string, AnswerPhase>;
  /** Cards Exchange said are gone (or already answered); hidden until the wall drops them. */
  hidden: ReadonlySet<string>;
  /**
   * Cards Exchange just stored an answer or deferral for. The server drops them from the wall at
   * once; the dashboard keeps a copy for a few seconds, shown as resolved, so the owner sees it land.
   */
  resolved: ReadonlyMap<string, ResolvedCard>;
  notices: readonly ConsultationNotice[];
  dismissNotice: (key: string) => void;
  answer: (card: ConsultationItem, input: AnswerInput) => void;
}

/**
 * Answers from consultation cards, through the AOC's one answer route. The card never shows an
 * answer as accepted until Exchange stored it (200). A 409 shows the conflict and the server
 * re-polls, so the card refreshes; 410 (expired, cancelled) removes the card; anything else
 * keeps the card open with the error.
 */
export function useConsultationAnswer({
  consultations,
  fixtureMode,
  onUnauthorized,
}: {
  consultations: ConsultationItem[];
  fixtureMode: boolean;
  onUnauthorized: () => void;
}): ConsultationAnswers {
  const [state, setState] = useState<ReadonlyMap<string, AnswerPhase>>(() => new Map());
  const [hidden, setHidden] = useState<ReadonlySet<string>>(() => new Set());
  const [resolved, setResolved] = useState<ReadonlyMap<string, ResolvedCard>>(() => new Map());
  const [notices, setNotices] = useState<readonly ConsultationNotice[]>([]);
  const alive = useRef(true);
  const timers = useRef(new Set<number>());

  useEffect(() => {
    alive.current = true;
    const t = timers.current;
    return () => {
      alive.current = false;
      for (const id of t) window.clearTimeout(id);
      t.clear();
    };
  }, []);

  const setPhase = useCallback((id: string, phase: AnswerPhase | null) => {
    if (!alive.current) return;
    setState((prev) => {
      const next = new Map(prev);
      if (phase) next.set(id, phase);
      else next.delete(id);
      return next;
    });
  }, []);

  // Forget local state for cards the wall no longer lists. A conflict note outlives a refreshed
  // card (new revision) until its timer clears it, so the owner sees why the card changed.
  useEffect(() => {
    const ids = new Set(consultations.map((c) => c.id));
    setHidden((prev) => {
      const keep = [...prev].filter((id) => ids.has(id));
      return keep.length === prev.size ? prev : new Set(keep);
    });
    setState((prev) => {
      const gone = [...prev.keys()].filter((id) => !ids.has(id) && prev.get(id)?.phase !== "answered");
      if (gone.length === 0) return prev;
      const next = new Map(prev);
      for (const id of gone) next.delete(id);
      return next;
    });
  }, [consultations]);

  const later = useCallback((fn: () => void, ms: number) => {
    if (!alive.current) return;
    const t = window.setTimeout(() => {
      timers.current.delete(t);
      if (alive.current) fn();
    }, ms);
    timers.current.add(t);
  }, []);

  const clearIf = useCallback(
    (id: string, phase: AnswerPhase["phase"]) =>
      setState((prev) => {
        if (prev.get(id)?.phase !== phase) return prev;
        const next = new Map(prev);
        next.delete(id);
        return next;
      }),
    [],
  );

  const notify = useCallback((card: ConsultationItem, message: string) => {
    if (!alive.current) return;
    const at = Date.now();
    setNotices((prev) =>
      [
        {
          key: `${card.id}:${at}`,
          consultationId: card.id,
          label: card.displayId ?? "Exchange question",
          question: card.question,
          message,
          at,
        },
        ...prev.filter((n) => !(n.consultationId === card.id && n.message === message)),
      ].slice(0, MAX_NOTICES),
    );
  }, []);

  const dismissNotice = useCallback((key: string) => {
    setNotices((prev) => prev.filter((n) => n.key !== key));
  }, []);

  const apply = useCallback(
    (card: ConsultationItem, result: AnswerResult) => {
      switch (result.kind) {
        case "answered":
          setPhase(card.id, { phase: "answered", deferred: result.deferred });
          setResolved((prev) => new Map(prev).set(card.id, { card, deferred: result.deferred }));
          setHidden((prev) => new Set(prev).add(card.id));
          later(() => {
            setResolved((prev) => {
              if (!prev.has(card.id)) return prev;
              const next = new Map(prev);
              next.delete(card.id);
              return next;
            });
            clearIf(card.id, "answered");
          }, RESOLVED_MS);
          return;
        case "gone":
          setHidden((prev) => new Set(prev).add(card.id));
          setPhase(card.id, null);
          notify(card, result.message);
          return;
        case "unauthorized":
          setPhase(card.id, null);
          onUnauthorized();
          return;
        case "conflict":
          setPhase(card.id, { phase: "conflict", message: result.message, revision: card.revision });
          notify(card, result.message);
          later(() => clearIf(card.id, "conflict"), NOTE_MS);
          return;
        case "error":
          setPhase(card.id, { phase: "error", message: result.message });
          later(() => clearIf(card.id, "error"), NOTE_MS);
          return;
      }
    },
    [clearIf, later, notify, onUnauthorized, setPhase],
  );

  const answer = useCallback(
    (card: ConsultationItem, input: AnswerInput) => {
      if (state.get(card.id)?.phase === "sending") return;
      const body = answerBody(input, card.revision);
      if (!body) return;
      setPhase(card.id, { phase: "sending" });
      if (fixtureMode) {
        later(() => apply(card, { kind: "answered", deferred: body.defer }), 400);
        return;
      }
      void fetch(answerUrl(card.id), {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      })
        .then(async (res) => {
          const json = await res.json().catch(() => null);
          apply(card, classifyAnswerResponse(res.status, json));
        })
        .catch(() => apply(card, { kind: "error", message: "Couldn't reach the AOC server" }));
    },
    [apply, fixtureMode, later, setPhase, state],
  );

  return { state, hidden, resolved, notices, dismissNotice, answer };
}
