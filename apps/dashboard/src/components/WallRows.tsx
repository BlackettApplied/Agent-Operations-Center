import type {
  AttentionItem,
  CoverageGap,
  Evidence,
  HostApp,
  Machine,
  MachineAttentionItem,
  Provider,
  QuotaAlert,
  SessionRow,
  WallMessage,
} from "@aoc/protocol";
import { Fragment, type MouseEvent as ReactMouseEvent, type ReactNode, useEffect, useRef, useState } from "react";
import {
  fmtAge,
  fmtClock,
  fmtFinishedAgo,
  fmtPrecise,
  fmtRustdeskId,
  formatHostApp,
  ProviderName,
  isValidRustdeskId,
  machineConnectivityLabel,
  OS_LABEL,
  PROVIDER_SHORT_LABEL,
  renderInlineCode,
} from "../lib/format";
import {
  AttentionKindIcon,
  BellOffIcon,
  ChevronIcon,
  ConfirmedIcon,
  ConnectIcon,
  CopyIcon,
  CrossIcon,
  EyeOffIcon,
  FinishedIcon,
  IdleIcon,
  InferredIcon,
  InputIcon,
  LastKnownIcon,
  MachineOffIcon,
  OkIcon,
  TurnDoneIcon,
  WarnIcon,
  WorkingIcon,
} from "./Icons";
import { copyOrShow } from "../lib/clipboard";
import { Agents } from "./Agents";
import { fmtResets, QuotaBars } from "./Quota";
import { ProjectName } from "./Workspaces";

export type ConfKind = "confirmed" | "inferred" | "last_known";

const CONF_LABEL: Record<ConfKind, string> = {
  confirmed: "Confirmed",
  inferred: "Inferred",
  last_known: "Last known",
};

function ConfIcon({ kind }: { kind: ConfKind }) {
  if (kind === "inferred") return <InferredIcon />;
  if (kind === "last_known") return <LastKnownIcon />;
  return <ConfirmedIcon />;
}

export function ConfBadge({ kind, iconOnly = false }: { kind: ConfKind; iconOnly?: boolean }) {
  const label = CONF_LABEL[kind];
  if (iconOnly) {
    return (
      <span className={`conf icon-only ${kind}`} title={label}>
        <ConfIcon kind={kind} />
      </span>
    );
  }
  return (
    <span className={`conf ${kind}`}>
      <ConfIcon kind={kind} />
      {label}
    </span>
  );
}

function joinSegments(parts: Array<ReactNode | null | undefined | false>): ReactNode {
  const valid = parts.filter((p): p is ReactNode => p !== null && p !== undefined && p !== false);
  return valid.map((part, idx) => (
    <Fragment key={idx}>
      {idx > 0 && <span className="sepdot">·</span>}
      {part}
    </Fragment>
  ));
}

function EvidenceList({
  list,
  boardNow,
  clearsOn,
  sep = false,
  lead,
}: {
  list: Evidence[];
  boardNow: number;
  clearsOn?: string | null;
  /** Something precedes the list on its line: open with a separator that hides with the list. */
  sep?: boolean;
  /** Rendered before the clauses, inside the list, so it hides with it. */
  lead?: ReactNode;
}) {
  const clauses: ReactNode[] = [];

  if (clearsOn) {
    clauses.push(<Fragment key="clears-on">{renderInlineCode(clearsOn)}</Fragment>);
  }

  for (let i = 0; i < list.length; i++) {
    const e = list[i];
    if (e.at === null || e.at === undefined) {
      clauses.push(<Fragment key={`ev-${i}`}>{renderInlineCode(e.text)}</Fragment>);
    } else {
      const age = fmtAge((boardNow - e.at) / 1000);
      const suffix = e.atStyle === "duration" ? "" : " ago";
      clauses.push(
        <Fragment key={`ev-${i}`}>
          {renderInlineCode(e.text)} <span>{age}</span>
          {suffix}
        </Fragment>,
      );
    }
  }

  if (clauses.length === 0) return null;

  return (
    <span className="why">
      <span className="why-in">
        {sep && <span className="sepdot why-sep">·</span>}
        {lead}
        {clauses.map((clause, i) => (
          <Fragment key={i}>
            {i > 0 && <span className="sepdot">; </span>}
            {clause}
          </Fragment>
        ))}
      </span>
    </span>
  );
}

export function ConnectButton({
  machine,
  kind,
}: {
  machine: Machine;
  kind: "solid" | "ghost" | "mini" | "panel";
}) {
  if (!isValidRustdeskId(machine.rustdeskId)) return null;
  const formatted = fmtRustdeskId(machine.rustdeskId);
  return (
    <a
      className={`connect ${kind}`}
      href={`rustdesk://${machine.rustdeskId}`}
      title={`Connect to ${machine.name} with RustDesk (${formatted})`}
      aria-label={`Connect to ${machine.name} with RustDesk`}
    >
      {kind !== "mini" && "Connect"}
      <ConnectIcon />
    </a>
  );
}

