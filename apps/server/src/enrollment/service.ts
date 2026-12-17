import type {
  EnrollmentChallengeResponse,
  EnrollmentPendingResponse,
  EnrollmentRequest,
  EnrollmentState,
  EnrollmentStatus,
  EnrollmentStatusResponse,
  Os,
  PendingEnrollment,
} from "@aoc/protocol";
import { and, desc, eq, lte, ne, or } from "drizzle-orm";
import {
  computeKeyFingerprint,
  decodeBase64Url,
  encodeBase64Url,
  PUBKEY_BYTES,
} from "../auth/signature";
import { db } from "../db";
import {
  enrollmentRequests,
  machines,
  observerRegistrations,
} from "../db/schema";

export const CHALLENGE_TTL_MS = 5 * 60 * 1000;
export const ENROLLMENT_TTL_MS = 15 * 60 * 1000;

const VALID_OS = new Set<string>(["windows", "macos", "linux"]);
const DIGITS_RE = /^\d+$/;
const UUID_RE =
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

// Unambiguous 32-char Crockford-like alphabet (no 0/O, 1/I/L)
const VERIFICATION_ALPHABET = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/** In-memory issued challenges awaiting consumption (challenge -> expiresAtMs). */
const pendingChallenges = new Map<string, number>();

export class EnrollmentHttpError extends Error {
  constructor(
    public readonly status: 400 | 403 | 404 | 409,
    public readonly code: string,
    message: string,
    public readonly pendingChanged: boolean = false,
  ) {
    super(message);
  }
}

function pruneExpiredChallenges(nowMs: number): void {
  for (const [key, expiresAtMs] of pendingChallenges) {
    if (expiresAtMs <= nowMs) {
      pendingChallenges.delete(key);
    }
  }
}

export function issueEnrollmentChallenge(
  now: Date = new Date(),
): EnrollmentChallengeResponse {
  const nowMs = now.getTime();
  if (pendingChallenges.size > 256) {
    pruneExpiredChallenges(nowMs);
  }

  const raw = new Uint8Array(32);
  crypto.getRandomValues(raw);
  const challenge = encodeBase64Url(raw);
  const expiresAtMs = nowMs + CHALLENGE_TTL_MS;
  pendingChallenges.set(challenge, expiresAtMs);

  return {
    challenge,
    expires_at: new Date(expiresAtMs).toISOString(),
  };
}

function consumeChallenge(
  challenge: string,
  nowMs: number,
): { ok: true; expiresAtMs: number } | { ok: false } {
  const expiresAtMs = pendingChallenges.get(challenge);
  if (expiresAtMs === undefined) {
    return { ok: false };
  }
  pendingChallenges.delete(challenge);
  if (expiresAtMs <= nowMs) {
    return { ok: false };
  }
  return { ok: true, expiresAtMs };
}

export function generateVerificationCode(): string {
  const bytes = new Uint8Array(6);
  crypto.getRandomValues(bytes);
  let chars = "";
  for (let i = 0; i < 6; i++) {
    chars += VERIFICATION_ALPHABET[bytes[i]! & 31]!;
  }
  return `${chars.slice(0, 3)}-${chars.slice(3, 6)}`;
}

export function validateRustdeskIdInput(
  raw: unknown,
): { ok: true; value: string | null } | { ok: false; message: string } {
  if (raw === null || raw === undefined) {
    return { ok: true, value: null };
  }
  if (typeof raw !== "string") {
    return { ok: false, message: "rustdeskId must be a string or null" };
  }
  const trimmed = raw.trim();
  if (trimmed === "") {
    return { ok: true, value: null };
  }
  if (!DIGITS_RE.test(trimmed) || trimmed.length > 32) {
    return { ok: false, message: "rustdeskId must contain digits only" };
  }
  return { ok: true, value: trimmed };
}

/**
 * Lazily flips expired pending enrollment requests to `expired`.
 * Returns the number of rows transitioned so callers can notify SSE.
 */
export async function expirePendingEnrollments(
  now: Date = new Date(),
): Promise<number> {
  const flipped = await db
    .update(enrollmentRequests)
    .set({ status: "expired", updatedAt: now })
    .where(
      and(
        eq(enrollmentRequests.status, "pending"),
        lte(enrollmentRequests.expiresAt, now),
      ),
    )
    .returning({ id: enrollmentRequests.id });

  return flipped.length;
}

