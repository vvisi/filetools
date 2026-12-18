import { formatWindowsPathsInText } from "@/lib/formatters";

export class FileToolsClientError extends Error {
  readonly code: string;
  readonly details: unknown;

  constructor(code: string, message: string, details?: unknown) {
    super(message);
    this.name = "FileToolsClientError";
    this.code = code;
    this.details = details;
  }
}

const defaultAwsCliInstallErrorMessage =
  "AWS CLI 自动安装失败，请重试；若仍失败，请检查 Windows Installer 状态或安装日志。";

const errorLabels: Readonly<Record<string, string>> = {
  FT_SESSION_UNAUTHORIZED: "当前窗口会话已失效，请重新启动 FileTools。",
  FT_BAD_REQUEST: "请求参数无效。",
  FT_NOT_FOUND: "请求的数据不存在或已被清理。",
  FT_OBS_ACCESS_DENIED: "当前 OBS 凭据或桶权限不足，请在设置中核对活动配置和访问权限。",
  FT_OBS_SERVICE_ERROR: "OBS 服务暂时不可用或请求被限流，请稍后重试。",
  FT_AWS_CLI_INCOMPATIBLE: "AWS CLI 不可用或与当前配置不兼容，请检查安装、路径和版本。",
  FT_AWS_CLI_INSTALL_FAILED: defaultAwsCliInstallErrorMessage,
  FT_CONFIRMATION_REQUIRED: "任务尚未启动，请重新提交。",
  FT_CONFIRMATION_INVALID: "本次操作已失效，请重新提交。",
  FT_SHUTTING_DOWN: "应用正在关闭，暂不接受新任务。",
};

const unknownErrorMessage = "操作失败，请稍后重试。";

// Advisory hints shown alongside (not instead of) the raw error message, so
// OS-level diagnostics stay visible while the user still gets a next step.
const errorCodeHints: Readonly<Record<string, string>> = {
  FT_IO_ERROR: "磁盘或连接读写失败，请检查源/目标磁盘健康与数据线；可运行 chkdsk 排查坏道。",
};

export function errorCodeHint(code: string): string | null {
  return errorCodeHints[code] ?? null;
}
const awsCliAttributionManifestMessage =
  "FileTools 内置的 AWS CLI 授权声明文件与安装清单不一致，请重新安装或更新 FileTools 后重试。";
const awsCliAttributionManifestErrors = new Set([
  "AWS CLI is not compatible: AWS CLI attribution resource identity does not match the manifest",
  "AWS CLI is not compatible: AWS CLI is not compatible: AWS CLI attribution resource identity does not match the manifest",
  awsCliAttributionManifestMessage,
]);

const awsCliInstallerExitPatterns = [
  /^AWS CLI installation failed: Windows Installer returned code (\d+)\. Diagnostic log: [^\r\n]*[\\/]FileTools-aws-cli-install\.log$/u,
  /^AWS CLI installation failed: AWS CLI installer exited with Some\((\d+)\)$/u,
];

const awsCliInstallerExitMessages: Readonly<Record<string, string>> = {
  "1601": "Windows Installer 服务不可用，请启动该服务后重试。",
  "1603": "Windows Installer 返回 1603（严重错误）。请查看 %TEMP%\\FileTools-aws-cli-install.log；常见原因是系统安装策略或目录权限限制。",
  "1618": "另一个 Windows 安装程序正在运行。请等待其完成后重试。",
  "1619": "FileTools 内置的 AWS CLI MSI 无法打开，请重新安装 FileTools 后重试。",
  "1620": "FileTools 内置的 AWS CLI MSI 无效，请重新安装 FileTools 后重试。",
  "1625": "系统策略禁止安装 AWS CLI，请联系管理员放行当前用户 MSI 安装。",
  "1638": "系统中存在冲突的 AWS CLI 安装版本。请先修复或升级现有 AWS CLI，再重新读取状态。",
};
const awsCliInstallerTimeoutMessage =
  "AWS CLI 安装超过 10 分钟未完成。请确认没有其他安装程序占用 Windows Installer 后重试。";
const awsCliInstallerStartMessage =
  "无法启动 Windows Installer。请确认 Windows Installer 服务可用后重试。";
const awsCliInstallerVerificationMessage =
  "AWS CLI 安装器已完成，但 FileTools 未能验证新安装。请重新启动 FileTools 后读取状态；若仍失败，请检查 AWS CLI 路径和版本。";
