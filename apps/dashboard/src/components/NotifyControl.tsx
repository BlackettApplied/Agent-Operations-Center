import { useEffect, useRef, useState } from "react";
import { usePushNotifications } from "../hooks/usePushNotifications";
import { BellIcon, BellOffIcon } from "./Icons";

/**
 * Header bell: phone/desktop notifications for this device. Hidden where Web Push cannot
 * work (plain-HTTP addresses); on iPhone Safari it explains the Home Screen step.
 */
export function NotifyControl() {
  const push = usePushNotifications();
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const close = (e: PointerEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", close);
    return () => document.removeEventListener("pointerdown", close);
  }, [open]);

  if (push.state === "hidden" || push.state === "unsupported") return null;

  const on = push.state === "on";
  const label = on ? "Notifications on" : "Notifications off";

  const onBell = () => {
    if (push.state === "off" && !open) {
      void push.enable();
      return;
    }
    setOpen((v) => !v);
  };

  return (
    <div className="notify-ctrl" ref={ref}>
      <button
        type="button"
        className={`sound-btn notify-btn${on ? " on" : ""}`}
        onClick={onBell}
        disabled={push.busy}
        aria-expanded={open}
        aria-label={label}
        title={push.state === "off" ? "Turn on notifications for this device" : label}
      >
        {on ? <BellIcon /> : <BellOffIcon />}
        {push.state === "off" && <span>alerts</span>}
      </button>
      {open && (
        <div className="notify-pop" role="dialog" aria-label="Notifications">
          {push.state === "install" && (
            <p>
              To get alerts on this device, tap <b>Share</b> → <b>Add to Home Screen</b>, then open AOC from
              the Home Screen and tap the bell there.
            </p>
          )}
          {push.state === "denied" && (
            <p>Notifications are blocked for AOC. Allow them in the device's settings, then reload.</p>
          )}
          {push.state === "off" && <p>Notifications are off on this device.</p>}
          {on && (
            <>
              <p className="notify-head">Alerts on this device</p>
              <label className="notify-opt">
                <input type="checkbox" checked disabled /> Needs you
              </label>
              <label className="notify-opt">
                <input
                  type="checkbox"
                  checked={push.prefs.missing}
                  onChange={(e) => void push.setPrefs({ ...push.prefs, missing: e.target.checked })}
                />
                Missing machines
              </label>
              <label className="notify-opt">
                <input
                  type="checkbox"
                  checked={push.prefs.quota}
                  onChange={(e) => void push.setPrefs({ ...push.prefs, quota: e.target.checked })}
                />
                Account quota runs out
              </label>
              <label className="notify-opt">
                <input
                  type="checkbox"
                  checked={push.prefs.yourMove}
                  onChange={(e) => void push.setPrefs({ ...push.prefs, yourMove: e.target.checked })}
                />
                Your move (turn finished)
              </label>
              <div className="notify-actions">
                <button type="button" onClick={() => void push.sendTest()}>
                  Send test
                </button>
                <button type="button" onClick={() => void push.disable().then(() => setOpen(false))}>
                  Turn off
                </button>
              </div>
            </>
          )}
          {push.error && <p className="notify-err">{push.error}</p>}
        </div>
      )}
    </div>
  );
}
