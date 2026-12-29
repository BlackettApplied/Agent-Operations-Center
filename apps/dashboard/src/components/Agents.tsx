import type { SessionRow } from "@aoc/protocol";
import { useState } from "react";
import { fmtAge, fmtFinishedAgo, PROVIDER_LABEL } from "../lib/format";
import { ChevronIcon, EyeOffIcon, FinishedIcon, IdleIcon, LastKnownIcon, WorkingIcon } from "./Icons";

const OPEN_KEY = "aoc.agents.open";
/** Leads remembered as open; older ones fall off, so ended sessions don't pile up. */
const OPEN_MAX = 50;

function readOpen(): string[] {
  try {
    const stored: unknown = JSON.parse(window.localStorage.getItem(OPEN_KEY) ?? "[]");
    return Array.isArray(stored) ? stored.filter((v) => typeof v === "string") : [];
  } catch {
    return [];
  }
}

function writeOpen(id: string, open: boolean): void {
  try {
    const rest = readOpen().filter((v) => v !== id);
    window.localStorage.setItem(OPEN_KEY, JSON.stringify(open ? [...rest, id].slice(-OPEN_MAX) : rest));
  } catch {
    // Storage blocked: the choice lasts while the card stays in its section.
  }
}

/** Every session with the runs under it, at any depth. */
export function withAgents(rows: SessionRow[]): SessionRow[] {
  return rows.flatMap((s) => [s, ...withAgents(s.agents ?? [])]);
}

function agentName(s: SessionRow): string {
  return s.label ? `${s.label.project}: ${s.label.task}` : s.topic ?? s.project;
}

function Agent({ agent, lead, depth, boardNow }: { agent: SessionRow; lead: SessionRow; depth: number; boardNow: number }) {
  const lk = agent.freshness === "last_known";
  const fin = agent.state === "finished";
  const working = agent.state === "working";
  const since = fin ? (agent.endedAt ?? agent.stateSince) : working ? (agent.turnStartedAt ?? agent.stateSince) : agent.stateSince;
  const [icon, label] = lk ? [<LastKnownIcon />, "Last known"]
    : fin ? [<FinishedIcon />, "Finished"]
    : working ? [<WorkingIcon />, "Working"]
    : agent.state === "idle" ? [<IdleIcon />, "Idle"]
    : agent.state === "unknown" ? [<EyeOffIcon />, "Not observed"]
    : [<IdleIcon />, "Waiting"];
  // Only what differs from the lead: a worker in its own worktree or branch.
  const place = [
    agent.project !== lead.project && agent.topic ? agent.project : null,
    agent.branch !== lead.branch ? agent.branch : null,
  ].filter(Boolean).join(" · ");
  return (
    <>
      <li className={`agent${lk ? " lk" : fin ? " fin" : working ? " on" : ""}`} style={{ "--depth": depth } as React.CSSProperties}>
        <span className="agent-ic" title={label}>{icon}<span className="sr-only">{label}</span></span>
        <span className="agent-prov">{PROVIDER_LABEL[agent.provider] ?? agent.provider}</span>
        <span className="agent-main">
          <span className="agent-name" title={agentName(agent)}>{agentName(agent)}</span>
          {place && <span className="agent-place">{place}</span>}
          {!fin && agent.activityLabel && <span className="agent-place">{agent.activityLabel}</span>}
        </span>
        <span className="agent-age">{fin ? fmtFinishedAgo((boardNow - since) / 1000) : fmtAge((boardNow - since) / 1000)}</span>
        {agent.lastMessage && <span className="agent-said" title={agent.lastMessage}>{agent.lastMessage}</span>}
      </li>
      {agent.agents?.map((a) => <Agent key={a.sessionId} agent={a} lead={agent} depth={depth + 1} boardNow={boardNow} />)}
    </>
  );
}

/** The headless runs a session started: one line that opens into a list. */
export function Agents({ lead, boardNow }: { lead?: SessionRow; boardNow: number }) {
  const id = lead?.sessionId ?? "";
  const [open, setOpen] = useState(() => readOpen().includes(id));
  if (!lead?.agents?.length) return null;
  const all = withAgents(lead.agents);
  const going = all.filter((a) => a.state !== "finished");
  const done = all.length - going.length;
  const count = [
    going.length > 0 && `${going.length} agent${going.length === 1 ? "" : "s"}`,
    done > 0 && (going.length > 0 ? `${done} finished` : `${done} agent${done === 1 ? "" : "s"} finished`),
  ].filter(Boolean).join(" · ");
  return (
    <div className={`agents${open ? " open" : ""}`}>
      <button
        type="button"
        className="agents-toggle"
        aria-expanded={open}
        title={open ? "Hide agents" : "Show agents"}
        onClick={() => {
          setOpen(!open);
          writeOpen(id, !open);
        }}
      >
        <ChevronIcon />
        <span className="agents-n">{count}</span>
        {!open && going.length > 0 && <span className="agents-names">{going.map(agentName).join("  ·  ")}</span>}
      </button>
      {open && (
        <ul>
          {lead.agents.map((a) => <Agent key={a.sessionId} agent={a} lead={lead} depth={0} boardNow={boardNow} />)}
        </ul>
      )}
    </div>
  );
}