export async function submitEnrollmentRequest(params: {
  installId: string;
  pubkey: string;
  rawBody: unknown;
  now?: Date;
}): Promise<{
  statusCode: 200 | 201;
  pendingChanged: boolean;
  response: EnrollmentPendingResponse;
}> {
  const now = params.now ?? new Date();
  const nowMs = now.getTime();
  const raw = params.rawBody;

  if (!raw || typeof raw !== "object") {
    throw new EnrollmentHttpError(
      400,
      "BAD_REQUEST",
      "Enrollment request body must be a JSON object",
    );
  }

  const body = raw as Partial<EnrollmentRequest>;

  if (body.v !== 1) {
    throw new EnrollmentHttpError(
      400,
      "BAD_REQUEST",
      "Unsupported enrollment request version (expected v=1)",
    );
  }
  if (
    typeof body.installation_id !== "string" ||
    body.installation_id.trim() === ""
  ) {
    throw new EnrollmentHttpError(
      400,
      "BAD_REQUEST",
      "Missing installation_id",
    );
  }
  if (body.installation_id !== params.installId) {
    throw new EnrollmentHttpError(
      400,
      "IDENTITY_MISMATCH",
      "Body installation_id does not match X-AOC-Install header",
    );
  }
  if (typeof body.pubkey !== "string" || body.pubkey !== params.pubkey) {
    throw new EnrollmentHttpError(
      400,
      "PUBKEY_MISMATCH",
      "Body pubkey does not match X-AOC-Pubkey header",
    );
  }
  if (typeof body.challenge !== "string" || body.challenge.trim() === "") {
    throw new EnrollmentHttpError(400, "BAD_REQUEST", "Missing challenge");
  }

  if (body.role !== undefined && body.role !== "machine" && body.role !== "collector") {
    throw new EnrollmentHttpError(400, "BAD_REQUEST", "Unknown observer role");
  }
  const role = body.role ?? "machine";
  const inv = body.inventory;
  if (!inv || typeof inv !== "object") {
    throw new EnrollmentHttpError(400, "BAD_REQUEST", "Missing inventory");
  }
  if (typeof inv.hostname !== "string" || inv.hostname.trim() === "") {
    throw new EnrollmentHttpError(
      400,
      "BAD_REQUEST",
      "inventory.hostname is required",
    );
  }
  if (typeof inv.os !== "string" || !VALID_OS.has(inv.os)) {
    throw new EnrollmentHttpError(
      400,
      "BAD_REQUEST",
      "inventory.os must be windows, macos, or linux",
    );
  }
  if (typeof inv.os_version !== "string") {
    throw new EnrollmentHttpError(
      400,
      "BAD_REQUEST",
      "inventory.os_version must be a string",
    );
  }
  if (typeof inv.arch !== "string" || inv.arch.trim() === "") {
    throw new EnrollmentHttpError(
      400,
      "BAD_REQUEST",
      "inventory.arch is required",
    );
  }
  if (
    typeof inv.observer_version !== "string" ||
    inv.observer_version.trim() === ""
  ) {
    throw new EnrollmentHttpError(
      400,
      "BAD_REQUEST",
      "inventory.observer_version is required",
    );
  }

  const rdCheck = validateRustdeskIdInput(inv.rustdesk_id);
  if (!rdCheck.ok) {
    throw new EnrollmentHttpError(400, "INVALID_RUSTDESK_ID", rdCheck.message);
  }

  const pubkeyBytes = decodeBase64Url(body.pubkey);
  if (!pubkeyBytes || pubkeyBytes.byteLength !== PUBKEY_BYTES) {
    throw new EnrollmentHttpError(
      400,
      "INVALID_PUBKEY",
      "Public key must be 32 bytes base64url",
    );
  }
  const keyFingerprint = await computeKeyFingerprint(pubkeyBytes);

  // Validate and consume the single-use challenge
  const consumed = consumeChallenge(body.challenge, nowMs);
  if (!consumed.ok) {
    throw new EnrollmentHttpError(
      400,
      "INVALID_CHALLENGE",
      "Enrollment challenge is unknown, expired, or already used",
    );
  }

  // Keep the requested role with the verified claims until the owner approves.
  const normalizedInventory = {
    role,
    hostname: inv.hostname.trim().slice(0, 128),
    os: inv.os as Os,
    os_version: inv.os_version.trim().slice(0, 128),
    arch: inv.arch.trim().slice(0, 64),
    observer_version: inv.observer_version.trim().slice(0, 64),
    rustdesk_id: rdCheck.value,
  };

  return db.transaction(async (tx) => {
    // 1. Lazy expiry flip
    const expiredRows = await tx
      .update(enrollmentRequests)
      .set({ status: "expired", updatedAt: now })
      .where(
        and(
          eq(enrollmentRequests.status, "pending"),
          lte(enrollmentRequests.expiresAt, now),
        ),
      )
      .returning({ id: enrollmentRequests.id });
    let pendingChanged = expiredRows.length > 0;

    // 2. Check existing registration for this exact public key
    const existingRegs = await tx
      .select()
      .from(observerRegistrations)
      .where(
        or(
          eq(observerRegistrations.pubkey, body.pubkey!),
          eq(observerRegistrations.keyFingerprint, keyFingerprint),
        ),
      )
      .limit(1);

    const existingReg = existingRegs[0];
    if (existingReg) {
      if (existingReg.status === "revoked" || existingReg.revokedAt !== null) {
        throw new EnrollmentHttpError(
          403,
          "KEY_REVOKED",
          "This key has been revoked; generate a fresh key to re-enroll",
        );
      }

      if (
        existingReg.installationId === body.installation_id &&
        existingReg.enrollmentRequestId
      ) {
        const [approvedReq] = await tx
          .select()
          .from(enrollmentRequests)
          .where(eq(enrollmentRequests.id, existingReg.enrollmentRequestId))
          .limit(1);
        if (approvedReq && (approvedReq.claimedInventory.role ?? "machine") === role) {
          return {
            statusCode: 200 as const,
            pendingChanged,
            response: {
              request_id: approvedReq.id,
              status: "approved" as EnrollmentStatus,
              verification_code: approvedReq.verificationCode,
              key_fingerprint: approvedReq.keyFingerprint,
              expires_at: approvedReq.expiresAt.toISOString(),
            },
          };
        }
      }

      throw new EnrollmentHttpError(
        409,
        "ALREADY_REGISTERED",
        "This public key is already registered",
      );
    }

    // 3. Idempotency: return existing active pending request for (installation_id, pubkey)
    const existingPending = await tx
      .select()
      .from(enrollmentRequests)
      .where(
        and(
          eq(enrollmentRequests.installationId, body.installation_id!),
          eq(enrollmentRequests.pubkey, body.pubkey!),
          eq(enrollmentRequests.status, "pending"),
        ),
      )
      .orderBy(desc(enrollmentRequests.createdAt))
      .limit(1);

    if (existingPending[0]) {
      const existing = existingPending[0];
      if ((existing.claimedInventory.role ?? "machine") !== role) {
        throw new EnrollmentHttpError(409, "ROLE_MISMATCH", "This key has a pending request for another role");
      }
      return {
        statusCode: 200 as const,
        pendingChanged,
        response: {
          request_id: existing.id,
          status: existing.status as EnrollmentStatus,
          verification_code: existing.verificationCode,
          key_fingerprint: existing.keyFingerprint,
          expires_at: existing.expiresAt.toISOString(),
        },
      };
    }

    // 4. Create new pending enrollment request
    const verificationCode = generateVerificationCode();
    const expiresAt = new Date(nowMs + ENROLLMENT_TTL_MS);

    const [created] = await tx
      .insert(enrollmentRequests)
      .values({
        installationId: body.installation_id!,
        pubkey: body.pubkey!,
        keyFingerprint,
        challenge: body.challenge!,
        challengeExpiresAt: new Date(consumed.expiresAtMs),
        verificationCode,
        status: "pending",
        claimedHostname: normalizedInventory.hostname,
        claimedOs: normalizedInventory.os,
        claimedInventory: normalizedInventory,
        expiresAt,
        createdAt: now,
        updatedAt: now,
      })
      .returning();

    pendingChanged = true;

    return {
      statusCode: 201 as const,
      pendingChanged,
      response: {
        request_id: created!.id,
        status: created!.status as EnrollmentStatus,
        verification_code: created!.verificationCode,
        key_fingerprint: created!.keyFingerprint,
        expires_at: created!.expiresAt.toISOString(),
      },
    };
  });
}

