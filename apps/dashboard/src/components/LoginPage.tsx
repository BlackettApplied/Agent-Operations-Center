import { type FormEvent, useEffect, useState } from "react";
import { setStaticTabStatus } from "../hooks/useTabStatus";
import { BeaconIcon } from "./Icons";

export interface LoginPageProps {
  onSuccess: () => void;
  /** Optional demo mode for `?fixture=login` visual verification. */
  fixtureMode?: boolean;
}

export function LoginPage({ onSuccess, fixtureMode = false }: LoginPageProps) {
  const [password, setPassword] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setStaticTabStatus("Sign in · AOC", "#727d89", 0);
  }, []);

  const handleSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (!password) {
      setError("Enter the owner password.");
      return;
    }

    setSubmitting(true);
    setError(null);

    if (fixtureMode) {
      // Fixture preview: reject "wrong" to demonstrate error state, accept anything else.
      if (password === "wrong") {
        setSubmitting(false);
        setError("Incorrect password.");
        return;
      }
      setSubmitting(false);
      onSuccess();
      return;
    }

    try {
      const res = await fetch("/api/v1/auth/login", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ password }),
      });

      if (res.status === 204 || res.ok) {
        onSuccess();
        return;
      }

      if (res.status === 401) {
        setError("Incorrect password.");
      } else {
        setError(`Sign in failed (${res.status}).`);
      }
    } catch {
      setError("Could not reach the server.");
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="auth-shell">
      <div className="auth-panel">
        <div className="auth-brand">
          <BeaconIcon />
          <b>AOC</b>
          <span>Agent Operations Center</span>
        </div>

        <form className="auth-card" onSubmit={handleSubmit} noValidate>
          <h1>Owner sign in</h1>
          <p className="auth-sub">Enter the owner password to view the wall and approve machines.</p>

          <label className="auth-field" htmlFor="aoc-owner-password">
            <span>Password</span>
            <input
              id="aoc-owner-password"
              type="password"
              autoComplete="current-password"
              autoFocus
              value={password}
              onChange={(e) => {
                setPassword(e.target.value);
                if (error) setError(null);
              }}
              disabled={submitting}
              placeholder="Owner password"
            />
          </label>

          {error && (
            <p className="auth-error" role="alert">
              {error}
            </p>
          )}

          <button type="submit" className="auth-submit" disabled={submitting}>
            {submitting ? "Signing in…" : "Sign in"}
          </button>
        </form>
      </div>
    </div>
  );
}
