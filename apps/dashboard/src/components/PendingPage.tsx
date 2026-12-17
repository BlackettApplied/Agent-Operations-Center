import type { PendingEnrollment } from "@aoc/protocol";
import { useCallback, useEffect, useRef, useState } from "react";
import { createPendingFixture } from "../fixtures/wallFixtures";
import { setStaticTabStatus } from "../hooks/useTabStatus";
import { fmtAge, fmtClock, fmtPrecise, OS_LABEL } from "../lib/format";
import {
  ArrowLeftIcon,
  BeaconIcon,
  CopyIcon,
  CrossIcon,
  LastKnownIcon,
  OkIcon,
  PendingMachineIcon,
  RefreshIcon,
  WarnIcon,
} from "./Icons";
import { copyOrShow } from "../lib/clipboard";

export interface PendingPageProps {
  onBackToWall: () => void;
  onUnauthorized: () => void;
  fixtureMode?: boolean;
}

function parseEnrollmentList(payload: unknown): PendingEnrollment[] {
  if (Array.isArray(payload)) return payload as PendingEnrollment[];
  if (payload && typeof payload === "object") {
    const obj = payload as Record<string, unknown>;
    if (Array.isArray(obj.items)) return obj.items as PendingEnrollment[];
    if (Array.isArray(obj.enrollments)) return obj.enrollments as PendingEnrollment[];
    if (Array.isArray(obj.requests)) return obj.requests as PendingEnrollment[];
  }
  return [];
}

function formatOsSummary(row: PendingEnrollment): string {
  const parts = [OS_LABEL[row.os] ?? row.os];
  if (row.osVersion) parts.push(row.osVersion);
  if (row.arch) parts.push(row.arch);
  return parts.join(" · ");
}

function CopyTextButton({ value, label }: { value: string; label: string }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    };
  }, []);

  const onCopy = () => {
    void copyOrShow(value, label).then((ok) => {
      if (!ok) return;
      setCopied(true);
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => setCopied(false), 1200);
    });
  };

  return (
    <button type="button" className="copy-inline" onClick={onCopy} title={`Copy ${label}`}>
      {copied ? (
        "Copied"
      ) : (
        <>
          <CopyIcon />
          <span>Copy</span>
        </>
      )}
    </button>
  );
}

function StatusBadge({ status }: { status: PendingEnrollment["status"] }) {
  switch (status) {
    case "approved":
      return (
        <span className="enr-status st-approved">
          <OkIcon />
          Approved
        </span>
      );
    case "rejected":
      return (
        <span className="enr-status st-rejected">
          <CrossIcon />
          Rejected
        </span>
      );
    case "revoked":
      return (
        <span className="enr-status st-rejected">
          <CrossIcon />
          Revoked
        </span>
      );
    case "expired":
      return (
        <span className="enr-status st-expired">
          <LastKnownIcon />
          Expired
        </span>
      );
    default:
      return (
        <span className="enr-status st-pending">
          <PendingMachineIcon />
          Pending
        </span>
      );
  }
}