export async function getEnrollmentStatus(params: {
  requestId: string;
  installId: string;
  pubkey: string;
  now?: Date;
}): Promise<{
  pendingChanged: boolean;
  response: EnrollmentStatusResponse;
}> {
  const now = params.now ?? new Date();
  if (!UUID_RE.test(params.requestId)) {
    throw new EnrollmentHttpError(
      404,
      "NOT_FOUND",
      "Enrollment request not found",
    );
  }

  const rows = await db
    .select()
    .from(enrollmentRequests)
    .where(eq(enrollmentRequests.id, params.requestId))
    .limit(1);

  const row = rows[0];
  if (!row) {
    throw new EnrollmentHttpError(
      404,
      "NOT_FOUND",
      "Enrollment request not found",
    );
  }

  if (row.pubkey !== params.pubkey || row.installationId !== params.installId) {
    throw new EnrollmentHttpError(
      403,
      "FORBIDDEN",
      "Enrollment status poll must be signed by the same installation and key",
    );
  }

  let status = row.status as EnrollmentStatus;
  let pendingChanged = false;

  // Lazy expiry flip
  if (status === "pending" && row.expiresAt.getTime() <= now.getTime()) {
    await db
      .update(enrollmentRequests)
      .set({ status: "expired", updatedAt: now })
      .where(
        and(
          eq(enrollmentRequests.id, row.id),
          eq(enrollmentRequests.status, "pending"),
        ),
      );
    status = "expired";
    pendingChanged = true;
  }

  let registrationId: string | null = null;
  let machineId: string | null = null;

  if (status === "approved") {
    const regRows = await db
      .select()
      .from(observerRegistrations)
      .where(
        or(
          eq(observerRegistrations.enrollmentRequestId, row.id),
          eq(observerRegistrations.pubkey, row.pubkey),
        ),
      )
      .limit(1);

    const reg = regRows[0];
    if (reg) {
      if (reg.status === "revoked" || reg.revokedAt !== null) {
        status = "revoked";
      } else {
        registrationId = reg.id;
        machineId = reg.machineId;
      }
    }
  }

  return {
    pendingChanged,
    response: {
      request_id: row.id,
      status,
      registration_id: registrationId,
      machine_id: machineId,
      verification_code: status === "pending" ? row.verificationCode : null,
      key_fingerprint: row.keyFingerprint,
      expires_at: status === "pending" ? row.expiresAt.toISOString() : null,
    },
  };
}

