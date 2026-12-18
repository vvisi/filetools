import { useCallback, useEffect, useReducer, useRef, useState } from "react";

import { normalizeClientError, type FileToolsClientError } from "@/lib/errors";

/** Snapshot shape shared by the cleanup and integrity scan controllers. */
export interface ObsScanSnapshotLike {
  status: string;
  elapsed_ms: number;
  revision: number;
  scan_id: string;
}

/** Backend command surface a scan controller drives. */
export interface ObsScanControllerClient<S> {
  start(profileId: string, location: string, force?: boolean): Promise<S>;
  get(scanId: string): Promise<S>;
  cancel(scanId: string): Promise<S>;
  subscribe(scanId: string, onEvent: (snapshot: S) => void): Promise<() => Promise<void>>;
}

interface ScanControllerState<S> {
  snapshot: S | null;
  receivedAt: number;
  detailsOpen: boolean;
  starting: boolean;
  cancelRequested: boolean;
  error: FileToolsClientError | null;
}

type ScanControllerAction<S> =
  | { type: "start_requested" }
  | { type: "snapshot_replaced"; snapshot: S; receivedAt: number }
  | { type: "snapshot_received"; snapshot: S; receivedAt: number }
  | { type: "request_failed"; error: FileToolsClientError }
  | { type: "refresh_failed"; error: FileToolsClientError }
  | { type: "cancel_requested" }
  | { type: "open_details" }
  | { type: "close_details" }
  | { type: "cleared" };

function initialState<S>(): ScanControllerState<S> {
  return {
    snapshot: null,
    receivedAt: 0,
    detailsOpen: false,
    starting: false,
    cancelRequested: false,
    error: null,
  };
}

function scanControllerReducer<S extends ObsScanSnapshotLike>(
  state: ScanControllerState<S>,
  action: ScanControllerAction<S>,
): ScanControllerState<S> {
  switch (action.type) {
    case "start_requested":
      return { ...state, snapshot: null, detailsOpen: true, starting: true, cancelRequested: false, error: null };
    case "snapshot_replaced":
      return {
        ...state,
        snapshot: action.snapshot,
        receivedAt: action.receivedAt,
        detailsOpen: true,
        starting: false,
        // Both scan status enums encode "cancelling"; the reducer stays
        // generic and only mirrors the wire value.
        cancelRequested: action.snapshot.status === "cancelling",
        error: null,
      };
    case "snapshot_received":
      return {
        ...state,
        snapshot: action.snapshot,
        receivedAt: action.receivedAt,
        starting: false,
        cancelRequested: action.snapshot.status === "cancelling" || (state.cancelRequested && action.snapshot.status === "running"),
        error: null,
      };
    case "refresh_failed":
      return { ...state, error: action.error };
    case "request_failed":
      return { ...state, starting: false, cancelRequested: false, error: action.error };
    case "cancel_requested":
      return { ...state, cancelRequested: true, error: null };
    case "open_details":
      return { ...state, detailsOpen: true };
    case "close_details":
      return { ...state, detailsOpen: false };
    case "cleared":
      return initialState();
  }
}

interface ActiveSubscription {
  scanId: string;
  dispose: () => Promise<void>;
}

export interface ObsScanController<S extends ObsScanSnapshotLike> {
  snapshot: S | null;
  status: S["status"] | null;
  elapsedMs: number;
  detailsOpen: boolean;
  starting: boolean;
  cancelling: boolean;
  error: FileToolsClientError | null;
  start(profileId: string, location: string, force?: boolean): Promise<void>;
  refresh(): Promise<void>;
  cancel(): Promise<void>;
  openDetails(): void;
  closeDetails(): void;
  clear(): void;
  isCurrentSnapshot(scanId: string, revision: number): boolean;
}

/**
 * Shared lifecycle controller for read-only OBS scans (cleanup candidates,
 * image integrity). Mirrors one running scan per hook instance: start or
 * re-attach to the active scan, stream snapshots through a subscription,
 * support cancel, and keep the elapsed clock ticking while active.
 */
