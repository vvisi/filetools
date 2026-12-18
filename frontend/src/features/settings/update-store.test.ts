import { beforeEach, describe, expect, it, vi } from "vitest";
import { useUpdates } from "./update-store";

const client = vi.hoisted(() => ({ getUpdateSource: vi.fn(), saveUpdateSource: vi.fn(), checkAppUpdate: vi.fn(), downloadAppUpdate: vi.fn(), applyAppUpdate: vi.fn(), discardAppUpdate: vi.fn() }));
vi.mock("@/lib/tauri-client", () => ({ fileToolsClient: client }));
const get = useUpdates.getState;
const version = "0.1.25";

describe("application updates", () => {
  beforeEach(() => {
    vi.resetAllMocks();
    useUpdates.setState({ phase: "idle", loaded: true, source: { kind: "github" }, auto: true, version: null, problem: "" });
    client.checkAppUpdate.mockResolvedValue({ version, installed: true });
    client.downloadAppUpdate.mockResolvedValue(true);
  });
  it("makes no request until a source is configured", async () => {
    useUpdates.setState({ loaded: false, source: null });
    client.getUpdateSource.mockResolvedValue(null);
    await Promise.all([get().loadSource(), get().loadSource()]);
    await get().check();
    expect(client.getUpdateSource).toHaveBeenCalledOnce();
    expect(client.checkAppUpdate).not.toHaveBeenCalled();
  });
  it("drops a late installer and checks only the newly saved source", async () => {
    let finish!: (ready: boolean) => void;
    client.downloadAppUpdate.mockImplementationOnce(() => new Promise(done => { finish = done; }));
    const checking = get().check();
    await vi.waitFor(() => expect(client.downloadAppUpdate).toHaveBeenCalledOnce());
    client.checkAppUpdate.mockResolvedValueOnce({ version: null, installed: true });
    const source = { kind: "gitlab" as const, project: "https://gitlab.example.org/api/v4/projects/42" };
    await get().saveSource(source);
    finish(true);
    await checking;
    expect(get().source).toEqual(source);
    expect(get().phase).toBe("current");
    expect(client.applyAppUpdate).not.toHaveBeenCalled();
  });
  it("never falls back to another network after a failed save", async () => {
    client.saveUpdateSource.mockRejectedValueOnce({ code: "FT_APP_UPDATE", message: "无效地址" });
    await get().saveSource({ kind: "gitlab", project: "invalid" });
    expect(get().source).toEqual({ kind: "github" });
    expect(get().phase).toBe("error");
    expect(client.checkAppUpdate).not.toHaveBeenCalled();
  });
  it("waits for idle, then schedules only a verified download for normal exit", async () => {
    client.downloadAppUpdate.mockResolvedValueOnce(false);
    await get().check();
    expect(get().phase).toBe("waiting");
    expect(client.applyAppUpdate).not.toHaveBeenCalled();
    await get().download();
    expect(client.applyAppUpdate).toHaveBeenCalledWith(version, true);
    expect(get().phase).toBe("ready");
  });
  it("does not install an invalid or unavailable package", async () => {
    client.downloadAppUpdate.mockRejectedValueOnce({ code: "FT_APP_UPDATE", message: "签名验证失败" });
    await get().check();
    expect(get().problem).toBe("签名验证失败");
    expect(client.applyAppUpdate).not.toHaveBeenCalled();
  });
  it("ignores late completions after disabling automatic installation", async () => {
    let finish!: (ready: boolean) => void;
    client.downloadAppUpdate.mockImplementationOnce(() => new Promise(done => { finish = done; }));
    const checking = get().check();
    await vi.waitFor(() => expect(client.downloadAppUpdate).toHaveBeenCalledOnce());
    await get().toggle(false);
    finish(true);
    await checking;
    expect(client.discardAppUpdate).toHaveBeenCalledOnce();
    expect(client.applyAppUpdate).not.toHaveBeenCalled();
    expect(get().auto).toBe(false);
  });
  it("does not run a setup on a portable copy", async () => {
    const portableUrl = "https://example.org/filetools/FileTools-0.1.25-windows-portable.zip";
    client.checkAppUpdate.mockResolvedValueOnce({ version, installed: false, portableUrl });
    await get().check();
    expect(get().phase).toBe("portable");
    expect(get().portableUrl).toBe(portableUrl);
    expect(client.downloadAppUpdate).not.toHaveBeenCalled();
  });
  it("keeps the verified update ready when a transfer starts before installation", async () => {
    await get().check();
    client.applyAppUpdate.mockRejectedValueOnce({ code: "FT_APP_UPDATE_BUSY", message: "任务或扫描仍在运行，结束后即可安装。" });
    await get().install();
    expect(get().phase).toBe("ready");
    expect(get().problem).toContain("仍在运行");
    await get().install();
    expect(client.downloadAppUpdate).toHaveBeenCalledOnce();
    expect(client.applyAppUpdate).toHaveBeenLastCalledWith(version, false);
  });
  it("honors manual updates without registering an exit action", async () => {
    useUpdates.setState({ auto: false });
    await get().check();
    expect(client.downloadAppUpdate).not.toHaveBeenCalled();
    await get().download();
    expect(client.applyAppUpdate).not.toHaveBeenCalled();
    await get().install();
    expect(client.applyAppUpdate).toHaveBeenCalledWith(version, false);
  });
});
