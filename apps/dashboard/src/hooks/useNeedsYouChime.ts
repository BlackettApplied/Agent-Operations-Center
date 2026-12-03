import type { WallSnapshot } from "@aoc/protocol";
import { useCallback, useEffect, useRef, useState } from "react";
import { consultationKey } from "../lib/consultations";

const MUTE_STORAGE_KEY = "aoc.chime.muted";

function readStoredMuted(): boolean {
  try {
    return window.localStorage.getItem(MUTE_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

function writeStoredMuted(muted: boolean): void {
  try {
    window.localStorage.setItem(MUTE_STORAGE_KEY, muted ? "1" : "0");
  } catch {
    // Ignore storage errors (private browsing, etc.)
  }
}

type AudioContextCtor = typeof AudioContext;

function getAudioContextCtor(): AudioContextCtor | null {
  if (typeof window === "undefined") return null;
  const w = window as unknown as {
    AudioContext?: AudioContextCtor;
    webkitAudioContext?: AudioContextCtor;
  };
  return w.AudioContext ?? w.webkitAudioContext ?? null;
}

/**
 * Plays a soft, pleasant two-note harmonic chime via WebAudio (no asset files).
 * Warm open fifth (E5 -> B5) with gentle attack and natural bell-like decay.
 */
function synthesizeChime(ctx: AudioContext): void {
  const now = ctx.currentTime;

  const master = ctx.createGain();
  master.gain.setValueAtTime(0.16, now);
  master.connect(ctx.destination);

  const playNote = (freq: number, startOffset: number, duration: number, peakGain: number) => {
    const start = now + startOffset;
    const end = start + duration;

    // Fundamental sine
    const osc = ctx.createOscillator();
    const env = ctx.createGain();
    osc.type = "sine";
    osc.frequency.setValueAtTime(freq, start);
    env.gain.setValueAtTime(0.0001, start);
    env.gain.linearRampToValueAtTime(peakGain, start + 0.016);
    env.gain.exponentialRampToValueAtTime(0.0001, end);
    osc.connect(env);
    env.connect(master);
    osc.start(start);
    osc.stop(end + 0.02);

    // Subtle 2nd harmonic for gentle bell shimmer
    const overtone = ctx.createOscillator();
    const overtoneEnv = ctx.createGain();
    overtone.type = "sine";
    overtone.frequency.setValueAtTime(freq * 2, start);
    overtoneEnv.gain.setValueAtTime(0.0001, start);
    overtoneEnv.gain.linearRampToValueAtTime(peakGain * 0.14, start + 0.012);
    overtoneEnv.gain.exponentialRampToValueAtTime(0.0001, start + duration * 0.55);
    overtone.connect(overtoneEnv);
    overtoneEnv.connect(master);
    overtone.start(start);
    overtone.stop(start + duration * 0.6);

    osc.onended = () => {
      osc.disconnect();
      env.disconnect();
      overtone.disconnect();
      overtoneEnv.disconnect();
    };
  };

  playNote(659.25, 0, 0.58, 0.9); // E5
  playNote(987.77, 0.13, 0.72, 0.75); // B5
}

function collectLiveNeedsYouIds(snapshot: WallSnapshot): Set<string> {
  const ids = new Set<string>();
  for (const item of snapshot.attention) {
    if (item.tier === "needs_you" && item.freshness === "live") {
      ids.add(`a:${item.id}`);
    }
  }
  for (const item of snapshot.machineAttention ?? []) {
    if (item.freshness === "live") {
      ids.add(`m:${item.id}`);
    }
  }
  for (const c of snapshot.consultations ?? []) {
    if (!c.stale && c.expiresAt > snapshot.serverTime) {
      ids.add(consultationKey(c));
    }
  }
  return ids;
}

/**
 * Consultation keys this tab has already seen (chimed or baselined). Unlike session attention,
 * consultations arrive from the server's first Exchange poll, which can land after the first
 * snapshot of a restarted server (new streamId, fresh baseline). Remembering them for the tab's
 * lifetime keeps an AOC restart or an Exchange outage from chiming a card twice.
 */
const seenConsultationKeys = new Set<string>();

/** New ids since the previous snapshot; consultation keys count only the first time ever. */
export function newChimeIds(prev: ReadonlySet<string>, current: ReadonlySet<string>): string[] {
  const out: string[] = [];
  for (const id of current) {
    if (prev.has(id)) continue;
    if (id.startsWith("c:") && seenConsultationKeys.has(id)) continue;
    out.push(id);
  }
  return out;
}

export function rememberConsultations(ids: ReadonlySet<string>): void {
  for (const id of ids) if (id.startsWith("c:")) seenConsultationKeys.add(id);
}

export interface ChimeControls {
  muted: boolean;
  /** True once a user gesture has unlocked WebAudio playback. */
  audioUnlocked: boolean;
  /** True when the browser supports WebAudio. */
  audioSupported: boolean;
  toggleMute: () => void;
  /** Explicitly unlocks audio on user click (and plays a soft preview chime). */
  enableSound: () => void;
}

/**
 * M1 Needs-you chime: plays a soft synthesized WebAudio chime when any NEW live
 * `needs_you` condition ID (in `attention[]` or `machineAttention[]`) or, from M6.5, a new
 * answerable Exchange consultation (id + revision, never one this tab saw before) appears.
 * Never fires on initial load, after a reconnect, on `streamId` change, or for `your_move`.
 */
export function useNeedsYouChime(
  snapshot: WallSnapshot | null,
  streamLive: boolean,
): ChimeControls {
  const [muted, setMuted] = useState<boolean>(() => readStoredMuted());
  const [audioUnlocked, setAudioUnlocked] = useState<boolean>(false);
  const audioSupported = getAudioContextCtor() !== null;

  const ctxRef = useRef<AudioContext | null>(null);
  const mutedRef = useRef(muted);
  mutedRef.current = muted;

  const ensureContext = useCallback((): AudioContext | null => {
    if (ctxRef.current) return ctxRef.current;
    const Ctor = getAudioContextCtor();
    if (!Ctor) return null;
    try {
      const ctx = new Ctor();
      ctxRef.current = ctx;
      ctx.addEventListener("statechange", () => {
        if (ctx.state === "running") {
          setAudioUnlocked(true);
        }
      });
      if (ctx.state === "running") {
        setAudioUnlocked(true);
      }
      return ctx;
    } catch {
      return null;
    }
  }, []);

  const unlockAudio = useCallback(
    async (withPreview: boolean): Promise<boolean> => {
      const ctx = ensureContext();
      if (!ctx) return false;
      try {
        if (ctx.state === "suspended") {
          await ctx.resume();
        }
        const running = ctx.state === "running";
        if (running) {
          setAudioUnlocked(true);
          if (withPreview) {
            synthesizeChime(ctx);
          }
        }
        return running;
      } catch {
        return false;
      }
    },
    [ensureContext],
  );

  // Unlock WebAudio silently on the first user gesture anywhere in the tab
  useEffect(() => {
    if (!audioSupported || audioUnlocked) return;

    const onGesture = () => {
      void unlockAudio(false);
    };

    window.addEventListener("pointerdown", onGesture, { capture: true, passive: true });
    window.addEventListener("keydown", onGesture, { capture: true, passive: true });
    return () => {
      window.removeEventListener("pointerdown", onGesture, { capture: true });
      window.removeEventListener("keydown", onGesture, { capture: true });
    };
  }, [audioSupported, audioUnlocked, unlockAudio]);

  // Clean up AudioContext on unmount
  useEffect(() => {
    return () => {
      if (ctxRef.current) {
        void ctxRef.current.close().catch(() => {});
        ctxRef.current = null;
      }
    };
  }, []);

  const playChime = useCallback(() => {
    if (mutedRef.current) return;
    const ctx = ctxRef.current;
    if (!ctx || ctx.state !== "running") return;
    try {
      synthesizeChime(ctx);
    } catch {
      // Ignore WebAudio playback errors
    }
  }, []);

  const toggleMute = useCallback(() => {
    const next = !mutedRef.current;
    mutedRef.current = next;
    writeStoredMuted(next);
    setMuted(next);
    if (!next) {
      // Clicking unmute is a user gesture — unlock audio immediately.
      void unlockAudio(false);
    }
  }, [unlockAudio]);

  const enableSound = useCallback(() => {
    setMuted(false);
    writeStoredMuted(false);
    mutedRef.current = false;
    void unlockAudio(true);
  }, [unlockAudio]);

  // Track seen live needs_you IDs. Reset baseline on mount, stream drop/reconnect, or streamId reset.
  const trackerRef = useRef<{
    streamId: string | null;
    needsBaseline: boolean;
    ids: Set<string>;
  }>({
    streamId: null,
    needsBaseline: true,
    ids: new Set(),
  });

  useEffect(() => {
    if (!streamLive) {
      // Going offline/connecting/reconnecting requires a fresh baseline on the first snapshot back.
      trackerRef.current.needsBaseline = true;
      return;
    }

    if (!snapshot) return;

    const currentIds = collectLiveNeedsYouIds(snapshot);
    const tracker = trackerRef.current;

    if (tracker.needsBaseline || tracker.streamId !== snapshot.streamId) {
      tracker.streamId = snapshot.streamId;
      tracker.needsBaseline = false;
      tracker.ids = currentIds;
      rememberConsultations(currentIds);
      return;
    }

    const hasNew = newChimeIds(tracker.ids, currentIds).length > 0;
    rememberConsultations(currentIds);

    tracker.ids = currentIds;

    if (hasNew) {
      playChime();
    }
  }, [snapshot, streamLive, playChime]);

  return {
    muted,
    audioUnlocked,
    audioSupported,
    toggleMute,
    enableSound,
  };
}