export function CopyRustdeskButton({
  machine,
  compact = false,
  iconOnly = false,
}: {
  machine: Machine;
  compact?: boolean;
  iconOnly?: boolean;
}) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    };
  }, []);

  if (!isValidRustdeskId(machine.rustdeskId)) return null;
  const id = machine.rustdeskId;

  const handleCopy = () => {
    void copyOrShow(id, "RustDesk ID").then((ok) => {
      if (!ok) return;
      setCopied(true);
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => setCopied(false), 1200);
    });
  };

  return (
    <button
      type="button"
      className={`rdid${compact || iconOnly ? " compact" : ""}`}
      onClick={handleCopy}
      title={`Copy RustDesk ID (${fmtRustdeskId(id)})`}
      aria-label={`${copied ? "Copied" : "Copy"} RustDesk ID for ${machine.name}`}
    >
      {iconOnly ? (
        copied ? <OkIcon /> : <CopyIcon />
      ) : copied ? (
        compact ? "Copied" : "Copied ID"
      ) : compact ? (
        <>
          <CopyIcon />
          <span className="rdid-num">{fmtRustdeskId(id)}</span>
        </>
      ) : (
        <>
          {`RustDesk ${fmtRustdeskId(id)}`}
          <CopyIcon />
        </>
      )}
    </button>
  );
}

function SessionBadges({
  attended,
  hostApp,
  className = "badges",
}: {
  attended?: boolean;
  hostApp?: HostApp | null;
  className?: string;
}) {
  const hostLabel = formatHostApp(hostApp);
  const isHeadless = attended === false;
  if (!isHeadless && !hostLabel) return null;

  return (
    <span className={className}>
      {isHeadless && (
        <span className="badge badge-headless" title="Headless (unattended) run">
          headless
        </span>
      )}
      {hostLabel && (
        <span className="badge badge-host" title={`Host app: ${hostLabel}`}>
          {hostLabel}
        </span>
      )}
    </span>
  );
}

/** The row's state icon, with the weekly quota bars of the machine's accounts beside it. */
function RowHead({
  icon,
  machineId,
  how,
}: {
  icon: ReactNode;
  machineId: string;
  /** How the state is known, on hover; the row itself marks only the exceptions. */
  how?: string;
}) {
  return (
    <span className="g-head">
      <span className="g-ic" title={how}>
        {icon}
      </span>
      <QuotaBars machineId={machineId} />
    </span>
  );
}

/**
 * Under the row's state icon: headless / host app badges, then the provider. On a Working-style
 * or Your move row they live in the left column so the main line keeps its room. On phone that
 * column is narrow, so they hide there and the inline copies in the main line show instead.
 */
function RowTags({
  provider,
  attended,
  hostApp,
}: {
  provider: Provider;
  attended?: boolean;
  hostApp?: HostApp | null;
}) {
  // A headless run has no app window to switch to, so the app it was launched from (a subagent
  // spawned by a VS Code session, say) is noise next to "headless".
  const host = attended === false ? null : formatHostApp(hostApp);
  return (
    <span className="g-tags">
      {attended === false && (
        <span className="badge badge-headless" title="Headless (unattended) run">
          headless
        </span>
      )}
      {host && (
        <span className="badge badge-host" title={`Host app: ${host}`}>
          {host}
        </span>
      )}
      <span className="g-prov"><ProviderName provider={provider} /></span>
    </span>
  );
}

/** The branch on the main line; the provider before it shows only on phone (see RowTags). */
function BranchMeta({ provider, branch }: { provider: Provider; branch: string | null }) {
  return (
    <span className={`meta${branch ? "" : " no-branch"}`}>
      <span className="meta-prov">
        <ProviderName provider={provider} />
        {branch ? " · " : ""}
      </span>
      {branch}
    </span>
  );
}

function MachineName({
  machine,
  onSelectMachine,
  className = "machine",
}: {
  machine: Machine;
  onSelectMachine?: (machineId: string) => void;
  className?: string;
}) {
  if (!onSelectMachine) {
    return <span className={className}>{machine.name}</span>;
  }
  return (
    <button
      type="button"
      className={`${className} machine-btn`}
      onClick={() => onSelectMachine(machine.machineId)}
      title={`Inspect and configure ${machine.name}`}
    >
      {machine.name}
    </button>
  );
}

