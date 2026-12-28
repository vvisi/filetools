import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ToastProvider } from "@/components/ui/toast";
import type { ObsProfile } from "@/lib/domain";
import { normalizeClientError } from "@/lib/errors";
import { appVersion } from "@/lib/version";

const { clientMock } = vi.hoisted(() => ({
  clientMock: {
    getUpdateSource: vi.fn(),
    saveUpdateSource: vi.fn(),
    checkAppUpdate: vi.fn(),
    getSettings: vi.fn(),
    saveSettings: vi.fn(),
    applyRetention: vi.fn(),
    getCapabilities: vi.fn(),
    getAwsCliStatus: vi.fn(),
    ensureAwsCliReady: vi.fn(),
    listProfiles: vi.fn(),
    listAwsSharedProfiles: vi.fn(),
    saveProfile: vi.fn(),
    deleteProfile: vi.fn(),
    validateObsProfileReadonly: vi.fn(),
    selectLocalPath: vi.fn(),
  },
}));

vi.mock("@/lib/tauri-client", () => ({ fileToolsClient: clientMock }));

import { useUpdates } from "./update-store";
import { SettingsPage } from "@/features/settings/settings-page";
import { platformSecretReference } from "@/features/settings/profile-secrets";

const settings = {
  aws_cli_source: "custom" as const,
  aws_cli_path: "C:\\Tools\\AWSCLIV2\\aws.exe",
  active_obs_profile_id: "11111111-1111-4111-8111-111111111111",
  successful_task_retention_days: 30,
  failed_task_retention_days: 90,
  log_retention_days: 7,
  command_timeout_seconds: 3600,
  max_retries: 3,
};

const sharedProfile: ObsProfile = {
  id: "11111111-1111-4111-8111-111111111111",
  name: "共享配置",
  kind: { kind: "aws_shared_profile" },
  endpoint: "http://obs.example.com",
  default_bucket: "shared-bucket",
  aws: {
    region: "us-east-1",
    addressing_style: "path",
    tls: { verify: true },
    shared_profile: { name: "obs" },
    migration_state: "ready",
  },
  created_at: "2026-08-12T00:00:00Z",
};

const managedProfile: ObsProfile = {
  id: "22222222-2222-4222-8222-222222222222",
  name: "托管配置",
  kind: { kind: "managed_windows_secret", secret_ref: "dpapi:22222222-2222-4222-8222-222222222222" },
  endpoint: "https://obs.example.com",
  default_bucket: "managed-bucket",
  default_args: [],
  created_at: "2026-08-12T00:00:00Z",
};

const environmentProfile: ObsProfile = {
  id: "00000000-0000-4000-8000-000000000001",
  name: "环境变量",
  kind: { kind: "environment" },
  endpoint: "https://obs.env.example.com",
  default_bucket: "environment-bucket",
  default_args: [],
  created_at: "2026-08-12T00:00:00Z",
};