function mapRowToPendingEnrollment(
  row: typeof enrollmentRequests.$inferSelect,
): PendingEnrollment {
  const inv = row.claimedInventory;
  return {
    requestId: row.id,
    status: row.status as EnrollmentState,
    claimedHostname: row.claimedHostname,
    role: inv?.role ?? "machine",
    os: row.claimedOs as Os,
    osVersion: inv?.os_version || null,
    arch: inv?.arch || null,
    observerVersion: inv?.observer_version ?? "unknown",
    keyFingerprint: row.keyFingerprint,
    verificationCode: row.verificationCode,
    firstSeenAt: row.createdAt.getTime(),
    expiresAt: row.expiresAt.getTime(),
    decidedAt: row.decidedAt ? row.decidedAt.getTime() : null,
  };
}

export async function listAdminEnrollments(params?: {
  status?: string;
  now?: Date;
}): Promise<{
  pendingChanged: boolean;
  items: PendingEnrollment[];
}> {
  const now = params?.now ?? new Date();
  const expiredCount = await expirePendingEnrollments(now);

  if (params?.status) {
    const rows = await db
      .select()
      .from(enrollmentRequests)
      .where(eq(enrollmentRequests.status, params.status))
      .orderBy(desc(enrollmentRequests.createdAt))
      .limit(100);
    return {
      pendingChanged: expiredCount > 0,
      items: rows.map(mapRowToPendingEnrollment),
    };
  }

  // Pending requests first (newest first), followed by recent decided/expired requests
  const [pendingRows, recentRows] = await Promise.all([
    db
      .select()
      .from(enrollmentRequests)
      .where(eq(enrollmentRequests.status, "pending"))
      .orderBy(desc(enrollmentRequests.createdAt)),
    db
      .select()
      .from(enrollmentRequests)
      .where(ne(enrollmentRequests.status, "pending"))
      .orderBy(desc(enrollmentRequests.updatedAt))
      .limit(50),
  ]);

  return {
    pendingChanged: expiredCount > 0,
    items: [...pendingRows, ...recentRows].map(mapRowToPendingEnrollment),
  };
}