function ActivityTrace({ activity }: { activity: number[] | null }) {
  if (!activity || activity.length === 0) {
    return <span className="trace none" title="No activity data" />;
  }
  const max = Math.max(4, ...activity);
  const lastIdx = activity.length - 1;
  return (
    <span className="trace" title="Agent events, last 15 min">
      {activity.map((v, i) => (
        <i
          key={i}
          className={i === lastIdx ? "now" : undefined}
          style={{ "--h": (v / max).toFixed(2) } as React.CSSProperties}
        />
      ))}
    </span>
  );
}

export function NeedsYouRow({
  item,
  machine,
  session,
  boardNow,
  onSelectMachine,
}: {
  item: AttentionItem;
  machine: Machine;
  session?: SessionRow;
  boardNow: number;
  onSelectMachine?: (machineId: string) => void;
}) {
  const isLastKnown = item.freshness === "last_known";
  const hasWhy = Boolean(item.clearsOn) || item.evidence.length > 0;
  const confKind: ConfKind = isLastKnown ? "last_known" : item.confidence;

  return (
    <article className={`row ny${isLastKnown ? " lk" : ""}`}>
      <span className={`g${isLastKnown ? "" : " pulse"}`}>
        <AttentionKindIcon kind={item.kind} />
      </span>
      <div className="main">
        <span className="verb">{item.title}</span>
        <ProjectName name={item.project} session={session} />
        <Topic session={session} />
        {session && <SessionBadges attended={session.attended} hostApp={session.hostApp} />}
        {item.alsoOpen > 0 && (
          <span className="also-open" title={`${item.alsoOpen} other open item(s) on this session`}>
            +{item.alsoOpen}
          </span>
        )}
      </div>
      <div className="where">
        <MachineName machine={machine} onSelectMachine={onSelectMachine} />
      </div>
      <div className="age">
        <span>{fmtAge((boardNow - item.since) / 1000)}</span>
      </div>
      <div className="ev">
        {item.detail && <q>{item.detail}</q>}
        {joinSegments([
          confKind !== "confirmed" && <ConfBadge key="conf" kind={confKind} />,
          <span key="src">
            {item.sourceLabel} · <ProviderName provider={item.provider} />{item.branch && ` · ${item.branch}`}
          </span>,
          hasWhy && (
            <EvidenceList
              key="why"
              list={item.evidence}
              boardNow={boardNow}
              clearsOn={item.clearsOn}
            />
          ),
        ])}
      </div>
      <div className="act">
        <ConnectButton machine={machine} kind="solid" />
        <CopyRustdeskButton machine={machine} />
      </div>
      <div className="cap">{isLastKnown ? "last known" : "waiting"}</div>
      <Agents key={session?.sessionId} lead={session} boardNow={boardNow} />
    </article>
  );
}

/**
 * M1: Machine-scoped attention item (`aoc signal` fallback without a resolved session,
 * or M2 signal re-homed from an ended headless run).
 * Rendered as a Needs-you-style row with the machine as the subject, never inventing
 * a session or provider. When the machine is stale/unreachable, receives Last-known treatment.
 */
export function MachineNeedsYouRow({
  item,
  machine,
  boardNow,
  onSelectMachine,
}: {
  item: MachineAttentionItem;
  machine: Machine;
  boardNow: number;
  onSelectMachine?: (machineId: string) => void;
}) {
  const isLastKnown = item.freshness === "last_known";
  const confKind: ConfKind = isLastKnown ? "last_known" : item.confidence;
  const osLabel = OS_LABEL[machine.os] ?? machine.os;

  return (
    <article className={`row ny ny-machine${isLastKnown ? " lk" : ""}`}>
      <span className={`g${isLastKnown ? "" : " pulse"}`}>
        <AttentionKindIcon kind={item.kind} />
      </span>
      <div className="main">
        <span className="verb">{item.title}</span>
        <MachineName machine={machine} onSelectMachine={onSelectMachine} className="proj" />
      </div>
      <div className="where">
        {isLastKnown && (
          <span className="off" title={`${machine.name} is ${machineConnectivityLabel(machine)}`}>
            <MachineOffIcon />
          </span>
        )}
        <span className="machine-scope">Machine signal</span>
      </div>
      <div className="age">
        <span>{fmtAge((boardNow - item.since) / 1000)}</span>
      </div>
      <div className="ev">
        {item.detail && <q>{item.detail}</q>}
        {joinSegments([
          confKind !== "confirmed" && <ConfBadge key="conf" kind={confKind} />,
          <span key="src">{`${item.sourceLabel} · ${osLabel} · machine-scoped`}</span>,
          isLastKnown && (
            <span key="lk-age" className="why">
              {`last report ${fmtAge((boardNow - machine.lastHeartbeatAt) / 1000)} ago`}
            </span>
          ),
          item.clearsOn && (
            <EvidenceList key="why" list={[]} boardNow={boardNow} clearsOn={item.clearsOn} />
          ),
        ])}
      </div>
      <div className="act">
        <ConnectButton machine={machine} kind="solid" />
        <CopyRustdeskButton machine={machine} />
      </div>
      <div className="cap">{isLastKnown ? "last known" : "waiting"}</div>
    </article>
  );
}

