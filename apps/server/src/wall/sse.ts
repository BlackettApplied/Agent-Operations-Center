import type { SseHeartbeat } from "@aoc/protocol";
import { runtime } from "../state/runtime";
import { buildWallSnapshot } from "./builder";

const COALESCE_MIN_INTERVAL_MS = 250; // at most ~4 snapshots/sec (`protocol-v0.md` §8)
export const SSE_HEARTBEAT_INTERVAL_MS = 2_000;

export interface SseClient {
  id: number;
  sendEvent: (event: string, data: string) => Promise<void>;
}

/**
 * Fan-out SSE broadcaster for `GET /api/v1/stream`.
 * Coalesces rapid projection updates to at most ~4/s and sends full `WallSnapshot` payloads.
 */
class WallBroadcaster {
  private readonly clients = new Set<SseClient>();
  private nextClientId = 1;
  private lastEmitMs = 0;
  private pendingTimer: ReturnType<typeof setTimeout> | null = null;
  private emitting = false;
  private dirtyDuringEmit = false;

  addClient(sendEvent: (event: string, data: string) => Promise<void>): SseClient {
    const client: SseClient = {
      id: this.nextClientId++,
      sendEvent,
    };
    this.clients.add(client);
    return client;
  }

  removeClient(client: SseClient): void {
    this.clients.delete(client);
  }

  clientCount(): number {
    return this.clients.size;
  }

  /**
   * Signal that projection state changed. Always advances `seq` on emit and
   * coalesces rapid bursts to at most ~4 snapshots/second.
   */
  notifyChange(): void {
    if (this.clients.size === 0) {
      // Advance seq even without SSE listeners so GET /api/v1/wall sees monotonic seq
      runtime.nextSeq();
      return;
    }

    if (this.emitting) {
      this.dirtyDuringEmit = true;
      return;
    }

    if (this.pendingTimer) {
      return;
    }

    const elapsed = Date.now() - this.lastEmitMs;
    if (elapsed >= COALESCE_MIN_INTERVAL_MS) {
      void this.emitSnapshot();
    } else {
      const waitMs = COALESCE_MIN_INTERVAL_MS - elapsed;
      this.pendingTimer = setTimeout(() => {
        this.pendingTimer = null;
        void this.emitSnapshot();
      }, waitMs);
    }
  }

  private async emitSnapshot(): Promise<void> {
    if (this.emitting) {
      this.dirtyDuringEmit = true;
      return;
    }
    this.emitting = true;
    this.dirtyDuringEmit = false;
    this.lastEmitMs = Date.now();

    try {
      const seq = runtime.nextSeq();
      const snapshot = await buildWallSnapshot(seq);
      const data = JSON.stringify(snapshot);
      const snapshotClients = Array.from(this.clients);

      await Promise.all(
        snapshotClients.map(async (client) => {
          try {
            await client.sendEvent("snapshot", data);
          } catch {
            this.clients.delete(client);
          }
        }),
      );
    } catch (err) {
      console.error("[aoc-server] Failed to broadcast wall snapshot:", err);
    } finally {
      this.emitting = false;
      if (this.dirtyDuringEmit && this.clients.size > 0 && !this.pendingTimer) {
        const waitMs = Math.max(
          0,
          COALESCE_MIN_INTERVAL_MS - (Date.now() - this.lastEmitMs),
        );
        this.pendingTimer = setTimeout(() => {
          this.pendingTimer = null;
          void this.emitSnapshot();
        }, waitMs);
      }
    }
  }

  buildHeartbeatPayload(): string {
    const hb: SseHeartbeat = {
      serverTime: Date.now(),
      seq: runtime.currentSeq(),
    };
    return JSON.stringify(hb);
  }
}

export const wallBroadcaster = new WallBroadcaster();
