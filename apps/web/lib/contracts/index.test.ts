import { describe, expect, it, vi } from "vitest";

// The generated Soroban bindings are build artifacts and are not checked in;
// stub them so this focused authz test can exercise `index.ts` standalone.
vi.mock("./market", () => ({}));
vi.mock("./treasury", () => ({}));
vi.mock("./outcome-token", () => ({}));
vi.mock("./resolution", () => ({}));

import {
  assertAuthorized,
  ContractCallError,
  ContractErrorCode,
  PRIVILEGED_ENTRYPOINTS,
  newCorrelationId,
  recordMoneyPathCall,
} from "./index";

function expectDenied(
  entrypoint: string,
  role: string | null | undefined,
  correlationId: string,
): void {
  let thrown: unknown;
  try {
    assertAuthorized(entrypoint, role, correlationId);
  } catch (error) {
    thrown = error;
  }

  expect(thrown).toBeInstanceOf(ContractCallError);
  const error = thrown as ContractCallError;
  expect(error.code).toBe(ContractErrorCode.UNAUTHORIZED);
  expect(error.correlationId).toBe(correlationId);
  expect(error.message).toContain(entrypoint);
}

describe("assertAuthorized", () => {
  it("denies every privileged entrypoint for non-admin roles with a typed error", () => {
    expect(PRIVILEGED_ENTRYPOINTS.length).toBeGreaterThan(0);

    for (const entrypoint of PRIVILEGED_ENTRYPOINTS) {
      const correlationId = `cid-${entrypoint}`;
      for (const role of [null, undefined, "user"]) {
        expectDenied(entrypoint, role, correlationId);
      }
      expect(() => assertAuthorized(entrypoint, "admin", correlationId)).not.toThrow();
    }
  });

  it("treats entrypoints outside the privileged list as unprivileged", () => {
    expect(() =>
      assertAuthorized("not_a_privileged_entrypoint", "user", "cid-unlisted"),
    ).not.toThrow();
  });

  it("throws a typed ContractCallError with UNAUTHORIZED code on failure", () => {
    const entrypoint = PRIVILEGED_ENTRYPOINTS[0];
    const correlationId = "cid-typed-failure";

    let thrown: unknown;
    try {
      assertAuthorized(entrypoint, "user", correlationId);
    } catch (error) {
      thrown = error;
    }

    expect(thrown).toBeInstanceOf(ContractCallError);
    const error = thrown as ContractCallError;
    expect(error.name).toBe("ContractCallError");
    expect(error.code).toBe(ContractErrorCode.UNAUTHORIZED);
    expect(error.correlationId).toBe(correlationId);
    expect(error.message).toContain(entrypoint);
  });
});

describe("newCorrelationId", () => {
  it("generates a non-empty, unique correlation id per call", () => {
    const ids = Array.from({ length: 50 }, () => newCorrelationId());
    for (const id of ids) {
      expect(typeof id).toBe("string");
      expect(id.length).toBeGreaterThan(0);
    }
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("falls back to a cid- prefixed id when crypto.randomUUID is unavailable", () => {
    const original = globalThis.crypto;
    vi.stubGlobal("crypto", undefined);
    try {
      const id = newCorrelationId();
      expect(id.startsWith("cid-")).toBe(true);
      expect(id.length).toBeGreaterThan("cid-".length);
    } finally {
      vi.stubGlobal("crypto", original);
    }
  });

  it("passes the correlation id through to assertAuthorized failures", () => {
    const correlationId = newCorrelationId();
    expectDenied(PRIVILEGED_ENTRYPOINTS[0], "user", correlationId);
  });

  it("passes the correlation id through to recordMoneyPathCall logs", () => {
    const info = vi.spyOn(console, "info").mockImplementation(() => {});
    const correlationId = newCorrelationId();
    recordMoneyPathCall({
      entrypoint: "deposit_collateral",
      contractId: "C_TEST_CONTRACT",
      correlationId,
      outcome: "success",
    });
    expect(info).toHaveBeenCalledTimes(1);
    const payload = info.mock.calls[0]?.[1] as { correlationId?: string };
    expect(payload.correlationId).toBe(correlationId);
    info.mockRestore();
  });

  it("distinct calls yield distinct ids so replayed requests can be deduplicated", () => {
    expect(newCorrelationId()).not.toBe(newCorrelationId());
  });
});