/** Hover text for a session's topic: the latest ask and what the agent last said. */
function contextTip(session?: SessionRow): string | undefined {
  if (!session) return undefined;
  const lines = [
    session.label && `${session.label.project}: ${session.label.task}`,
    session.topic && (session.label ? `Thread: ${session.topic}` : session.topic),
    session.lastPrompt && `Asked: ${session.lastPrompt}`,
    session.lastMessage && `Said: ${session.lastMessage}`,
  ].filter(Boolean);
  return lines.length > 0 ? lines.join("\n") : undefined;
}

/**
 * The agent's latest message (mid-turn text included) and, inline, how long ago it wrote it.
 * `at` is null from observers that predate `lastMessageAt`; then the message stands alone.
 * `prev` dims a message written before the current turn began: old news, not the plan now.
 */
function Said({
  text,
  at,
  boardNow,
  prev = false,
}: {
  text: string;
  at?: number | null;
  boardNow: number;
  prev?: boolean;
}) {
  return (
    <span className={`said${prev ? " prev" : ""}`} title={text}>
      <q>{text}</q>
      {at !== null && at !== undefined && <SaidAge at={at} boardNow={boardNow} />}
    </span>
  );
}

/**
 * How long a Working row's agent may stay silent before its message age pulses amber. A lead
 * waiting on a hung shell or subagent still reads as Working; this is the hint to go look.
 */
const QUIET_WORKING_MS = 90 * 60_000;

function SaidAge({ at, boardNow, quiet = false }: { at: number; boardNow: number; quiet?: boolean }) {
  return (
    <span
      className={`said-age${quiet ? " quiet" : ""}`}
      title={
        quiet
          ? "Working, but the agent hasn't written anything for over 90 minutes: it may be stuck"
          : "When the agent wrote this message"
      }
    >
      {`${fmtAge((boardNow - at) / 1000)} ago`}
    </span>
  );
}

/**
 * What the session is about, next to the project: the agent's own label, else its title, else its
 * first prompt. Titles go stale, so the label wins; the tooltip keeps the title for finding the thread.
 */
function Topic({ session }: { session?: SessionRow }) {
  if (!session?.topic && !session?.label) return null;
  return (
    <span className="topic" title={contextTip(session)}>
      {session.label ? <><b>{session.label.project}</b>{` ${session.label.task}`}</> : session.topic}
    </span>
  );
}

/** How long a tap-armed dismiss waits for the confirming tap. */
const DISMISS_ARM_MS = 4_000;

/**
 * Pointer types whose activation arms first: a finger or stylus tap has no hover preview of what
 * the cell does (the media query only describes the primary input, not this activation).
 */
const ARM_FIRST_POINTERS = new Set(["touch", "pen"]);

/**
 * The Your move row's left cell (state icon, quota bars, host app, provider) doubles as its
 * dismiss control. The activation's own modality decides: a mouse click (hover showed
 * "Dismiss") or Enter/Space dismisses at once; a touch or pen tap arms it ("Dismiss?") and a
 * second tap within 4 s confirms. It disarms after that or on a tap anywhere else.
 */
function DismissCell({
  project,
  title,
  failed,
  onDismiss,
  children,
}: {
  project: string;
  title: string;
  failed: boolean;
  onDismiss: () => void;
  children: ReactNode;
}) {
  const [armed, setArmed] = useState(false);
  const ref = useRef<HTMLButtonElement | null>(null);
  /** pointerType of the pointerdown that leads to the next click ("" = none). */
  const downType = useRef("");

  useEffect(() => {
    if (!armed) return;
    const timer = window.setTimeout(() => setArmed(false), DISMISS_ARM_MS);
    const away = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) setArmed(false);
    };
    document.addEventListener("pointerdown", away, true);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener("pointerdown", away, true);
    };
  }, [armed]);

  const handleClick = (e: ReactMouseEvent<HTMLButtonElement>) => {
    const recorded = downType.current;
    downType.current = "";
    // Enter/Space (and other synthetic clicks) report detail 0 and have no pointerdown.
    const keyboard = e.detail === 0;
    const native = (e.nativeEvent as Partial<PointerEvent>).pointerType;
    const type = keyboard ? "" : recorded || native || "";
    if (ARM_FIRST_POINTERS.has(type) && !armed) {
      setArmed(true);
      return;
    }
    setArmed(false);
    onDismiss();
  };

  return (
    <button
      ref={ref}
      type="button"
      className={`g g-dismiss${armed ? " armed" : ""}${failed ? " failed" : ""}`}
      onPointerDown={(e) => {
        downType.current = e.pointerType;
      }}
      onPointerCancel={() => {
        downType.current = "";
      }}
      onClick={handleClick}
      aria-label={`Dismiss: ${project}`}
      title={title}
    >
      {children}
      <span className="g-act" aria-hidden="true">
        {failed ? (
          <>
            <span>Couldn't dismiss</span>
            <WarnIcon />
          </>
        ) : (
          <>
            <span>{armed ? "Dismiss?" : "Dismiss"}</span>
            <CrossIcon />
          </>
        )}
      </span>
      <span className="sr-only" role="status">
        {failed ? `Couldn't dismiss ${project}` : armed ? "Tap again to dismiss" : ""}
      </span>
    </button>
  );
}

