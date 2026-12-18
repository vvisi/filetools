import type { ObsCleanupScanSnapshot, ObsCleanupScanStatus } from "@/lib/domain";
import { fileToolsClient } from "@/lib/tauri-client";
import { useObsScanController, type ObsScanController } from "@/features/browser/use-obs-scan-controller";

export function isActiveCleanupScanStatus(status: ObsCleanupScanStatus): boolean {
  return status === "running" || status === "cancelling";
}

export type ObsCleanupScanController = ObsScanController<ObsCleanupScanSnapshot>;

const cleanupScanClient = {
  start: (profileId: string, location: string) => fileToolsClient.startObsCleanupScan(profileId, location),
  get: (scanId: string) => fileToolsClient.getObsCleanupScan(scanId),
  cancel: (scanId: string) => fileToolsClient.cancelObsCleanupScan(scanId),
  subscribe: (scanId: string, onEvent: (snapshot: ObsCleanupScanSnapshot) => void) =>
    fileToolsClient.subscribeObsCleanupScan(scanId, onEvent),
};

export function useObsCleanupScan(): ObsCleanupScanController {
  return useObsScanController(cleanupScanClient, isActiveCleanupScanStatus);
}
