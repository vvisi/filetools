import type { ObsIntegrityScanSnapshot, ObsIntegrityScanStatus } from "@/lib/domain";
import { fileToolsClient } from "@/lib/tauri-client";
import { useObsScanController, type ObsScanController } from "@/features/browser/use-obs-scan-controller";

export function isActiveIntegrityScanStatus(status: ObsIntegrityScanStatus): boolean {
  return status === "running" || status === "cancelling";
}

export type ObsIntegrityScanController = ObsScanController<ObsIntegrityScanSnapshot>;

const integrityScanClient = {
  start: (profileId: string, location: string, force = false) => fileToolsClient.startObsIntegrityScan(profileId, location, force),
  get: (scanId: string) => fileToolsClient.getObsIntegrityScan(scanId),
  cancel: (scanId: string) => fileToolsClient.cancelObsIntegrityScan(scanId),
  subscribe: (scanId: string, onEvent: (snapshot: ObsIntegrityScanSnapshot) => void) =>
    fileToolsClient.subscribeObsIntegrityScan(scanId, onEvent),
};

export function useObsIntegrityScan(): ObsIntegrityScanController {
  return useObsScanController(integrityScanClient, isActiveIntegrityScanStatus);
}