export function YourMoveRow({
  item,
  machine,
  session,
  boardNow,
  onSelectMachine,
  dismissing = false,
  dismissFailed = false,
  onDismiss,
}: {
  item: AttentionItem;
  machine: Machine;
  session?: SessionRow;
  boardNow: number;
  onSelectMachine?: (machineId: string) => void;
  /** Dismissed: fading out until it leaves the list. */
  dismissing?: boolean;
  /** The dismiss request just failed: the row is back, with a brief error in its cell. */
  dismissFailed?: boolean;
  onDismiss?: (attentionId: string) => void;
}) {
  const isLastKnown = item.freshness === "last_known";
  const confKind: ConfKind = isLastKnown ? "last_known" : item.confidence;
  const how = `${CONF_LABEL[confKind]}: ${item.sourceLabel}`;
  const head = (
    <>
      {/* The cell is the dismiss button, so "how we know" moves into its tooltip. */}
      <RowHead
        icon={<TurnDoneIcon />}
        machineId={item.machineId}
        how={onDismiss ? undefined : how}
      />
      <RowTags provider={item.provider} attended={session?.attended} hostApp={session?.hostApp} />
    </>
  );

  return (
    // Every Your move item is a finished turn, so the row has no "Turn finished" verb (the
    // tier header says it); screen readers still hear it.
    <article
      className={`row ym${isLastKnown ? " lk" : ""}${dismissing ? " dismissing" : ""}`}
      aria-label={`${item.title}: ${item.project}`}
    >
      {onDismiss ? (
        <DismissCell
          project={item.project}
          title={`Dismiss: ${item.project} moves to Idle\n${how}`}
          failed={dismissFailed}
          onDismiss={() => onDismiss(item.id)}
        >
          {head}
        </DismissCell>
      ) : (
        <span className="g">{head}</span>
      )}
      <div className="main">
        <ProjectName name={item.project} session={session} />
        <Topic session={session} />
        {session && (
          <SessionBadges
            attended={session.attended}
            hostApp={session.hostApp}
            className="badges badges-inline"
          />
        )}
        <BranchMeta provider={item.provider} branch={item.branch} />
        {session?.activityLabel && <span className="fact bg-work">{session.activityLabel}</span>}
        {item.alsoOpen > 0 && (
          <span className="also-open" title={`${item.alsoOpen} other open item(s) on this session`}>
            +{item.alsoOpen}
          </span>
        )}
        <span className="state">
          {isLastKnown && <ConfBadge kind="last_known" />}
          <EvidenceList list={item.evidence} boardNow={boardNow} sep={isLastKnown} />
        </span>
      </div>
      <div className="where">
        <MachineName machine={machine} onSelectMachine={onSelectMachine} />
      </div>
      <div className="btns">
        <ConnectButton machine={machine} kind="mini" />
        <CopyRustdeskButton machine={machine} compact />
      </div>
      <div className="age">
        <span>{fmtAge((boardNow - item.since) / 1000)}</span>
      </div>
      {/* The reply that ended the turn is the second line. Its age shows only when it differs
          from the row's own (the turn's end), e.g. a progress note written well before. */}
      <div className="ev">
        {session?.lastMessage && (
          <Said
            text={session.lastMessage}
            at={
              session.lastMessageAt !== null && Math.abs(session.lastMessageAt - item.since) >= 60_000
                ? session.lastMessageAt
                : null
            }
            boardNow={boardNow}
          />
        )}
      </div>
      <div className="cap">{isLastKnown ? "last known" : "waiting"}</div>
      <Agents key={session?.sessionId} lead={session} boardNow={boardNow} />
    </article>
  );
}