const normalizedAwsCliInstallMessages = new Set([
  defaultAwsCliInstallErrorMessage,
  ...Object.values(awsCliInstallerExitMessages),
  awsCliInstallerTimeoutMessage,
  awsCliInstallerStartMessage,
  awsCliInstallerVerificationMessage,
]);

function normalizeAwsCliInstallError(message: unknown): string {
  if (typeof message !== "string") return defaultAwsCliInstallErrorMessage;
  // IPC and UI both normalize errors; preserve only our exact safe projections.
  if (normalizedAwsCliInstallMessages.has(message)) return message;

  const exitCode = awsCliInstallerExitPatterns
    .map((pattern) => message.match(pattern)?.[1])
    .find((value) => value !== undefined)
    ?? message.match(/^AWS CLI 自动安装失败（Windows Installer 错误 (\d+)）。诊断日志：%TEMP%\\FileTools-aws-cli-install\.log。$/u)?.[1];
  if (exitCode) {
    return awsCliInstallerExitMessages[exitCode]
      ?? `AWS CLI 自动安装失败（Windows Installer 错误 ${exitCode}）。诊断日志：%TEMP%\\FileTools-aws-cli-install.log。`;
  }

  if (/^AWS CLI installation failed: AWS CLI installer timed out$/u.test(message)) {
    return awsCliInstallerTimeoutMessage;
  }
  if (/^AWS CLI installation failed: Windows Installer could not be started:/u.test(message)) {
    return awsCliInstallerStartMessage;
  }
  if (/^AWS CLI installation failed: 安装完成后 AWS CLI 复检失败/u.test(message)) {
    return awsCliInstallerVerificationMessage;
  }
  return defaultAwsCliInstallErrorMessage;
}

function normalizeStructuredError(code: string, message: unknown): string {
  if (code === "FT_AWS_CLI_INSTALL_FAILED") {
    return normalizeAwsCliInstallError(message);
  }
  if (code === "FT_AWS_CLI_INCOMPATIBLE"
    && typeof message === "string"
    && awsCliAttributionManifestErrors.has(message)) {
    return awsCliAttributionManifestMessage;
  }
  return errorLabels[code] ?? (typeof message === "string" ? message : unknownErrorMessage);
}

function normalizePrimitiveError(message: string): string {
  const unavailableMarker = "local path is not visible to FileTools:";
  const unavailableIndex = message.indexOf(unavailableMarker);
  if (unavailableIndex >= 0) {
    const path = message
      .slice(unavailableIndex + unavailableMarker.length)
      .replace(/\.\s*Ensure the drive or mount is available in the same user session\.?$/iu, "")
      .trim();
    if (path) {
      return `FileTools 当前 Windows 用户会话无法访问本地路径：${formatWindowsPathsInText(path)}。请确认盘符或挂载已在同一用户会话中可见，并重新选择该路径。`;
    }
  }

  const winfspMatch = message.match(
    /FileTools can inspect local path (.+?), but Windows could not resolve its DOS canonical path/iu,
  );
  if (winfspMatch?.[1]) {
    return `Windows 无法解析本地路径的规范盘符标识：${formatWindowsPathsInText(winfspMatch[1])}。请确认 WinFsp/rclone 盘符已挂载到 FileTools 当前 Windows 用户会话。`;
  }

  const accessDeniedMatch = message.match(
    /FileTools cannot .+? local path (.+?) because access was denied/iu,
  );
  if (accessDeniedMatch?.[1]) {
    return `FileTools 无权访问本地路径：${formatWindowsPathsInText(accessDeniedMatch[1])}。请检查路径权限以及挂载所在的 Windows 用户会话。`;
  }

  return unknownErrorMessage;
}

export function normalizeClientError(error: unknown): FileToolsClientError {
  if (error instanceof FileToolsClientError) {
    return new FileToolsClientError(
      error.code,
      formatWindowsPathsInText(normalizeStructuredError(error.code, error.message)),
      error.details,
    );
  }
  if (typeof error === "string") {
    const message = error.trim();
    return new FileToolsClientError(
      "FT_UNKNOWN",
      message ? normalizePrimitiveError(message) : unknownErrorMessage,
      error,
    );
  }
  if (typeof error === "object" && error !== null) {
    const record = error as Record<string, unknown>;
    const code = typeof record.code === "string" ? record.code : "FT_UNKNOWN";
    const message = normalizeStructuredError(code, record.message);
    return new FileToolsClientError(code, formatWindowsPathsInText(message), error);
  }
  return new FileToolsClientError("FT_UNKNOWN", unknownErrorMessage, error);
}
