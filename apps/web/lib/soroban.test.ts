import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const CONTRACT_ID = "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD2KM";
const ADDRESS = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";
const PASSPHRASE = "Test SDF Network ; September 2015";

const rpcMocks = vi.hoisted(() => ({
  getAccount: vi.fn(),
  simulateTransaction: vi.fn(),
  sendTransaction: vi.fn(),
  isSimulationError: vi.fn(),
  assembleTransaction: vi.fn(),
}));

const freighterMocks = vi.hoisted(() => ({
  getNetworkDetails: vi.fn(),
  signTransaction: vi.fn(),
}));

vi.mock("@stellar/stellar-sdk", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@stellar/stellar-sdk")>();
  class FakeServer {
    getAccount = rpcMocks.getAccount;
    simulateTransaction = rpcMocks.simulateTransaction;
    sendTransaction = rpcMocks.sendTransaction;
  }
  return {
    ...actual,
    rpc: {
      ...actual.rpc,
      Server: FakeServer,
      Api: { ...actual.rpc.Api, isSimulationError: rpcMocks.isSimulationError },
      assembleTransaction: rpcMocks.assembleTransaction,
    },
  };
});

vi.mock("@stellar/freighter-api", () => ({
  getNetworkDetails: freighterMocks.getNetworkDetails,
  signTransaction: freighterMocks.signTransaction,
}));

vi.mock("./contract-client", () => ({
  addressToScVal: vi.fn(() => "address-scval"),
  amountToScVal: vi.fn(() => "amount-scval"),
  MARKET_CONTRACT_ID: CONTRACT_ID,
}));

async function loadSoroban() {
  vi.resetModules();
  return import("./soroban");
}

describe("invokeContract", () => {
  beforeEach(() => {
    process.env.NEXT_PUBLIC_CONTRACT_ID = CONTRACT_ID;
    process.env.NEXT_PUBLIC_NETWORK_PASSPHRASE = PASSPHRASE;
    process.env.NEXT_PUBLIC_SOROBAN_RPC_URL = "https://rpc.example.test";

    rpcMocks.getAccount.mockResolvedValue({
      accountId: () => ADDRESS,
      sequenceNumber: () => "1",
      incrementSequenceNumber: () => {},
    });
    rpcMocks.simulateTransaction.mockResolvedValue({ ok: true });
    rpcMocks.isSimulationError.mockReturnValue(false);
    rpcMocks.assembleTransaction.mockReturnValue({
      build: () => ({ toXDR: () => "prepared-xdr" }),
    });
    rpcMocks.sendTransaction.mockResolvedValue({ hash: "abc123", status: "PENDING" });

    freighterMocks.getNetworkDetails.mockResolvedValue({
      networkPassphrase: PASSPHRASE,
    });
    freighterMocks.signTransaction.mockResolvedValue({
      signedTxXdr: "signed-xdr",
      error: undefined,
    });
  });

  afterEach(() => {
    delete process.env.NEXT_PUBLIC_CONTRACT_ID;
    delete process.env.NEXT_PUBLIC_NETWORK_PASSPHRASE;
    delete process.env.NEXT_PUBLIC_SOROBAN_RPC_URL;
  });

  it("runs the documented flow: network check, account fetch, build, simulate, sign, submit", async () => {
    const { invokeContract } = await loadSoroban();

    const result = await invokeContract("deposit", {
      amount: "100",
      address: ADDRESS,
    });

    expect(freighterMocks.getNetworkDetails).toHaveBeenCalledTimes(1);
    expect(rpcMocks.getAccount).toHaveBeenCalledWith(ADDRESS);
    expect(rpcMocks.simulateTransaction).toHaveBeenCalledTimes(1);
    expect(rpcMocks.assembleTransaction).toHaveBeenCalledTimes(1);
    expect(freighterMocks.signTransaction).toHaveBeenCalledWith("prepared-xdr", {
      networkPassphrase: PASSPHRASE,
      address: ADDRESS,
    });
    expect(rpcMocks.sendTransaction).toHaveBeenCalledTimes(1);
    expect(result).toEqual({ hash: "abc123" });
  });

  it("fails closed when Freighter is on the wrong network", async () => {
    freighterMocks.getNetworkDetails.mockResolvedValue({
      networkPassphrase: "Public Global Stellar Network ; September 2015",
    });
    const { invokeContract } = await loadSoroban();

    await expect(
      invokeContract("deposit", { amount: "100", address: ADDRESS }),
    ).rejects.toThrow(/does not match/);
    expect(rpcMocks.getAccount).not.toHaveBeenCalled();
    expect(freighterMocks.signTransaction).not.toHaveBeenCalled();
  });

  it("throws when simulation fails", async () => {
    rpcMocks.isSimulationError.mockReturnValue(true);
    rpcMocks.simulateTransaction.mockResolvedValue({ error: "boom" });
    const { invokeContract } = await loadSoroban();

    await expect(
      invokeContract("deposit", { amount: "100", address: ADDRESS }),
    ).rejects.toThrow("Simulation failed: boom");
    expect(freighterMocks.signTransaction).not.toHaveBeenCalled();
    expect(rpcMocks.sendTransaction).not.toHaveBeenCalled();
  });

  it("throws when Freighter signing returns an error", async () => {
    freighterMocks.signTransaction.mockResolvedValue({
      signedTxXdr: "",
      error: { message: "User declined" },
    });
    const { invokeContract } = await loadSoroban();

    await expect(
      invokeContract("deposit", { amount: "100", address: ADDRESS }),
    ).rejects.toThrow("User declined");
    expect(rpcMocks.sendTransaction).not.toHaveBeenCalled();
  });
});