export function SessionRowView({
  session,
  machine,
  gap,
  boardNow,
  onSelectMachine,
}: {
  session: SessionRow;
  machine: Machine;
  gap: CoverageGap | undefined;
  boardNow: number;
  onSelectMachine?: (machineId: string) => void;
}) {
  const lk = session.freshness === "last_known";
  const unk = !lk && session.state === "unknown";
  const idle = !lk && session.state === "idle";
  const fin = !lk && session.state === "finished";

  let lead: ReactNode = null;
  if (lk) {
    lead = <ConfBadge kind="last_known" />;
  } else if (gap) {
    lead = (
      <span className="gap">
        <WarnIcon />
        {gap.text}
      </span>
    );
  } else if (session.confidence === "inferred") {
    lead = <ConfBadge kind="inferred" />;
  }

  // The background label sits in the main line; drop its duplicate from the evidence line.
  const evidence = session.activityLabel
    ? session.evidence.filter((e) => e.code !== "background")
    : session.evidence;

  const plain = !lead && !fin;
  const endedTs = session.endedAt ?? session.stateSince;
  const ageTs = lk
    ? (session.lastReportedAt ?? machine.lastHeartbeatAt ?? session.stateSince)
    : fin
      ? endedTs
      : unk || idle
        ? session.stateSince
        : (session.turnStartedAt ?? session.stateSince);
  // Working with no turn open: the lead is waiting on agents/subagents it started.
  const bgBusy = session.state === "working" && session.turnStartedAt === null;
  // What the agent last said, mid-turn included: on a Working row it is the status report
  // (launching a big run, ready to playtest, off on a tangent), with how long ago it was said.
  // An Idle or Finished row usually went quiet right after its last message, so there the
  // message's age is left off when it would only repeat the row's own.
  const saidAt = session.lastMessageAt;
  const saidAgeRepeatsRow =
    (idle || fin) && saidAt !== null && Math.abs(saidAt - ageTs) < 60_000;
  // Written before the turn now running began: still shown, but dimmed as old news.
  const saidPrev =
    !lk &&
    session.state === "working" &&
    session.turnStartedAt !== null &&
    saidAt !== null &&
    saidAt < session.turnStartedAt;
  const said = session.lastMessage ? (
    <Said key="said" text={session.lastMessage} boardNow={boardNow} prev={saidPrev} />
  ) : null;
  // Working yet silent for a long while (counted from the later of the last message and the
  // turn's start, so a fresh prompt after old news doesn't trip it): often a hung shell or agent.
  const quiet =
    !lk &&
    session.state === "working" &&
    saidAt !== null &&
    boardNow - Math.max(saidAt, session.turnStartedAt ?? 0) >= QUIET_WORKING_MS;
  // The message's age has its own place at the right end, beside the state label.
  const saidAge =
    session.lastMessage && saidAt !== null && !saidAgeRepeatsRow ? (
      <SaidAge at={saidAt} boardNow={boardNow} quiet={quiet} />
    ) : null;
  // Confirmed is the unmarked default: the last-event age that vouched for it moves to the
  // state icon's tooltip, and the line keeps only what the agent is doing.
  const lastEvent = evidence.find((e) => e.code === "last_agent_event");
  const doing = evidence.filter((e) => e.code !== "last_agent_event");
  const how = lk
    ? `${CONF_LABEL.last_known}: ${machine.name} is ${machineConnectivityLabel(machine)}`
    : [
        CONF_LABEL[session.confidence === "inferred" ? "inferred" : "confirmed"],
        lastEvent?.at != null ? `last agent event ${fmtAge((boardNow - lastEvent.at) / 1000)} ago` : null,
      ]
        .filter(Boolean)
        .join(": ");
  const cap = lk
    ? "unseen"
    : fin
      ? "finished"
      : unk
        ? "no events"
        : idle
          ? "idle"
          : bgBusy
            ? "background"
            : "turn";

  const classes = [
    "row",
    "wk",
    lk ? "lk" : "",
    fin ? "fin" : "",
    unk ? "unk" : "",
    idle ? "idle" : "",
    // Rows whose evidence is the explanation (stale, unobserved, inferred, coverage gap)
    // never let the message squeeze it out.
    lk || unk || gap || session.confidence === "inferred" ? "keep-why" : "",
  ]
    .filter(Boolean)
    .join(" ");

  // How we know (Confirmed and its evidence, Last known, a coverage gap, Inferred) sits at the end
  // of the main line, so the second line belongs to the message.
  const state = fin ? (
    <span className="state">
      <span className="fin-ago">{fmtFinishedAgo((boardNow - endedTs) / 1000)}</span>
      <EvidenceList list={doing} boardNow={boardNow} sep />
    </span>
  ) : plain ? (
    <span className="state">
      <EvidenceList list={doing} boardNow={boardNow} />
    </span>
  ) : (
    <span className="state">
      {lead}
      <EvidenceList list={evidence} boardNow={boardNow} sep />
    </span>
  );

  return (
    <article className={classes}>
      <span className="g">
        <RowHead
          icon={
            lk ? <LastKnownIcon /> : fin ? <FinishedIcon /> : unk ? <EyeOffIcon /> : idle ? <IdleIcon /> : <WorkingIcon />
          }
          machineId={session.machineId}
          how={how}
        />
        <RowTags provider={session.provider} attended={session.attended} hostApp={session.hostApp} />
      </span>
      <div className="main">
        <ProjectName name={session.project} session={session} />
        <Topic session={session} />
        <SessionBadges
          attended={session.attended}
          hostApp={session.hostApp}
          className="badges badges-inline"
        />
        <BranchMeta provider={session.provider} branch={session.branch} />
        {session.facts.map((f, idx) => (
          <span key={`${f.code}-${idx}`} className={`fact conf ${f.confidence}`}>
            <ConfIcon kind={f.confidence} />
            {f.text} <span>{fmtAge((boardNow - f.since) / 1000)}</span>
          </span>
        ))}
        {!fin && session.activityLabel && (
          <span className="fact bg-work">{session.activityLabel}</span>
        )}
        {!lk && session.state === "working" && session.stuckCheckIns !== undefined && (
          <span className="fact stuck" title="Nothing has moved for hours, through several check-ins from AOC. Go and look.">
            <WarnIcon />
            {`no progress after ${session.stuckCheckIns} check-ins`}
          </span>
        )}
        {state}
      </div>
      <div className="tr">{!fin && <ActivityTrace activity={session.activity} />}</div>
      <div className="where">
        {lk && (
          <span className="off" title={`${machine.name} is ${machineConnectivityLabel(machine)}`}>
            <MachineOffIcon />
          </span>
        )}
        <MachineName machine={machine} onSelectMachine={onSelectMachine} />
      </div>
      <div className="btns">
        <ConnectButton machine={machine} kind="mini" />
        <CopyRustdeskButton machine={machine} compact />
      </div>
      <div className="age">
        <span>{fmtAge((boardNow - ageTs) / 1000)}</span>
      </div>
      {/* The message and its age share the second grid row. */}
      <div className="ev">{said}</div>
      <div className="act">{saidAge}</div>
      <div className="cap">{cap}</div>
      <Agents key={session?.sessionId} lead={session} boardNow={boardNow} />
    </article>
  );
}