export async function approveEnrollmentRequest(params: {
  requestId: string;
  ownerUserId: string;
  rawBody: unknown;
  now?: Date;
}): Promise<{
  requestId: string;
  status: "approved";
  machineId: string;
  registrationId: string;
  name: string;
  keyFingerprint: string;
}> {
  const now = params.now ?? new Date();
  if (!UUID_RE.test(params.requestId)) {
    throw new EnrollmentHttpError(
      404,
      "NOT_FOUND",
      "Enrollment request not found",
    );
  }

  if (!params.rawBody || typeof params.rawBody !== "object") {
    throw new EnrollmentHttpError(
      400,
      "BAD_REQUEST",
      "Approval body must be a JSON object containing keyFingerprint",
    );
  }

  const body = params.rawBody as Record<string, unknown>;
  const rawFingerprint =
    typeof body.keyFingerprint === "string"
      ? body.keyFingerprint
      : typeof body.key_fingerprint === "string"
        ? body.key_fingerprint
        : "";
  const providedFingerprint = rawFingerprint.trim().toLowerCase();

  if (!providedFingerprint) {
    throw new EnrollmentHttpError(
      400,
      "MISSING_KEY_FINGERPRINT",
      "keyFingerprint is required to approve enrollment",
    );
  }

  let aliasOverride: string | null = null;
  if (body.name !== undefined && body.name !== null) {
    if (typeof body.name !== "string") {
      throw new EnrollmentHttpError(
        400,
        "BAD_REQUEST",
        "name must be a string",
      );
    }
    const trimmed = body.name.trim();
    if (trimmed.length === 0 || trimmed.length > 64) {
      throw new EnrollmentHttpError(
        400,
        "BAD_REQUEST",
        "name must be 1..64 characters",
      );
    }
    aliasOverride = trimmed;
  }

  const hasRustdeskOverride = body.rustdeskId !== undefined;
  let rustdeskOverride: string | null = null;
  if (hasRustdeskOverride) {
    const rdCheck = validateRustdeskIdInput(body.rustdeskId);
    if (!rdCheck.ok) {
      throw new EnrollmentHttpError(
        400,
        "INVALID_RUSTDESK_ID",
        rdCheck.message,
      );
    }
    rustdeskOverride = rdCheck.value;
  }

  let expiredDuringCheck = false;

  const result = await db.transaction(async (tx) => {
    const rows = await tx
      .select()
      .from(enrollmentRequests)
      .where(eq(enrollmentRequests.id, params.requestId))
      .for("update");

    const row = rows[0];
    if (!row) {
      throw new EnrollmentHttpError(
        404,
        "NOT_FOUND",
        "Enrollment request not found",
      );
    }

    if (row.status === "pending" && row.expiresAt.getTime() <= now.getTime()) {
      await tx
        .update(enrollmentRequests)
        .set({ status: "expired", updatedAt: now })
        .where(eq(enrollmentRequests.id, row.id));
      expiredDuringCheck = true;
      return null;
    }

    if (row.status !== "pending") {
      throw new EnrollmentHttpError(
        409,
        "NOT_PENDING",
        `Enrollment request is already ${row.status}`,
      );
    }

    // Strict key-swap guard: owner must approve the exact key fingerprint they verified
    if (providedFingerprint !== row.keyFingerprint.toLowerCase()) {
      throw new EnrollmentHttpError(
        409,
        "KEY_FINGERPRINT_MISMATCH",
        "Key fingerprint does not match the pending enrollment request",
      );
    }

    const conflictingRegs = await tx
      .select({ id: observerRegistrations.id })
      .from(observerRegistrations)
      .where(
        or(
          eq(observerRegistrations.pubkey, row.pubkey),
          eq(observerRegistrations.keyFingerprint, row.keyFingerprint),
        ),
      )
      .limit(1);

    if (conflictingRegs.length > 0) {
      throw new EnrollmentHttpError(
        409,
        "ALREADY_REGISTERED",
        "Public key is already bound to an observer registration",
      );
    }

    const inv = row.claimedInventory;
    const machineAlias = aliasOverride ?? row.claimedHostname;
    let rustdeskId: string | null = null;
    if (hasRustdeskOverride) {
      rustdeskId = rustdeskOverride;
    } else if (inv?.rustdesk_id) {
      const check = validateRustdeskIdInput(inv.rustdesk_id);
      rustdeskId = check.ok ? check.value : null;
    }

    const [createdMachine] = await tx
      .insert(machines)
      .values({
        alias: machineAlias,
        role: inv?.role ?? "machine",
        hostname: row.claimedHostname,
        os: row.claimedOs,
        osVersion: inv?.os_version ?? null,
        arch: inv?.arch ?? null,
        observerVersion: inv?.observer_version ?? null,
        rustdeskId: inv?.role === "collector" ? null : rustdeskId,
        connectivity: "unreachable",
        createdAt: now,
        updatedAt: now,
      })
      .returning();

    const [createdReg] = await tx
      .insert(observerRegistrations)
      .values({
        machineId: createdMachine!.id,
        enrollmentRequestId: row.id,
        installationId: row.installationId,
        pubkey: row.pubkey,
        keyFingerprint: row.keyFingerprint,
        status: "approved",
        approvedByUserId: params.ownerUserId,
        approvedAt: now,
        createdAt: now,
        updatedAt: now,
      })
      .returning();

    await tx
      .update(enrollmentRequests)
      .set({
        status: "approved",
        decidedByUserId: params.ownerUserId,
        decidedAt: now,
        updatedAt: now,
      })
      .where(eq(enrollmentRequests.id, row.id));

    return {
      requestId: row.id,
      status: "approved" as const,
      machineId: createdMachine!.id,
      registrationId: createdReg!.id,
      name: createdMachine!.alias,
      keyFingerprint: row.keyFingerprint,
    };
  });

  if (expiredDuringCheck || !result) {
    throw new EnrollmentHttpError(
      409,
      "EXPIRED",
      "Enrollment request has expired",
      expiredDuringCheck,
    );
  }

  return result;
}

