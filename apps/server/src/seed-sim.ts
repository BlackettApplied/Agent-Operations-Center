import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import type { Os } from "@aoc/protocol";
import { and, eq, ne, or } from "drizzle-orm";
import {
  computeKeyFingerprint,
  decodeBase64Url,
  PUBKEY_BYTES,
} from "./auth/signature";
import { db, sql } from "./db";
import { machines, observerRegistrations } from "./db/schema";

interface SimMachineSeed {
  name: string;
  os: Os;
  installation_id: string;
  registration_id: string;
  machine_id: string;
  pubkey: string;
  seed_hex?: string;
  rustdesk_id?: string | null;
}

const VALID_OS = new Set<string>(["windows", "macos", "linux"]);
const UUID_RE =
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const DIGITS_RE = /^\d+$/;

function normalizeRustdeskId(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed || !DIGITS_RE.test(trimmed)) return null;
  return trimmed;
}

async function main() {
  const defaultPath = resolve(
    import.meta.dir,
    "../../..",
    ".aoc-dev/sim-machines.json",
  );
  const filePath = process.env.AOC_SIM_MACHINES_PATH
    ? resolve(process.env.AOC_SIM_MACHINES_PATH)
    : defaultPath;

  if (!existsSync(filePath)) {
    console.error(
      `[dev:seed-sim] File not found: ${filePath}\nRun \`aoc-sim init\` first to generate .aoc-dev/sim-machines.json.`,
    );
    process.exit(1);
  }

  const parsed = JSON.parse(readFileSync(filePath, "utf8")) as unknown;
  if (!Array.isArray(parsed)) {
    console.error(`[dev:seed-sim] Expected a JSON array in ${filePath}`);
    process.exit(1);
  }

  const entries = parsed as SimMachineSeed[];
  const now = new Date();

  await db.transaction(async (tx) => {
    for (const [idx, entry] of entries.entries()) {
      if (!entry || typeof entry !== "object") {
        throw new Error(`Entry #${idx} is not an object`);
      }
      if (!entry.name || !VALID_OS.has(entry.os)) {
        throw new Error(
          `Entry #${idx} has invalid name/os: ${JSON.stringify(entry)}`,
        );
      }
      if (!UUID_RE.test(entry.machine_id) || !UUID_RE.test(entry.registration_id)) {
        throw new Error(
          `Entry #${idx} (${entry.name}) must have valid UUID machine_id and registration_id`,
        );
      }
      const pubkeyBytes = decodeBase64Url(entry.pubkey);
      if (!pubkeyBytes || pubkeyBytes.byteLength !== PUBKEY_BYTES) {
        throw new Error(
          `Entry #${idx} (${entry.name}) has invalid base64url 32-byte pubkey`,
        );
      }

      const keyFingerprint = await computeKeyFingerprint(pubkeyBytes);
      const rustdeskId = normalizeRustdeskId(entry.rustdesk_id);

      await tx
        .insert(machines)
        .values({
          id: entry.machine_id,
          alias: entry.name,
          os: entry.os,
          rustdeskId,
          connectivity: "unreachable",
          offlineSilenced: false,
          updatedAt: now,
        })
        .onConflictDoUpdate({
          target: machines.id,
          set: {
            alias: entry.name,
            os: entry.os,
            rustdeskId,
            updatedAt: now,
          },
        });

      // Clear any stale registration with a different ID that holds the same pubkey/fingerprint
      await tx
        .delete(observerRegistrations)
        .where(
          and(
            ne(observerRegistrations.id, entry.registration_id),
            or(
              eq(observerRegistrations.pubkey, entry.pubkey),
              eq(observerRegistrations.keyFingerprint, keyFingerprint),
            ),
          ),
        );

      await tx
        .insert(observerRegistrations)
        .values({
          id: entry.registration_id,
          machineId: entry.machine_id,
          installationId: entry.installation_id,
          pubkey: entry.pubkey,
          keyFingerprint,
          status: "approved",
          approvedAt: now,
          revokedAt: null,
          updatedAt: now,
        })
        .onConflictDoUpdate({
          target: observerRegistrations.id,
          set: {
            machineId: entry.machine_id,
            installationId: entry.installation_id,
            pubkey: entry.pubkey,
            keyFingerprint,
            status: "approved",
            revokedAt: null,
            updatedAt: now,
          },
        });
    }
  });

  console.log(
    `[dev:seed-sim] Upserted ${entries.length} approved sim machine(s) from ${filePath}:`,
  );
  for (const e of entries) {
    console.log(
      `  - ${e.name} (${e.os}) machine=${e.machine_id} reg=${e.registration_id}`,
    );
  }
}

try {
  await main();
} finally {
  await sql.end({ timeout: 2 });
}
