import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const { clientMock, downloadBytesMock } = vi.hoisted(() => ({
  clientMock: {
    exportObsIntegrityScan: vi.fn(),
  },
  downloadBytesMock: vi.fn(),
}));

vi.mock("@/lib/tauri-client", () => ({ fileToolsClient: clientMock }));
vi.mock("@/lib/export", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  downloadBytes: downloadBytesMock,
}));

import { IntegrityScanPanel } from "@/features/browser/integrity-scan-panel";
import type { ObsIntegrityScanController } from "@/features/browser/use-obs-integrity-scan";
import type { ObsIntegrityScanSnapshot } from "@/lib/domain";

const profileId = "11111111-1111-4111-8111-111111111111";
const scanId = "44444444-4444-4444-8444-444444444444";

function makeSnapshot(overrides: Partial<ObsIntegrityScanSnapshot> = {}): ObsIntegrityScanSnapshot {
  return {
    scan_id: scanId,
    revision: 3,
    profile_id: profileId,
    location: "s3://example-bucket/photos/",
    status: "succeeded",
    resumed: false,
    shards_total: 1,
    shards_done: 1,
    pages_listed: 2,
    objects_listed: 10,
    objects_matched: 4,
    objects_checked: 4,
    problems_found: 3,
    problems_retained: 2,
    probe_bytes_read: 90_000,
    elapsed_ms: 4200,
    result: {
      profile_id: profileId,
      location: "s3://example-bucket/photos/",
      objects_listed: 10,
      objects_matched: 4,
      objects_skipped_extension: 6,
      probe_bytes_read: 90_000,
      counts: {
        ok: 1,
        zero_byte: 0,
        too_small: 0,
        not_image: 0,
        truncated: 1,
        suspected_truncated: 1,
        unsupported: 0,
        check_failed: 1,
      },
      problems: [
        {
          key: "photos/stripes.tif",
          size: 4096,
          etag: "\"etag-1\"",
          format: "tiff",
          verdict: "truncated",
          detail: "TIFF declares image data beyond the end of the object",
        },
        {
          key: "photos/cut.jpg",
          size: 1000,
          etag: null,
          format: "jpeg",
          verdict: "suspected_truncated",
          detail: "JPEG EOI marker FF D9 not found in the final 4096 bytes",
        },
      ],
      problems_truncated: 0,
    },
    error: null,
    ...overrides,
  };
}

function makeController(snapshot: ObsIntegrityScanSnapshot, overrides: Partial<ObsIntegrityScanController> = {}): ObsIntegrityScanController {
  return {
    snapshot,
    status: snapshot.status,
    elapsedMs: snapshot.elapsed_ms,
    detailsOpen: true,
    starting: false,
    cancelling: false,
    error: null,
    start: vi.fn(),
    refresh: vi.fn(),
    cancel: vi.fn(),
    openDetails: vi.fn(),
    closeDetails: vi.fn(),
    clear: vi.fn(),
    isCurrentSnapshot: vi.fn(() => true),
    ...overrides,
  };
}

function renderPanel(controller: ObsIntegrityScanController, contextMatches = true, profileMatches = true) {
  return render(<IntegrityScanPanel
    controller={controller}
    contextMatches={contextMatches}
    profileMatches={profileMatches}
    onNavigateBack={vi.fn()}
    onGoToSettings={vi.fn()}
    onRescan={vi.fn()}
    rescanDisabled={false}
  />);
}

describe("IntegrityScanPanel", () => {
  beforeEach(() => {
    clientMock.exportObsIntegrityScan.mockReset();
    downloadBytesMock.mockReset();
  });

  it("renders nothing without a snapshot", () => {
    const controller = makeController(makeSnapshot(), { snapshot: null, status: null });
    const { container } = renderPanel(controller);
    expect(container).toBeEmptyDOMElement();
  });

  it("shows the problem table, verdict chips and export actions for a succeeded scan", async () => {
    clientMock.exportObsIntegrityScan.mockResolvedValue(new Uint8Array([104, 105]));
    renderPanel(makeController(makeSnapshot()));

    expect(screen.getByText("图片完整性扫描")).toBeInTheDocument();
    expect(screen.getByText("photos/stripes.tif")).toBeInTheDocument();
    expect(screen.getByText("photos/cut.jpg")).toBeInTheDocument();
    expect(screen.getByText("截断 1")).toBeInTheDocument();
    expect(screen.getByText("疑似截断 1")).toBeInTheDocument();
    expect(screen.getByText("读取失败 1")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "导出 CSV" }));
    await waitFor(() => expect(clientMock.exportObsIntegrityScan).toHaveBeenCalledWith(scanId, "csv"));
    await waitFor(() => expect(downloadBytesMock).toHaveBeenCalledWith(
      new Uint8Array([104, 105]),
      expect.stringContaining(".csv"),
      "text/csv;charset=utf-8",
    ));
  });

  it("filters the problem table by verdict chip", () => {
    renderPanel(makeController(makeSnapshot()));
    fireEvent.click(screen.getByRole("button", { name: "截断 1" }));
    expect(screen.getByText("photos/stripes.tif")).toBeInTheDocument();
    expect(screen.queryByText("photos/cut.jpg")).not.toBeInTheDocument();
  });

  it("keeps an out-of-context scan as a background banner", () => {
    renderPanel(makeController(makeSnapshot()), false, true);
    expect(screen.getByText("图片完整性扫描")).toBeInTheDocument();
    expect(screen.queryByText("photos/stripes.tif")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "返回查看结果" })).toBeInTheDocument();
  });

  it("surfaces export failures inline", async () => {
    clientMock.exportObsIntegrityScan.mockRejectedValue(new Error("导出通道不可用"));
    renderPanel(makeController(makeSnapshot()));
    fireEvent.click(screen.getByRole("button", { name: "导出 JSON" }));
    expect(await screen.findByText("导出通道不可用")).toBeInTheDocument();
  });

  it("explains a provider failure without exposing raw diagnostics", () => {
    const snapshot = makeSnapshot({ status: "failed", result: null, error: { code: "FT_OBS_SERVICE_ERROR", message: "unexpected error from upstream" } });
    renderPanel(makeController(snapshot));
    expect(screen.getByText("云端暂时不可用，请检查网络或稍后重试。")).toBeVisible();
    expect(screen.queryByText(/unexpected error/)).not.toBeInTheDocument();
  });

  it("shows running controls while the scan is active", () => {
    const snapshot = makeSnapshot({ status: "running", result: null, revision: 1, error: null, problems_found: 1, problems_retained: 0 });
    renderPanel(makeController(snapshot, { status: "running", cancelling: false }));
    expect(screen.getByRole("button", { name: "取消扫描" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "后台运行" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "导出 CSV" })).not.toBeInTheDocument();
  });
});