describe("SettingsPage", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useUpdates.setState({ phase: "idle", source: null, loaded: false, auto: true, problem: "" });
    clientMock.getUpdateSource.mockResolvedValue(null);
    clientMock.checkAppUpdate.mockResolvedValue({ version: null, installed: true });
    clientMock.getSettings.mockResolvedValue(settings);
    clientMock.getCapabilities.mockResolvedValue({
      platform: "windows",
      windowsV1: true,
      supportsLocal: true,
      supportsObs: true,
      supportsCleanup: true,
      supportsJsonExport: true,
      supportsCsvExport: true,
    });
    clientMock.getAwsCliStatus.mockResolvedValue({
      sourceMode: "custom",
      resolvedSource: "custom",
      executablePath: "\\\\?\\C:\\Tools\\AWSCLIV2\\aws.exe",
      version: "2.36.34",
      compatibility: "compatible",
      signatureVerified: true,
      ready: true,
      installerVersion: "2.36.34",
      message: "AWS CLI 2.36.34 is ready",
    });
    clientMock.listProfiles.mockResolvedValue([sharedProfile, managedProfile, environmentProfile]);
    clientMock.saveSettings.mockImplementation(async (value) => value);
    clientMock.applyRetention.mockResolvedValue({ deleted_tasks: 0, deleted_events: 0, deleted_records: 0, profiles_preserved: 3 });
    clientMock.saveProfile.mockResolvedValue(undefined);
    clientMock.deleteProfile.mockResolvedValue(undefined);
    vi.stubGlobal("crypto", { randomUUID: vi.fn(() => "33333333-3333-4333-8333-333333333333") });
  });

  it("renders the environment profile as read-only without profile actions", async () => {
    renderSettings();

    expect(await screen.findByRole("heading", { name: "设置" })).toBeVisible();
    expect(screen.getByLabelText("OBS 资源操作自动重试次数")).toHaveValue(3);
    expect(screen.getByText("0 表示关闭自动重试；1-5 表示首次执行后的额外尝试次数，适用于 OBS 复制、移动、删除、下载和同步。")).toBeVisible();
    const environmentRow = await screen.findByRole("group", { name: "环境变量 配置档" });
    expect(within(environmentRow).getByText("环境变量（只读）")).toBeVisible();
    expect(within(environmentRow).getByText("只读")).toBeVisible();
    expect(within(environmentRow).queryByRole("button", { name: "编辑" })).not.toBeInTheDocument();
    expect(within(environmentRow).queryByRole("button", { name: "删除" })).not.toBeInTheDocument();
  });

  it("accepts seven days for the command timeout and rejects longer intervals", async () => {
    const user = userEvent.setup();
    renderSettings();
    const timeout = await screen.findByLabelText("命令超时（秒）");
    expect(timeout).toHaveAttribute("max", "604800");
    await user.clear(timeout);
    await user.type(timeout, "604801");
    expect(timeout).toBeInvalid();
    await user.clear(timeout);
    await user.type(timeout, "604800");
    await user.click(screen.getByRole("button", { name: "保存设置" }));
    await waitFor(() => expect(clientMock.saveSettings).toHaveBeenCalledWith(expect.objectContaining({ command_timeout_seconds: 604800 })));
  });

  it("renders AWS CLI paths without the Windows verbatim prefix", async () => {
    renderSettings();

    expect(await screen.findByText("C:\\Tools\\AWSCLIV2\\aws.exe")).toBeVisible();
    expect(screen.queryByText(/\\\\\?\\C:\\Tools\\AWSCLIV2\\aws\.exe/u)).not.toBeInTheDocument();
  });

  it("shows the application version in the About card", async () => {
    renderSettings();

    expect(await screen.findByText(`v${appVersion}`)).toBeVisible();
    expect(screen.getByRole("checkbox", { name: "自动检查并更新" })).toBeVisible();
    expect(screen.getByRole("button", { name: "检查更新" })).toBeDisabled();
  });

  it("lets the user pick an intranet project or the GitHub source repository", async () => {
    const user = userEvent.setup();
    renderSettings();
    await user.selectOptions(await screen.findByLabelText("更新来源"), "gitlab");
    expect(screen.getByRole("button", { name: "保存并检查" })).toBeDisabled();
    const project = "https://gitlab.example.org/api/v4/projects/42";
    await user.type(screen.getByLabelText("GitLab 项目 API 地址"), project);
    await user.click(screen.getByRole("button", { name: "保存并检查" }));
    expect(clientMock.saveUpdateSource).toHaveBeenCalledWith({ kind: "gitlab", project });
    await user.selectOptions(screen.getByLabelText("更新来源"), "github");
    expect(screen.getByText(/gh auth login/u)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "保存并检查" }));
    expect(clientMock.saveUpdateSource).toHaveBeenLastCalledWith({ kind: "github" });
    expect(clientMock.checkAppUpdate).toHaveBeenCalledTimes(2);
    expect(screen.queryByLabelText("GitLab 项目 API 地址")).not.toBeInTheDocument();
  });

  it("shows the installer diagnosis returned by the IPC client after automatic install fails", async () => {
    const user = userEvent.setup();
    clientMock.getAwsCliStatus.mockResolvedValue({
      sourceMode: "managed_installer",
      resolvedSource: null,
      executablePath: null,
      version: null,
      compatibility: "incompatible",
      signatureVerified: false,
      ready: false,
      installerVersion: "2.36.34",
      message: "未发现 aws.exe",
    });
    clientMock.ensureAwsCliReady.mockRejectedValue(normalizeClientError({
      code: "FT_AWS_CLI_INSTALL_FAILED",
      message: "AWS CLI installation failed: Windows Installer returned code 1603. Diagnostic log: C:\\Temp\\FileTools-aws-cli-install.log",
    }));
    renderSettings();
    await user.click(await screen.findByRole("button", { name: "自动安装" }));
    expect(await screen.findByText(/Windows Installer 返回 1603/u)).toBeVisible();
    expect(screen.queryByText("AWS CLI 自动安装失败，请重试；若仍失败，请检查 Windows Installer 状态或安装日志。")).not.toBeInTheDocument();
    expect(clientMock.ensureAwsCliReady).toHaveBeenCalledOnce();
  });

  it("requires an AWS profile name before saving a shared profile", async () => {
    const user = userEvent.setup();
    renderSettings();

    await user.click(await screen.findByRole("button", { name: "新建配置档" }));
    await user.type(screen.getByLabelText("配置档名称"), "缺少 profile 名称");
    await user.type(screen.getByLabelText("默认 OBS 桶"), "example-bucket");
    await user.type(screen.getByLabelText("OBS Endpoint"), "http://obs.example.com");
    await user.click(screen.getByRole("button", { name: "保存配置档" }));

    expect(await screen.findByText("AWS profile 名称不能为空。")).toBeVisible();
    expect(clientMock.saveProfile).not.toHaveBeenCalled();
  });

  it("rejects invalid default bucket paths before saving a profile", async () => {
    const user = userEvent.setup();
    renderSettings();

    await user.click(await screen.findByRole("button", { name: "新建配置档" }));
    await user.type(screen.getByLabelText("配置档名称"), "非法默认桶");
    await user.type(screen.getByLabelText("默认 OBS 桶"), "s3://example-bucket/path");
    await user.type(screen.getByLabelText("AWS profile 名称"), "obs");
    await user.type(screen.getByLabelText("OBS Endpoint"), "http://obs.example.com");
    await user.click(screen.getByRole("button", { name: "保存配置档" }));

    expect(await screen.findByText(/OBS 默认桶必须是/u)).toBeVisible();
    expect(clientMock.saveProfile).not.toHaveBeenCalled();
  });

  it("submits managed credentials and clears them only after success", async () => {
    let resolveSave: (() => void) | undefined;
    clientMock.saveProfile.mockImplementation(() => new Promise<void>((resolve) => { resolveSave = resolve; }));
    const user = userEvent.setup();
    renderSettings();

    await user.click(await screen.findByRole("button", { name: "新建配置档" }));
    await user.type(screen.getByLabelText("配置档名称"), "新托管配置");
    await user.selectOptions(screen.getByLabelText("配置档类型"), "managed_secret");
    await user.type(screen.getByLabelText("默认 OBS 桶"), "new-managed-bucket");
    await user.type(screen.getByLabelText("OBS Endpoint"), "https://obs.new.example.com");
    await user.type(screen.getByLabelText("Access Key（仅本次保存）"), "access-value");
    await user.type(screen.getByLabelText("Secret Key（仅本次保存）"), "secret-value");
    await user.type(screen.getByLabelText("Security Token（可选，仅本次保存）"), "token-value");
    await user.click(screen.getByRole("button", { name: "保存配置档" }));

    await waitFor(() => expect(clientMock.saveProfile).toHaveBeenCalledTimes(1));
    expect(clientMock.saveProfile).toHaveBeenCalledWith(
      expect.objectContaining({
        id: "33333333-3333-4333-8333-333333333333",
        endpoint: "https://obs.new.example.com",
        default_bucket: "new-managed-bucket",
        kind: { kind: "managed_secret", secret_ref: platformSecretReference("windows", "33333333-3333-4333-8333-333333333333") },
      }),
      { access_key: "access-value", secret_key: "secret-value", security_token: "token-value" },
    );
    expect(screen.getByRole("form", { name: "新建 OBS 配置档" })).toBeVisible();
    expect(screen.getByLabelText("Access Key（仅本次保存）")).toHaveValue("access-value");
    expect(screen.getByLabelText("Secret Key（仅本次保存）")).toHaveValue("secret-value");
    expect(screen.getByLabelText("Security Token（可选，仅本次保存）")).toHaveValue("token-value");

    resolveSave?.();
    await waitFor(() => expect(screen.queryByRole("form", { name: "新建 OBS 配置档" })).not.toBeInTheDocument());
  });

  it("retains managed credentials when saving fails", async () => {
    clientMock.saveProfile.mockRejectedValue({ code: "FT_UNKNOWN", message: "credential write failed" });
    const user = userEvent.setup();
    renderSettings();

    await user.click(await screen.findByRole("button", { name: "新建配置档" }));
    await user.type(screen.getByLabelText("配置档名称"), "失败托管配置");
    await user.selectOptions(screen.getByLabelText("配置档类型"), "managed_secret");
    await user.type(screen.getByLabelText("OBS Endpoint"), "https://obs.failed.example.com");
    await user.type(screen.getByLabelText("Access Key（仅本次保存）"), "access-value");
    await user.type(screen.getByLabelText("Secret Key（仅本次保存）"), "secret-value");
    await user.type(screen.getByLabelText("Security Token（可选，仅本次保存）"), "token-value");
    await user.click(screen.getByRole("button", { name: "保存配置档" }));

    expect(await screen.findByText("credential write failed")).toBeVisible();
    expect(screen.getByRole("form", { name: "新建 OBS 配置档" })).toBeVisible();
    expect(screen.getByLabelText("Access Key（仅本次保存）")).toHaveValue("access-value");
    expect(screen.getByLabelText("Secret Key（仅本次保存）")).toHaveValue("secret-value");
    expect(screen.getByLabelText("Security Token（可选，仅本次保存）")).toHaveValue("token-value");
  });

  it("keeps a legacy DPAPI profile unchanged until the user resaves credentials for the current platform", async () => {
    clientMock.getCapabilities.mockResolvedValue({
      platform: "linux",
      windowsV1: false,
      supportsLocal: true,
      supportsObs: true,
      supportsCleanup: true,
      supportsJsonExport: true,
      supportsCsvExport: true,
    });
    const user = userEvent.setup();
    const secretKey = ["secret", "value"].join("-");
    renderSettings();

    const managedRow = await screen.findByRole("group", { name: "托管配置 配置档" });
    expect(within(managedRow).getByText("Windows DPAPI（旧版）")).toBeVisible();
    await user.click(within(managedRow).getByRole("button", { name: "编辑" }));

    expect(await screen.findByText(/此旧配置档使用 Windows DPAPI/u)).toBeVisible();
    expect(screen.getByLabelText("配置档类型")).toHaveValue("managed_secret");
    expect(clientMock.saveProfile).not.toHaveBeenCalled();

    await user.type(screen.getByLabelText("Access Key（仅本次保存）"), "access-value");
    await user.type(screen.getByLabelText("Secret Key（仅本次保存）"), secretKey);
    await user.click(screen.getByRole("button", { name: "保存配置档" }));

    await waitFor(() => expect(clientMock.saveProfile).toHaveBeenCalledWith(
      expect.objectContaining({
        id: managedProfile.id,
        kind: { kind: "managed_secret", secret_ref: platformSecretReference("linux", managedProfile.id) },
      }),
      { access_key: "access-value", secret_key: secretKey, security_token: null },
    ));
  });

  it("updates existing profiles and confirms before deletion", async () => {
    const user = userEvent.setup();
    renderSettings();

    const sharedRow = await screen.findByRole("group", { name: "共享配置 配置档" });
    await user.click(within(sharedRow).getByRole("button", { name: "编辑" }));
    const nameInput = screen.getByLabelText("配置档名称");
    await user.clear(nameInput);
    await user.type(nameInput, "共享配置已更新");
    await user.click(screen.getByRole("button", { name: "保存配置档" }));
    await waitFor(() => expect(clientMock.saveProfile).toHaveBeenCalledWith(
      expect.objectContaining({
        id: sharedProfile.id,
        name: "共享配置已更新",
        kind: sharedProfile.kind,
        aws: expect.objectContaining({ shared_profile: expect.objectContaining({ name: "obs" }) }),
      }),
      null,
    ));

    const managedRow = screen.getByRole("group", { name: "托管配置 配置档" });
    await user.click(within(managedRow).getByRole("button", { name: "删除" }));
    expect(screen.getByRole("dialog", { name: "删除 OBS 配置档" })).toBeVisible();
    expect(clientMock.deleteProfile).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "确认删除" }));
    await waitFor(() => expect(clientMock.deleteProfile).toHaveBeenCalledWith(managedProfile.id));
  });

  it("owns active profile switching and clears a deleted active profile", async () => {
    const user = userEvent.setup();
    renderSettings();

    expect(await screen.findByLabelText("活动 OBS 配置")).toHaveValue(sharedProfile.id);
    expect(within(screen.getByRole("group", { name: "共享配置 配置档" })).getByText("当前使用")).toBeVisible();
    await user.selectOptions(screen.getByLabelText("活动 OBS 配置"), managedProfile.id);
    await user.click(screen.getByRole("button", { name: "保存设置" }));
    await waitFor(() => expect(clientMock.saveSettings).toHaveBeenCalledWith(expect.objectContaining({ active_obs_profile_id: managedProfile.id })));

    clientMock.getSettings.mockResolvedValueOnce({ ...settings, active_obs_profile_id: null });
    const managedRow = screen.getByRole("group", { name: "托管配置 配置档" });
    await user.click(within(managedRow).getByRole("button", { name: "删除" }));
    await user.click(screen.getByRole("button", { name: "确认删除" }));
    await waitFor(() => expect(screen.getByLabelText("活动 OBS 配置")).toHaveValue(""));
  });
});

function renderSettings() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  render(<QueryClientProvider client={queryClient}><ToastProvider><SettingsPage /></ToastProvider></QueryClientProvider>);
}
