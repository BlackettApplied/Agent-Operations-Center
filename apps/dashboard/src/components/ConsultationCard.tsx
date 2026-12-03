import type { ConsultationItem } from "@aoc/protocol";
import { useState } from "react";
import type { AnswerPhase, ConsultationNotice } from "../hooks/useConsultationAnswer";
import { type AnswerInput, candidateSummary, fmtCountdown, fmtHourMinute, GUIDANCE_MAX } from "../lib/consultations";
import { fmtAge } from "../lib/format";
import { CrossIcon, InputIcon, StreamOffIcon, WarnIcon } from "./Icons";

/**
 * Answers Exchange did not take (409 conflict, or the question closed first). Each stays until
 * the owner dismisses it, even after the card itself refreshed or left the wall.
 */
export function ConsultationNotices({
  notices,
  onDismiss,
}: {
  notices: readonly ConsultationNotice[];
  onDismiss: (key: string) => void;
}) {
  if (notices.length === 0) return null;
  return (
    <div className="consult-notices" role="alert">
      {notices.map((n) => (
        <div key={n.key} className="consult-notice">
          <span className="cn-icon">
            <WarnIcon />
          </span>
          <div className="cn-body">
            <span className="cn-head">
              {`${n.label} · your answer at ${fmtHourMinute(n.at)}`}
            </span>
            <span className="cn-msg">{n.message}</span>
            <span className="cn-q">{n.question}</span>
          </div>
          <button type="button" className="cn-x" aria-label="Dismiss" onClick={() => onDismiss(n.key)}>
            <CrossIcon />
          </button>
        </div>
      ))}
    </div>
  );
}

/**
 * A Backplane Exchange consultation in Needs you (M6.5; Exchange spec 02 §4.1): the router's
 * question, why it asks, the candidates with what it observed about them, its recommendation,
 * the options, optional guidance, an answer button and Defer. Answerable without leaving the wall.
 * Per spec 02 §5.2 the owner may pick an option, write guidance alone, or defer (guidance may
 * go with a deferral; a deferral carries no pick). Stale (Exchange unreachable): shown dimmed,
 * not answerable. Resolved: Exchange stored the answer; shown briefly, then it leaves.
 */