export async function rejectEnrollmentRequest(params: {
  requestId: string;
  ownerUserId: string;
  now?: Date;
}): Promise<{
  requestId: string;
  status: "rejected";
  decidedAt: number;
}> {
  const now = params.now ?? new Date();
  if (!UUID_RE.test(params.requestId)) {
    throw new EnrollmentHttpError(
      404,
      "NOT_FOUND",
      "Enrollment request not found",
    );
  }

  let expiredDuringCheck = false;

  const result = await db.transaction(async (tx) => {
    const rows = await tx
      .select()
      .from(enrollmentRequests)
      .where(eq(enrollmentRequests.id, params.requestId))
      .for("update");

    const row = rows[0];
    if (!row) {
      throw new EnrollmentHttpError(
        404,
        "NOT_FOUND",
        "Enrollment request not found",
      );
    }

    if (row.status === "pending" && row.expiresAt.getTime() <= now.getTime()) {
      await tx
        .update(enrollmentRequests)
        .set({ status: "expired", updatedAt: now })
        .where(eq(enrollmentRequests.id, row.id));
      expiredDuringCheck = true;
      return null;
    }

    if (row.status !== "pending") {
      throw new EnrollmentHttpError(
        409,
        "NOT_PENDING",
        `Enrollment request is already ${row.status}`,
      );
    }

    await tx
      .update(enrollmentRequests)
      .set({
        status: "rejected",
        decidedByUserId: params.ownerUserId,
        decidedAt: now,
        updatedAt: now,
      })
      .where(eq(enrollmentRequests.id, row.id));

    return {
      requestId: row.id,
      status: "rejected" as const,
      decidedAt: now.getTime(),
    };
  });

  if (expiredDuringCheck || !result) {
    throw new EnrollmentHttpError(
      409,
      "EXPIRED",
      "Enrollment request has expired",
      expiredDuringCheck,
    );
  }

  return result;
}

/**
 * Helper to check if a set of statuses are valid enrollment filters.
 */
export const VALID_ENROLLMENT_STATUSES = new Set<string>([
  "pending",
  "approved",
  "rejected",
  "expired",
  "revoked",
]);