export function useObsScanController<S extends ObsScanSnapshotLike>(
  client: ObsScanControllerClient<S>,
  isActiveStatus: (status: S["status"]) => boolean,
): ObsScanController<S> {
  const [state, dispatch] = useReducer(scanControllerReducer<S>, undefined, initialState);
  const [clock, setClock] = useState(() => Date.now());
  const latestSnapshotRef = useRef<S | null>(null);
  const subscriptionRef = useRef<ActiveSubscription | null>(null);
  const generationRef = useRef(0);

  const disposeSubscription = useCallback(async (scanId?: string) => {
    const subscription = subscriptionRef.current;
    if (!subscription || (scanId && subscription.scanId !== scanId)) return;
    subscriptionRef.current = null;
    try {
      await subscription.dispose();
    } catch {
      return;
    }
  }, []);

  const applySnapshot = useCallback((snapshot: S, replace: boolean, expectedScanId?: string) => {
    if (expectedScanId && snapshot.scan_id !== expectedScanId) return false;
    const current = latestSnapshotRef.current;
    if (!replace) {
      if (!current || !isActiveStatus(current.status) || current.scan_id !== snapshot.scan_id || snapshot.revision <= current.revision) return false;
    }
    latestSnapshotRef.current = snapshot;
    const receivedAt = Date.now();
    setClock(receivedAt);
    dispatch({ type: replace ? "snapshot_replaced" : "snapshot_received", snapshot, receivedAt });
    if (!isActiveStatus(snapshot.status)) void disposeSubscription(snapshot.scan_id);
    return true;
  }, [disposeSubscription, isActiveStatus]);

  const subscribe = useCallback(async (scanId: string, generation: number) => {
    try {
      const dispose = await client.subscribe(scanId, (snapshot) => {
        if (generationRef.current !== generation) return;
        applySnapshot(snapshot, false, scanId);
      });
      if (generationRef.current !== generation || latestSnapshotRef.current?.scan_id !== scanId) {
        await dispose();
        return;
      }
      subscriptionRef.current = { scanId, dispose };
      const current = latestSnapshotRef.current;
      if (current && !isActiveStatus(current.status)) await disposeSubscription(scanId);
    } catch (error) {
      if (generationRef.current === generation && latestSnapshotRef.current?.scan_id === scanId && isActiveStatus(latestSnapshotRef.current.status)) {
        dispatch({ type: "refresh_failed", error: normalizeClientError(error) });
      }
    }
  }, [applySnapshot, client, disposeSubscription, isActiveStatus]);

  const start = useCallback(async (profileId: string, location: string, force = false) => {
    const current = latestSnapshotRef.current;
    if (state.starting || (current && isActiveStatus(current.status))) {
      dispatch({ type: "open_details" });
      return;
    }
    latestSnapshotRef.current = null;
    dispatch({ type: "start_requested" });
    const generation = ++generationRef.current;
    await disposeSubscription();
    if (generationRef.current !== generation) return;
    try {
      const snapshot = await client.start(profileId, location, force);
      if (generationRef.current !== generation) return;
      applySnapshot(snapshot, true);
      if (isActiveStatus(snapshot.status)) await subscribe(snapshot.scan_id, generation);
    } catch (error) {
      if (generationRef.current === generation) {
        dispatch({ type: "request_failed", error: normalizeClientError(error) });
      }
    }
  }, [applySnapshot, client, disposeSubscription, isActiveStatus, state.starting, subscribe]);

  const refreshing = useRef<number | null>(null);
  const refresh = useCallback(async () => {
    const current = latestSnapshotRef.current;
    const generation = generationRef.current;
    if (!current || refreshing.current === generation) return;
    refreshing.current = generation;
    try {
      const snapshot = await client.get(current.scan_id);
      if (generation === generationRef.current) applySnapshot(snapshot, false, current.scan_id);
    } catch (error) {
      if (generation === generationRef.current && latestSnapshotRef.current === current) {
        dispatch({ type: "refresh_failed", error: normalizeClientError(error) });
      }
    } finally {
      if (refreshing.current === generation) refreshing.current = null;
    }
  }, [applySnapshot, client]);

  // A final event can arrive before subscription, or be lost while IPC is busy.
  const activeId = state.snapshot && isActiveStatus(state.snapshot.status) ? state.snapshot.scan_id : null;
  const delay = state.cancelRequested ? 500 : state.error ? 1800 : 5000;
  useEffect(() => {
    if (!activeId) return;
    let disposed = false;
    let timer: number;
    async function poll() {
      await refresh();
      if (!disposed) timer = window.setTimeout(poll, delay);
    }
    timer = window.setTimeout(poll, delay);
    return () => { disposed = true; window.clearTimeout(timer); };
  }, [activeId, delay, refresh]);

  const cancel = useCallback(async () => {
    const current = latestSnapshotRef.current;
    if (!current || !isActiveStatus(current.status) || state.cancelRequested) return;
    const generation = generationRef.current;
    dispatch({ type: "cancel_requested" });
    try {
      const snapshot = await client.cancel(current.scan_id);
      if (generation === generationRef.current) applySnapshot(snapshot, false, current.scan_id);
    } catch (error) {
      const latest = latestSnapshotRef.current;
      if (generation === generationRef.current && latest?.scan_id === current.scan_id && latest.status === "running") {
        dispatch({ type: "request_failed", error: normalizeClientError(error) });
      }
    }
  }, [applySnapshot, client, isActiveStatus, state.cancelRequested]);

  const openDetails = useCallback(() => dispatch({ type: "open_details" }), []);
  const closeDetails = useCallback(() => dispatch({ type: "close_details" }), []);
  const clear = useCallback(() => {
    generationRef.current += 1;
    latestSnapshotRef.current = null;
    void disposeSubscription();
    dispatch({ type: "cleared" });
  }, [disposeSubscription]);
  const isCurrentSnapshot = useCallback((scanId: string, revision: number) => (
    latestSnapshotRef.current?.scan_id === scanId && latestSnapshotRef.current.revision === revision
  ), []);

  useEffect(() => {
    const snapshot = state.snapshot;
    if (snapshot === null) return;
    const status = state.cancelRequested && snapshot.status === "running" ? "cancelling" : snapshot.status;
    if (!isActiveStatus(status)) return;
    const interval = window.setInterval(() => setClock(Date.now()), 1000);
    return () => window.clearInterval(interval);
  }, [isActiveStatus, state.cancelRequested, state.snapshot]);

  useEffect(() => () => {
    generationRef.current += 1;
    void disposeSubscription();
  }, [disposeSubscription]);

  const snapshot = state.snapshot;
  // "cancelling" exists in every scan status enum; the cast keeps the
  // controller generic without widening the caller-facing union.
  const status = snapshot === null
    ? null
    : state.cancelRequested && snapshot.status === "running"
      ? "cancelling" as S["status"]
      : snapshot.status;
  const elapsedMs = snapshot
    ? snapshot.elapsed_ms + (status !== null && isActiveStatus(status) ? Math.max(0, clock - state.receivedAt) : 0)
    : 0;

  return {
    snapshot,
    status,
    elapsedMs,
    detailsOpen: state.detailsOpen,
    starting: state.starting,
    cancelling: status === "cancelling",
    error: state.error,
    start,
    refresh,
    cancel,
    openDetails,
    closeDetails,
    clear,
    isCurrentSnapshot,
  };
}
