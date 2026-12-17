import type { Collector } from "@aoc/protocol";
import { useRef, useState } from "react";
import { fmtAge } from "../lib/format";

export function CollectorSettings({ collectors, now, fixture, onUnauthorized }: {
  collectors: Collector[];
  now: number;
  fixture: boolean;
  onUnauthorized: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  async function revoke(c: Collector) {
    if (fixture || !window.confirm(`Revoke ${c.name}? It will stop reporting to AOC. Provider sign-ins will stay active.`)) return;
    setBusy(true);
    setError("");
    try {
      const res = await fetch(`/api/v1/admin/collectors/${encodeURIComponent(c.machineId)}/revoke`, {
        method: "POST", credentials: "same-origin",
      });
      if (res.status === 401) return onUnauthorized();
      if (!res.ok) setError("Could not revoke the collector. Try again.");
    } catch {
      setError("Could not reach the server.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <button type="button" className="sound-btn" onClick={() => dialog.current?.showModal()}>
        Settings
      </button>
      <dialog className="collector-settings" aria-label="Settings" ref={dialog}>
        <h2 className="notify-head">Account collectors</h2>
        {collectors.map((c) => (
          <div className="ms-card" key={c.machineId}>
            <span className={`ms-dot ${c.connectivity}`} />
            <div className="ms-open">
              <b className="ms-name">{c.name}</b>
              <span>{c.connectivity} · {c.observerVersion ? `observer v${c.observerVersion}` : "unknown version"}</span>
              <span>{c.lastHeartbeatAt === null ? "No heartbeat yet" :
                `Last heartbeat ${fmtAge((now - c.lastHeartbeatAt) / 1000)} ago`}</span>
            </div>
            <div className="notify-actions">
              <button type="button" disabled={busy || fixture} onClick={() => void revoke(c)}>Revoke</button>
            </div>
          </div>
        ))}
        {error && <p className="notify-err" role="alert">{error}</p>}
        <div className="notify-actions">
          <button type="button" onClick={() => dialog.current?.close()}>Close</button>
        </div>
      </dialog>
    </>
  );
}
