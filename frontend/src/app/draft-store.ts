import { create } from "zustand";

export interface TransferDraftState {
  operation: "copy" | "sync" | "statistics";
  source: string;
  destination: string;
  maxRetries: number | null;
  recursive: boolean;
  concurrencyMode: "auto" | "manual";
  filesystemWorkers: number | null;
  awsS3MaxConcurrentRequests: number | null;
}

interface DraftStore {
  transfer: TransferDraftState;
  setTransfer: (draft: TransferDraftState) => void;
}

export const initialTransferDraft: TransferDraftState = {
  operation: "copy",
  source: "",
  destination: "",
  maxRetries: null,
  recursive: true,
  concurrencyMode: "auto",
  filesystemWorkers: 4,
  awsS3MaxConcurrentRequests: 10,
};

export const useDraftStore = create<DraftStore>((set) => ({
  transfer: initialTransferDraft,
  setTransfer: (transfer) => set({ transfer }),
}));
