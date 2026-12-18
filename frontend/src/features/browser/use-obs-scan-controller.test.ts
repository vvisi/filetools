import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useObsScanController, type ObsScanSnapshotLike } from "./use-obs-scan-controller";

const active = (status: string) => ["running", "cancelling"].includes(status);
const snapshot = (status: string, revision: number, scan_id = "a") => ({ scan_id, status, revision, elapsed_ms: 0 });
function harness() {
  const dispose = vi.fn(async () => undefined);
  const client = {
    start: vi.fn(async () => snapshot("running", 1)),
    get: vi.fn(async () => snapshot("cancelled", 4)),
    cancel: vi.fn(async () => snapshot("cancelling", 2)),
    subscribe: vi.fn<(id: string, handler: (value: ObsScanSnapshotLike) => void) => Promise<typeof dispose>>(async () => dispose),
  };
  const { result } = renderHook(() => useObsScanController(client, active));
  return { result, client, dispose };
}

describe("scan cancellation", () => {
  afterEach(() => vi.useRealTimers());
  it("keeps cancellation visible through a late running event and polls a lost terminal event", async () => {
    vi.useFakeTimers();
    const { result, client, dispose } = harness();
    await act(() => result.current.start("default", "folder"));
    const send = client.subscribe.mock.calls[0]![1];
    await act(() => result.current.cancel());
    act(() => send(snapshot("running", 3)));
    expect(result.current.status).toBe("cancelling");
    await act(() => result.current.cancel());
    expect(client.cancel).toHaveBeenCalledOnce();
    await act(async () => { await vi.advanceTimersByTimeAsync(510); });
    expect(result.current.status).toBe("cancelled");
    expect(dispose).toHaveBeenCalledOnce();
    act(() => send(snapshot("running", 5)));
    await act(async () => { await vi.advanceTimersByTimeAsync(6000); });
    expect(client.get).toHaveBeenCalledOnce();
    expect(result.current.status).toBe("cancelled");
  });

  it("does not let a stale cancellation error affect the next scan", async () => {
    const { result, client } = harness();
    let reject!: (reason: Error) => void;
    client.cancel.mockImplementationOnce(() => new Promise((_, fail) => { reject = fail; }));
    await act(() => result.current.start("default", "folder"));
    act(() => { void result.current.cancel(); });
    act(() => client.subscribe.mock.calls[0]![1](snapshot("cancelled", 2)));
    client.start.mockResolvedValueOnce(snapshot("running", 1, "b"));
    await act(() => result.current.start("default", "folder"));
    await act(async () => reject(new Error("late failure")));
    expect(result.current.snapshot?.scan_id).toBe("b");
    expect(result.current.error).toBeNull();
  });

  it("recovers when subscription fails and never overlaps refresh calls", async () => {
    vi.useFakeTimers();
    const { result, client } = harness();
    client.subscribe.mockRejectedValueOnce(new Error("unavailable"));
    let resolve!: (value: ObsScanSnapshotLike) => void;
    client.get.mockImplementationOnce(() => new Promise(complete => { resolve = complete; }));
    await act(() => result.current.start("default", "folder"));
    await act(async () => { await vi.advanceTimersByTimeAsync(9000); });
    await act(() => result.current.refresh());
    expect(client.get).toHaveBeenCalledOnce();
    await act(async () => resolve(snapshot("succeeded", 2)));
    expect(result.current.status).toBe("succeeded");
    expect(result.current.error).toBeNull();
  });
});
