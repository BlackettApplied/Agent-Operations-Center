import type { SessionRow } from "@aoc/protocol";
import { createContext, Fragment, type ReactNode, useContext, useEffect, useRef, useState } from "react";

interface NameRow { kind: "org" | "folder"; key: string; name: string }

/** Opens the workspace menu for a row's folder. Null where there is no menu (the login page, tests). */
export const WorkspaceMenuContext = createContext<((session: SessionRow) => void) | null>(null);

export const NO_WORKSPACE = "No workspace";

/** Rows under their workspace, alphabetical so they keep their place, then by project. `inOrder` keeps the order given. */
export function byWorkspace<T>(rows: readonly T[], sessionOf: (row: T) => SessionRow | undefined, inOrder = false): { name: string; rows: T[] }[] {
  const groups = new Map<string, { name: string; rows: T[] }>();
  for (const row of rows) {
    const name = sessionOf(row)?.workspace ?? NO_WORKSPACE;
    const key = name.toLowerCase();
    const group = groups.get(key) ?? { name, rows: [] };
    group.rows.push(row);
    groups.set(key, group);
  }
  if (inOrder) return [...groups.values()];
  const project = (row: T) => sessionOf(row)?.label?.project.toLowerCase();
  for (const g of groups.values()) {
    // Threads of one project sit together, where its first one was.
    const order = [...new Set(g.rows.map(project))];
    const first = (row: T) => project(row) === undefined ? -1 : order.indexOf(project(row));
    const labelled = g.rows.filter((r) => project(r) !== undefined).sort((a, b) => first(a) - first(b));
    g.rows = [...labelled, ...g.rows.filter((r) => project(r) === undefined)];
  }
  return [...groups.values()].sort((a, b) =>
    Number(a.name === NO_WORKSPACE) - Number(b.name === NO_WORKSPACE) || a.name.localeCompare(b.name));
}

/** A section's rows, with a small heading per workspace once there is more than one. */
export function WorkspaceRows<T>({ rows, sessionOf, inOrder, children }: {
  rows: readonly T[];
  inOrder?: boolean;
  sessionOf: (row: T) => SessionRow | undefined;
  children: (row: T) => ReactNode;
}) {
  const groups = byWorkspace(rows, sessionOf, inOrder);
  return groups.map((g) => (
    <Fragment key={g.name}>
      {groups.length > 1 && <h3 className={`ws-head${g.name === NO_WORKSPACE ? " none" : ""}`}>{g.name}</h3>}
      {g.rows.map(children)}
    </Fragment>
  ));
}

/** The folder a row works in. Click it to choose the folder's workspace. */
export function ProjectName({ name, session }: { name: string; session?: SessionRow }) {
  const open = useContext(WorkspaceMenuContext);
  if (!open || !session) return <span className="proj">{name}</span>;
  return (
    <button type="button" className="proj" onClick={() => open(session)}
      title={`Workspace: ${session.workspace ?? "none"}. Click to change it.`}>
      {name}
    </button>
  );
}

export function WorkspaceMenu({ session, inUse, fixture, onClose, onUnauthorized }: {
  session: SessionRow;
  /** Workspaces on the wall now. */
  inUse: string[];
  fixture: boolean;
  onClose: () => void;
  onUnauthorized: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [saved, setSaved] = useState<NameRow[] | null>(fixture ? [] : null);
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const folder = session.project, org = session.org;

  useEffect(() => {
    dialog.current?.showModal();
    if (fixture) return;
    let gone = false;
    fetch("/api/v1/admin/workspaces", { credentials: "same-origin" }).then(async (res) => {
      if (gone) return;
      if (res.status === 401) return onUnauthorized();
      if (!res.ok) throw new Error();
      const body = (await res.json()) as { names: NameRow[] };
      if (!gone) setSaved(body.names);
    }).catch(() => { if (!gone) setError("Could not load the workspaces."); });
    return () => { gone = true; };
  }, [fixture, onUnauthorized]);

  const nameFor = (kind: NameRow["kind"], key: string | undefined) =>
    saved?.find((r) => r.kind === kind && r.key === key?.toLowerCase())?.name;
  const chosen = nameFor("folder", folder);
  const automatic = org ? nameFor("org", org) ?? org : null;
  const names = [...new Map([...inUse, ...(saved ?? []).map((r) => r.name)].map((n) => [n.toLowerCase(), n])).values()]
    // Already offered as the automatic one.
    .filter((n) => n.toLowerCase() !== automatic?.toLowerCase() || chosen?.toLowerCase() === n.toLowerCase())
    .sort((a, b) => a.localeCompare(b));

  async function save(kind: NameRow["kind"], key: string, name: string | null) {
    if (fixture) return onClose();
    setBusy(true);
    setError("");
    try {
      const res = await fetch("/api/v1/admin/workspaces", {
        method: "PUT", credentials: "same-origin", headers: { "content-type": "application/json" },
        body: JSON.stringify({ kind, key, name }),
      });
      if (res.status === 401) return onUnauthorized();
      if (res.ok) return onClose();
      setError("Could not save it. Try again.");
    } catch {
      setError("Could not reach the server.");
    } finally {
      setBusy(false);
    }
  }

  const option = (label: string, on: boolean, name: string | null) => (
    <button key={name ?? ""} type="button" aria-pressed={on} disabled={busy} onClick={() => void save("folder", folder, name)}>
      {label}
    </button>
  );
  const typed = draft.replace(/\s+/g, " ").trim();
  return (
    <dialog className="collector-settings ws-menu" aria-label={`Workspace of ${folder}`} ref={dialog} onClose={onClose}
      onClick={(e) => { if (e.target === dialog.current) onClose(); }}>
      <h2 className="notify-head">{`Workspace of ${folder}`}</h2>
      <div className="ws-options">
        {option(automatic ? `Automatic: ${automatic}` : "None", chosen === undefined, null)}
        {names.map((n) => option(n, chosen?.toLowerCase() === n.toLowerCase(), n))}
      </div>
      <form className="ws-new" onSubmit={(e) => { e.preventDefault(); if (typed) void save("folder", folder, typed); }}>
        <input value={draft} maxLength={60} placeholder="Another name" aria-label="Another name"
          onChange={(e) => setDraft(e.target.value)} />
        <button type="submit" disabled={busy || !typed}>Use for this folder</button>
        {org && (
          <button type="button" disabled={busy || !typed} onClick={() => void save("org", org, typed)}>
            {`Rename all of ${org}`}
          </button>
        )}
      </form>
      <p className="ws-note">Counts for this folder on every machine.</p>
      {error && <p className="notify-err" role="alert">{error}</p>}
      <div className="notify-actions">
        <button type="button" onClick={onClose}>Close</button>
      </div>
    </dialog>
  );
}