const MESSAGE_FROM: Record<WallMessage["kind"], string> = {
  agent: "Agent",
  disk: "AOC · low disk",
  memory: "AOC · low memory",
  check_in: "AOC · check-in",
};

/** One message AOC put, or is putting, in an agent's inbox. */
export function MessageRow({ message: m, boardNow }: { message: WallMessage; boardNow: number }) {
  const from = m.kind === "agent" ? m.from ?? m.fromMachine ?? MESSAGE_FROM.agent : MESSAGE_FROM[m.kind];
  return (
    <article className={`row wk msg ${m.status}`}>
      <span className="g">
        {m.status === "failed" ? <WarnIcon /> : <InputIcon />}
      </span>
      <div className="main">
        <span className="msg-from" title={m.fromMachine ? `${from} on ${m.fromMachine}` : from}>{from}</span>
        <span className="msg-to" title={`${m.to} on ${m.toMachine}`}>{`→ ${m.to}`}</span>
      </div>
      <div className="where">
        <span className="machine">{m.toMachine}</span>
      </div>
      <div className="age">
        <span>{fmtAge((boardNow - m.at) / 1000)}</span>
      </div>
      <div className="ev">
        <Said text={m.text} boardNow={boardNow} />
      </div>
      <div className="act">{m.error && <span className="msg-error" title={m.error}>{m.error}</span>}</div>
      <div className="cap">{m.status === "queued" ? "on its way" : m.status}</div>
    </article>
  );
}

export function QuotaAlertRow({ alert, now }: { alert: QuotaAlert; now: number }) {
  const provider = PROVIDER_SHORT_LABEL[alert.provider];
  return (
    <article className="row mm quota-alert">
      <span className="g"><WarnIcon /></span>
      <div>
        <div className="verb">All {provider} accounts are nearly out</div>
        <div>
          {alert.label ?? alert.account.slice(0, 6)} {fmtResets(alert.resetsAt, now) ?? "· reset time unknown"}
          {alert.unread > 0 && ` · Couldn't read ${alert.unread} account${alert.unread === 1 ? "" : "s"}`}
        </div>
        {alert.billingMachines.length > 0 && <div>Extra usage can bill on: {alert.billingMachines.join(", ")}</div>}
      </div>
    </article>
  );
}