export function PendingPage({
  onBackToWall,
  onUnauthorized,
  fixtureMode = false,
}: PendingPageProps) {
  const [now, setNow] = useState<number>(() => Date.now());
  const [rows, setRows] = useState<PendingEnrollment[]>(() =>
    fixtureMode ? createPendingFixture(Date.now()) : [],
  );
  const [loading, setLoading] = useState<boolean>(!fixtureMode);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [busyById, setBusyById] = useState<Record<string, "approve" | "reject">>({});
  const [actionErrorById, setActionErrorById] = useState<Record<string, string>>({});

  // 1s ticker for live expiry countdowns and clock
  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, []);

  const fetchEnrollments = useCallback(
    async (showSpinner = false) => {
      if (fixtureMode) return;
      if (showSpinner) setLoading(true);
      try {
        const res = await fetch("/api/v1/admin/enrollment", {
          credentials: "same-origin",
        });
        if (res.status === 401) {
          onUnauthorized();
          return;
        }
        if (!res.ok) {
          setLoadError(`Could not load enrollments (${res.status}).`);
          return;
        }
        const json = (await res.json()) as unknown;
        setRows(parseEnrollmentList(json));
        setLoadError(null);
      } catch {
        setLoadError("Could not reach the server.");
      } finally {
        setLoading(false);
      }
    },
    [fixtureMode, onUnauthorized],
  );

  useEffect(() => {
    if (fixtureMode) {
      setRows(createPendingFixture(Date.now()));
      setLoading(false);
      setLoadError(null);
      return;
    }

    void fetchEnrollments(true);
    const poll = window.setInterval(() => {
      void fetchEnrollments(false);
    }, 5_000);
    return () => window.clearInterval(poll);
  }, [fixtureMode, fetchEnrollments]);

  const pendingRows = rows.filter((r) => r.status === "pending");
  const historyRows = rows.filter((r) => r.status !== "pending");

  useEffect(() => {
    const activeCount = pendingRows.filter((r) => r.expiresAt > now).length;
    if (activeCount > 0) {
      setStaticTabStatus(`(${activeCount}) Pending machines · AOC`, "#ffb62e", activeCount);
    } else {
      setStaticTabStatus("Pending machines · AOC", "#727d89", 0);
    }
  }, [pendingRows, now]);

  const handleDecision = async (row: PendingEnrollment, action: "approve" | "reject") => {
    setBusyById((prev) => ({ ...prev, [row.requestId]: action }));
    setActionErrorById((prev) => {
      const next = { ...prev };
      delete next[row.requestId];
      return next;
    });

    if (fixtureMode) {
      setRows((prev) =>
        prev.map((r) =>
          r.requestId === row.requestId
            ? {
                ...r,
                status: action === "approve" ? "approved" : "rejected",
                decidedAt: Date.now(),
              }
            : r,
        ),
      );
      setBusyById((prev) => {
        const next = { ...prev };
        delete next[row.requestId];
        return next;
      });
      return;
    }

    try {
      const endpoint = `/api/v1/admin/enrollment/${encodeURIComponent(row.requestId)}/${action}`;
      const res = await fetch(endpoint, {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body:
          action === "approve"
            ? JSON.stringify({ keyFingerprint: row.keyFingerprint })
            : JSON.stringify({}),
      });

      if (res.status === 401) {
        onUnauthorized();
        return;
      }

      if (!res.ok) {
        let msg = `Request failed (${res.status})`;
        try {
          const errBody = (await res.json()) as { message?: string; error?: string };
          if (errBody.message) msg = errBody.message;
          else if (errBody.error) msg = errBody.error;
        } catch {
          // Non-JSON error body
        }
        setActionErrorById((prev) => ({ ...prev, [row.requestId]: msg }));
        await fetchEnrollments(false);
        return;
      }

      await fetchEnrollments(false);
    } catch {
      setActionErrorById((prev) => ({
        ...prev,
        [row.requestId]: "Network error communicating with server.",
      }));
    } finally {
      setBusyById((prev) => {
        const next = { ...prev };
        delete next[row.requestId];
        return next;
      });
    }
  };

  return (
    <div className="pending-shell" data-state={pendingRows.length > 0 ? "attention" : "calm"}>
      <div className="ambient" />
      <div className="edge" />

      <div className="pending-page">
        <header className="top">
          <div className="top-left">
            <div className="brand">
              <BeaconIcon />
              <b>AOC</b>
              <span>Pending approvals</span>
            </div>
            <a
              href={fixtureMode ? "/?fixture=attention" : "/"}
              className="back-link"
              onClick={(e) => {
                e.preventDefault();
                onBackToWall();
              }}
            >
              <ArrowLeftIcon />
              <span>Back to wall</span>
            </a>
          </div>

          <div className="link">
            {!fixtureMode && (
              <button
                type="button"
                className="refresh-btn"
                onClick={() => void fetchEnrollments(true)}
                disabled={loading}
              >
                <RefreshIcon />
                <span>{loading ? "Refreshing…" : "Refresh"}</span>
              </button>
            )}
            <time className="clock">{fmtClock(now)}</time>
          </div>
        </header>

        <section className="headline">
          {pendingRows.length > 0 ? (
            <>
              <h1>
                <span>
                  <b>{pendingRows.length}</b>
                  {` ${pendingRows.length === 1 ? "request" : "requests"} waiting for approval`}
                </span>
              </h1>
              <p>
                <span>
                  Compare the verification code and key fingerprint against{" "}
                  <code className="inline-cmd">aoc status</code> on the enrolling observer before approving.
                </span>
              </p>
            </>
          ) : (
            <>
              <h1>
                <span>No requests waiting for approval</span>
              </h1>
              <p>
                <span>
                  Run <code className="inline-cmd">aoc run</code> on a new machine to begin
                  enrollment.
                </span>
              </p>
            </>
          )}
        </section>

        {loadError && (
          <div className="pending-banner-err" role="alert">
            <WarnIcon />
            <span>{loadError}</span>
          </div>
        )}

        <main className="pending-main">
          {loading && rows.length === 0 ? (
            <div className="pending-empty">Loading enrollment requests…</div>
          ) : (
            <>
              {pendingRows.length > 0 && (
                <section className="tier t-ny">
                  <h2>
                    <PendingMachineIcon />
                    Awaiting approval
                    <span className="n">{pendingRows.length}</span>
                    <span className="hint">
                      claimed hostnames are self-reported and unverified until approved
                    </span>
                  </h2>

                  <div className="pending-cards">
                    {pendingRows.map((row) => {
                      const remainingSec = Math.floor((row.expiresAt - now) / 1000);
                      const isExpired = remainingSec <= 0;
                      const busy = busyById[row.requestId];
                      const actionError = actionErrorById[row.requestId];

                      return (
                        <article
                          key={row.requestId}
                          className={`enr-card${isExpired ? " is-expired" : ""}`}
                        >
                          <div className="enr-head">
                            <div className="enr-identity">
                              <strong>{row.role === "collector" ? "Account collector" : "Machine"}</strong>
                              <span className="enr-host">{row.claimedHostname}</span>
                              <span
                                className="unverified-badge"
                                title="Self-reported by the enrolling machine before trust is established"
                              >
                                <WarnIcon />
                                Unverified · self-reported
                              </span>
                            </div>

                            <div className={`enr-expiry${isExpired ? " expired" : ""}`}>
                              {isExpired ? (
                                <span>Expired</span>
                              ) : (
                                <>
                                  <span className="enr-expiry-lbl">expires in</span>
                                  <b>{fmtPrecise(remainingSec)}</b>
                                </>
                              )}
                            </div>
                          </div>

                          <div className="enr-meta">
                            <span>{formatOsSummary(row)}</span>
                            <span className="sepdot">·</span>
                            <span>{`observer ${row.observerVersion}`}</span>
                            <span className="sepdot">·</span>
                            <span>
                              {`first seen ${fmtClock(row.firstSeenAt)} (${fmtAge((now - row.firstSeenAt) / 1000)} ago)`}
                            </span>
                            <span className="sepdot">·</span>
                            <span>{`request ${row.requestId}`}</span>
                          </div>

                          <div className="enr-verify">
                            <div className="verify-block verify-code-block">
                              <div className="verify-label">
                                <span>Verification code</span>
                                <CopyTextButton value={row.verificationCode} label="code" />
                              </div>
                              <div className="verify-code" data-testid="verification-code">
                                {row.verificationCode}
                              </div>
                            </div>

                            <div className="verify-block verify-fp-block">
                              <div className="verify-label">
                                <span>Key fingerprint (Ed25519)</span>
                                <CopyTextButton value={row.keyFingerprint} label="fingerprint" />
                              </div>
                              <div className="verify-fp" data-testid="key-fingerprint">
                                {row.keyFingerprint}
                              </div>
                            </div>
                          </div>

                          {actionError && (
                            <p className="enr-error" role="alert">
                              {actionError}
                            </p>
                          )}

                          <div className="enr-actions">
                            <button
                              type="button"
                              className="btn-approve"
                              disabled={Boolean(busy) || isExpired}
                              onClick={() => void handleDecision(row, "approve")}
                            >
                              <OkIcon />
                              <span>{busy === "approve" ? "Approving…" : row.role === "collector" ? "Approve collector" : "Approve machine"}</span>
                            </button>

                            <button
                              type="button"
                              className="btn-reject"
                              disabled={Boolean(busy)}
                              onClick={() => void handleDecision(row, "reject")}
                            >
                              <CrossIcon />
                              <span>{busy === "reject" ? "Rejecting…" : "Reject"}</span>
                            </button>

                            <span className="enr-bind-note">
                              Approval binds strictly to the exact displayed key fingerprint.
                            </span>
                          </div>
                        </article>
                      );
                    })}
                  </div>
                </section>
              )}

              <section className="tier t-history">
                <h2>
                  <LastKnownIcon />
                  Enrollment history
                  <span className="n">{historyRows.length}</span>
                  <span className="hint">approved, rejected, and expired requests</span>
                </h2>

                {historyRows.length === 0 ? (
                  <div className="history-empty">No past enrollment decisions yet.</div>
                ) : (
                  <div className="history-list">
                    {historyRows.map((row) => (
                      <article key={row.requestId} className="history-row">
                        <div className="h-status">
                          <StatusBadge status={row.status} />
                        </div>
                        <div className="h-host">
                          <span className="h-name">{row.claimedHostname}</span>
                          <span className="h-claimed">{row.role === "collector" ? "collector" : "machine"} · self-reported</span>
                        </div>
                        <div className="h-os">{formatOsSummary(row)}</div>
                        <div className="h-obs">{row.observerVersion}</div>
                        <div className="h-code">{row.verificationCode}</div>
                        <div className="h-fp" title={row.keyFingerprint}>
                          {row.keyFingerprint}
                        </div>
                        <div className="h-time">
                          {row.decidedAt !== null
                            ? `${row.status} ${fmtAge((now - row.decidedAt) / 1000)} ago`
                            : row.status === "expired"
                              ? `expired ${fmtAge((now - row.expiresAt) / 1000)} ago`
                              : `seen ${fmtAge((now - row.firstSeenAt) / 1000)} ago`}
                        </div>
                      </article>
                    ))}
                  </div>
                )}
              </section>
            </>
          )}
        </main>
      </div>
    </div>
  );
}
