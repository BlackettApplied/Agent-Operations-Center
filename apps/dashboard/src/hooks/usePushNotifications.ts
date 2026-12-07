import { useCallback, useEffect, useState } from "react";

/**
 * Phone notifications for this device (Web Push through the installed app or browser).
 *
 * - "hidden": the page is not on HTTPS (e.g. the LAN or Tailscale IP); push cannot work here.
 * - "install": iPhone/iPad Safari; push only works from the Home Screen app.
 * - "unsupported": the browser has no Web Push.
 * - "denied": the user blocked notifications for this site/app.
 * - "off" / "on": ready; `prefs` mirrors what the server stored for this device.
 */
export type PushState = "hidden" | "install" | "unsupported" | "denied" | "off" | "on";

export interface PushPrefs {
  yourMove: boolean;
  missing: boolean;
  quota: boolean;
}

const DEFAULT_PREFS: PushPrefs = { yourMove: false, missing: true, quota: true };

function isIos(): boolean {
  const ua = navigator.userAgent;
  return /iPad|iPhone|iPod/.test(ua) || (ua.includes("Macintosh") && navigator.maxTouchPoints > 1);
}

function isStandalone(): boolean {
  return (
    window.matchMedia?.("(display-mode: standalone)").matches ||
    (navigator as Navigator & { standalone?: boolean }).standalone === true
  );
}

function hasPush(): boolean {
  return "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;
}

function initialState(): PushState {
  if (!window.isSecureContext || !("serviceWorker" in navigator)) return "hidden";
  if (!hasPush()) return isIos() && !isStandalone() ? "install" : "unsupported";
  if (Notification.permission === "denied") return "denied";
  return "off";
}

function keyBytes(base64url: string): Uint8Array {
  const pad = "=".repeat((4 - (base64url.length % 4)) % 4);
  const raw = atob((base64url + pad).replace(/-/g, "+").replace(/_/g, "/"));
  const out = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) out[i] = raw.charCodeAt(i);
  return out;
}

async function post(path: string, body: unknown): Promise<Response> {
  return fetch(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
}

async function registration(): Promise<ServiceWorkerRegistration> {
  return navigator.serviceWorker.register("/sw.js");
}

export function usePushNotifications() {
  const [state, setState] = useState<PushState>(initialState);
  const [prefs, setPrefsState] = useState<PushPrefs>(DEFAULT_PREFS);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Register the worker and find out whether this device is already subscribed.
  useEffect(() => {
    if (state === "hidden") return;
    let cancelled = false;
    void (async () => {
      try {
        const reg = await registration();
        if (!hasPush()) return;
        const sub = await reg.pushManager.getSubscription();
        if (!sub || cancelled) return;
        const res = await post("/api/v1/push/status", { endpoint: sub.endpoint });
        if (!res.ok || cancelled) return;
        const status = (await res.json()) as { subscribed: boolean } & PushPrefs;
        if (!status.subscribed) {
          // The server forgot this device (e.g. it was pruned): register it again.
          await post("/api/v1/push/subscribe", { subscription: sub.toJSON(), ...DEFAULT_PREFS });
          if (!cancelled) setState("on");
          return;
        }
        setPrefsState({
          yourMove: status.yourMove,
          missing: status.missing,
          quota: status.quota ?? true,
        });
        setState("on");
      } catch {
        // Leave the control in its initial state; enabling will surface any error.
      }
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const enable = useCallback(async () => {
    setError(null);
    // Ask first, straight from the tap: iOS only shows the prompt inside a user gesture.
    const permission = await Notification.requestPermission();
    if (permission !== "granted") {
      setState(permission === "denied" ? "denied" : "off");
      return;
    }
    setBusy(true);
    try {
      const reg = await registration();
      await navigator.serviceWorker.ready;
      const keyRes = await fetch("/api/v1/push/key");
      if (!keyRes.ok) throw new Error("Could not reach the server");
      const { publicKey } = (await keyRes.json()) as { publicKey: string };
      const sub =
        (await reg.pushManager.getSubscription()) ??
        (await reg.pushManager.subscribe({
          userVisibleOnly: true,
          applicationServerKey: keyBytes(publicKey) as BufferSource,
        }));
      const res = await post("/api/v1/push/subscribe", { subscription: sub.toJSON(), ...prefs });
      if (!res.ok) throw new Error("The server did not accept this device");
      setState("on");
      // The test alert is the only end-to-end check: say so when the push service refused it.
      const test = await post("/api/v1/push/test", { endpoint: sub.endpoint });
      if (!test.ok) throw new Error("Subscribed, but the test alert could not be delivered");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not turn on notifications");
    } finally {
      setBusy(false);
    }
  }, [prefs]);

  const disable = useCallback(async () => {
    setError(null);
    setBusy(true);
    try {
      const reg = await registration();
      const sub = await reg.pushManager.getSubscription();
      if (sub) {
        await post("/api/v1/push/unsubscribe", { endpoint: sub.endpoint });
        await sub.unsubscribe();
      }
      setState("off");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not turn off notifications");
    } finally {
      setBusy(false);
    }
  }, []);

  const setPrefs = useCallback(async (next: PushPrefs) => {
    setPrefsState(next);
    try {
      const reg = await registration();
      const sub = await reg.pushManager.getSubscription();
      if (sub) await post("/api/v1/push/subscribe", { subscription: sub.toJSON(), ...next });
    } catch {
      setError("Could not save that setting");
    }
  }, []);

  const sendTest = useCallback(async () => {
    setError(null);
    try {
      const reg = await registration();
      const sub = await reg.pushManager.getSubscription();
      if (!sub) return;
      const res = await post("/api/v1/push/test", { endpoint: sub.endpoint });
      if (!res.ok) setError("The push service refused the test");
    } catch {
      setError("Could not send a test");
    }
  }, []);

  return { state, prefs, busy, error, enable, disable, setPrefs, sendTest };
}