export function MachineMissingRow({
  machine,
  sessionCount,
  boardNow,
  onSelectMachine,
}: {
  machine: Machine;
  sessionCount: number;
  boardNow: number;
  onSelectMachine?: (machineId: string) => void;
}) {
  return (
    <article className="row mm">
      <span className="g pulse">
        <MachineOffIcon />
      </span>
      <div className="main">
        <span className="verb">{machine.connectivity === "stale" ? "Stale" : "Unreachable"}</span>
        <MachineName machine={machine} onSelectMachine={onSelectMachine} className="proj" />
      </div>
      <div className="where">
        <span className="machine">
          {`${sessionCount} agent${sessionCount === 1 ? "" : "s"} unseen`}
        </span>
      </div>
      <div className="age">
        <span>{fmtAge((boardNow - machine.lastHeartbeatAt) / 1000)}</span>
      </div>
      <div className="ev">
        {joinSegments([
          <span key="hb">
            {`last heartbeat ${fmtClock(machine.lastHeartbeatAt)} · ${OS_LABEL[machine.os] ?? machine.os}`}
          </span>,
          <span key="why" className="why">
            asleep, offline, or the observer stopped; its agents may still be running
          </span>,
        ])}
      </div>
      <div className="act">
        <ConnectButton machine={machine} kind="solid" />
        <CopyRustdeskButton machine={machine} />
      </div>
      <div className="cap">no heartbeat</div>
    </article>
  );
}

export function HeartbeatRail({
  machines,
  boardNow,
  onSelectMachine,
}: {
  machines: Machine[];
  boardNow: number;
  onSelectMachine?: (machineId: string) => void;
}) {
  return (
    <span className="rail">
      <span className="lbl">heartbeats</span>
      {machines.map((m) =>
        m.connectivity === "online" ? (
          <button
            key={m.machineId}
            type="button"
            className="m"
            onClick={() => onSelectMachine?.(m.machineId)}
            title={`Inspect ${m.name}`}
          >
            <OkIcon />
            <b>{m.name}</b>
            <span>{fmtAge((boardNow - m.lastHeartbeatAt) / 1000)}</span>
          </button>
        ) : (
          <button
            key={m.machineId}
            type="button"
            className={`m ${m.offlineSilenced ? "asleep" : "bad"}`}
            onClick={() => onSelectMachine?.(m.machineId)}
            title={`Inspect ${m.name}`}
          >
            {m.offlineSilenced ? <BellOffIcon /> : <CrossIcon />}
            <b>{m.name}</b>
            {`${machineConnectivityLabel(m)} ${fmtPrecise((boardNow - m.lastHeartbeatAt) / 1000)}`}
          </button>
        ),
      )}
    </span>
  );
}

export function TierSection({
  className,
  icon,
  label,
  count,
  hint,
  extra,
  summary,
  newCount = 0,
  keepMounted = false,
  collapsed,
  onToggle,
  children,
}: {
  className: string;
  icon: ReactNode;
  label: string;
  count?: string | number | null;
  hint?: string;
  /** Beside the header, outside its button, so it may hold buttons of its own. */
  extra?: ReactNode;
  /** Takes the hint's place while collapsed: what the hidden rows are about. */
  summary?: string;
  /** While collapsed: how many of the hidden rows came up since. */
  newCount?: number;
  /** Hide the rows (index.css) instead of removing them, so a half-typed answer survives. */
  keepMounted?: boolean;
  /** The rows are hidden; the header (and count) stays. */
  collapsed: boolean;
  onToggle: () => void;
  children: ReactNode;
}) {
  const note = collapsed && summary ? summary : hint;
  return (
    <section className={`tier ${className}${collapsed ? " collapsed" : ""}`}>
      <h2>
        <button
          type="button"
          className="tier-toggle"
          aria-expanded={!collapsed}
          title={collapsed ? `Show ${label}` : `Hide ${label}`}
          onClick={onToggle}
        >
          {icon}
          <span>{label}</span>
          {count !== undefined && count !== null && <span className="n">{count}</span>}
          <span className="chev">
            <ChevronIcon />
          </span>
          {collapsed && newCount > 0 && <span className="fresh">{`${newCount} new`}</span>}
          {!extra && note && <span className={note === hint ? "hint" : "hint names"}>{note}</span>}
        </button>
        {extra}
      </h2>
      {(!collapsed || keepMounted) && children}
    </section>
  );
}