export function ConsultationCard({
  card,
  boardNow,
  phase,
  onAnswer,
}: {
  card: ConsultationItem;
  boardNow: number;
  phase: AnswerPhase | undefined;
  onAnswer: (card: ConsultationItem, input: AnswerInput) => void;
}) {
  const [choice, setChoice] = useState<string | null>(null);
  const [guidance, setGuidance] = useState("");

  const left = card.expiresAt - boardNow;
  const sending = phase?.phase === "sending";
  const answered = phase?.phase === "answered";
  const locked = card.stale || sending || answered;
  const chosen = card.options.find((o) => o.key === choice) ?? null;
  const hasGuidance = guidance.trim().length > 0;
  const deferred = answered && phase.deferred;
  const recommended = card.options.find((o) => o.key === card.recommendation) ?? null;
  const headId = `consult-${card.id}-q`;

  return (
    <article
      className={`row ny consult${card.stale ? " stale" : ""}${answered ? " answered" : ""}`}
      data-state={answered ? (deferred ? "deferred" : "answered") : "open"}
      aria-labelledby={headId}
    >
      <span className={`g${card.stale ? "" : " pulse"}`}>
        <InputIcon />
      </span>

      <div className="c-body">
        <header className="c-head">
          <span className="verb">
            Exchange asks
            {card.displayId && <span className="c-id">{card.displayId}</span>}
          </span>
          <span className={`c-timer${left < 60_000 ? " soon" : ""}`} title="Exchange expires the question after this">
            {fmtCountdown(left)}
          </span>
        </header>

        <h3 className="c-q" id={headId}>
          {card.question}
        </h3>

        {(card.requestTitle || card.origin) && (
          <p className="c-req">
            {card.requestTitle && <span className="c-title">{card.requestTitle}</span>}
            {card.origin && <span className="c-origin">{`from ${card.origin}`}</span>}
            {card.requestStatus && <span className="c-status">{card.requestStatus}</span>}
            <span className="c-age">{`asked ${fmtAge((boardNow - card.since) / 1000)} ago`}</span>
          </p>
        )}

        {card.reason && (
          <p className="c-why">
            <span className="c-label">Why you're asked</span>
            {card.reason}
          </p>
        )}

        {card.candidates.length > 0 && (
          <ul className="c-cands" aria-label="Candidates">
            {card.candidates.map((cand) => (
              <li key={`${cand.label}-${cand.optionKey ?? ""}`}>
                <b>{cand.label}</b>
                <span>{candidateSummary(cand)}</span>
              </li>
            ))}
          </ul>
        )}

        {recommended && (
          <p className="c-rec">
            <span className="c-label">Recommendation</span>
            <b>{recommended.label}</b>
            {card.recommendationReason && <span>{card.recommendationReason}</span>}
          </p>
        )}

        {card.options.length === 0 && (
          <p className="c-noopts">No options to pick: answer with guidance, or defer.</p>
        )}

        {card.options.length > 0 && (
        <div className="c-opts" role="radiogroup" aria-label="Options">
          {card.options.map((o) => (
            <button
              key={o.key}
              type="button"
              role="radio"
              aria-checked={choice === o.key}
              className={`c-opt${choice === o.key ? " on" : ""}${o.key === card.recommendation ? " rec" : ""}`}
              disabled={locked}
              onClick={() => setChoice((cur) => (cur === o.key ? null : o.key))}
              title={o.summary ?? undefined}
            >
              <span className="c-opt-label">{o.label}</span>
              {o.key === card.recommendation && <span className="c-opt-rec">recommended</span>}
              {o.summary && <span className="c-opt-detail">{o.summary}</span>}
            </button>
          ))}
        </div>
        )}

        <label className="c-guide">
          <span className="c-label">
            Guidance <i>optional</i>
          </span>
          <textarea
            value={guidance}
            maxLength={GUIDANCE_MAX}
            rows={2}
            disabled={locked}
            placeholder="Anything the router should know for this request (can be sent on its own)"
            onChange={(e) => setGuidance(e.target.value.slice(0, GUIDANCE_MAX))}
          />
          {guidance.length > GUIDANCE_MAX * 0.8 && (
            <span className="c-count">{`${guidance.length}/${GUIDANCE_MAX}`}</span>
          )}
        </label>

        <div className="c-act">
          <button
            type="button"
            className="c-send"
            disabled={locked || (!chosen && !hasGuidance)}
            onClick={() => onAnswer(card, { choice: chosen?.key ?? null, guidance, defer: false })}
          >
            {sending
              ? "Sending…"
              : answered
                ? deferred
                  ? "Deferred"
                  : "Answered"
                : chosen
                  ? `Answer · ${chosen.label}`
                  : hasGuidance
                    ? "Send guidance"
                    : card.options.length === 0
                      ? "Write guidance to answer"
                      : "Pick an option or write guidance"}
          </button>
          {!answered && (
            <button
              type="button"
              className="c-defer"
              disabled={locked}
              title="Not now: the router carries on without your pick (any guidance goes with it)"
              onClick={() => onAnswer(card, { choice: null, guidance, defer: true })}
            >
              Defer
            </button>
          )}
          <span className="c-note" role="status" aria-live="polite">
            {card.stale ? (
              <>
                <StreamOffIcon />
                Exchange unreachable · can't answer until it's back
              </>
            ) : phase?.phase === "conflict" || phase?.phase === "error" ? (
              phase.message
            ) : deferred ? (
              "Deferred. Exchange stored it; the router carries on without your pick."
            ) : answered ? (
              "Exchange stored your answer; the router resumes."
            ) : null}
          </span>
        </div>
      </div>
    </article>
  );
}
