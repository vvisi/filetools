import { FileToolsClientError, normalizeClientError } from "@/lib/errors";

describe("normalizeClientError", () => {
  it("turns primitive local-path visibility errors into actionable Chinese guidance", () => {
    const normalized = normalizeClientError(
      "invalid args `request`: not found: local path is not visible to FileTools: \\\\?\\Z:\\百年巨匠",
    );

    expect(normalized).toBeInstanceOf(FileToolsClientError);
    expect(normalized.code).toBe("FT_UNKNOWN");
    expect(normalized.message).toBe(
      "FileTools 当前 Windows 用户会话无法访问本地路径：Z:\\百年巨匠。请确认盘符或挂载已在同一用户会话中可见，并重新选择该路径。",
    );
  });

  it("turns primitive WinFsp canonicalization errors into actionable Chinese guidance", () => {
    const normalized = normalizeClientError(
      "invalid args `request`: FileTools can inspect local path \\\\?\\Z:\\百年巨匠, but Windows could not resolve its DOS canonical path (os error 1005)",
    );

    expect(normalized.message).toBe(
      "Windows 无法解析本地路径的规范盘符标识：Z:\\百年巨匠。请确认 WinFsp/rclone 盘符已挂载到 FileTools 当前 Windows 用户会话。",
    );
  });

  it("does not display arbitrary primitive Tauri strings", () => {
    expect(normalizeClientError("save failed: secret_key=super-secret").message).toBe(
      "操作失败，请稍后重试。",
    );
  });

  it("keeps the generic fallback for blank primitive strings", () => {
    expect(normalizeClientError("   ").message).toBe("操作失败，请稍后重试。");
  });

  it("projects OBS permission and service errors without exposing backend diagnostics", () => {
    const denied = normalizeClientError({
      code: "FT_OBS_ACCESS_DENIED",
      message: "AccessDenied access_key=secret-access-key",
    });
    const unavailable = normalizeClientError({
      code: "FT_OBS_SERVICE_ERROR",
      message: "ServiceUnavailable security_token=secret-token",
    });

    expect(denied.message).toBe("当前 OBS 凭据或桶权限不足，请在设置中核对活动配置和访问权限。");
    expect(unavailable.message).toBe("OBS 服务暂时不可用或请求被限流，请稍后重试。");
    expect(`${denied.message}\n${unavailable.message}`).not.toMatch(/secret-access-key|secret-token/u);
  });

  it("projects only the exact safe AWS attribution manifest failure", () => {
    const directFailure = normalizeClientError({
      code: "FT_AWS_CLI_INCOMPATIBLE",
      message: "AWS CLI is not compatible: AWS CLI attribution resource identity does not match the manifest",
    });
    const exactFailure = normalizeClientError({
      code: "FT_AWS_CLI_INCOMPATIBLE",
      message: "AWS CLI is not compatible: AWS CLI is not compatible: AWS CLI attribution resource identity does not match the manifest",
    });
    const unknownFailure = normalizeClientError({
      code: "FT_AWS_CLI_INCOMPATIBLE",
      message: "AWS CLI is not compatible: an unknown runtime check failed",
    });
    const secretLookingFailure = normalizeClientError({
      code: "FT_AWS_CLI_INCOMPATIBLE",
      message: "AWS CLI is not compatible: AWS CLI attribution resource identity does not match the manifest; secret_key=super-secret",
    });
    const wrappedSecretLookingFailure = normalizeClientError(new FileToolsClientError(
      "FT_AWS_CLI_INCOMPATIBLE",
      "AWS CLI is not compatible: secret_key=wrapped-super-secret",
    ));
    const renormalizedExactFailure = normalizeClientError(exactFailure);
    const appendedNormalizedFailure = normalizeClientError(new FileToolsClientError(
      "FT_AWS_CLI_INCOMPATIBLE",
      `${exactFailure.message} secret_key=normalized-super-secret`,
    ));

    expect(directFailure.message).toBe(
      "FileTools 内置的 AWS CLI 授权声明文件与安装清单不一致，请重新安装或更新 FileTools 后重试。",
    );
    expect(exactFailure.message).toBe(
      "FileTools 内置的 AWS CLI 授权声明文件与安装清单不一致，请重新安装或更新 FileTools 后重试。",
    );
    expect(renormalizedExactFailure.message).toBe(exactFailure.message);
    expect(unknownFailure.message).toBe("AWS CLI 不可用或与当前配置不兼容，请检查安装、路径和版本。");
    expect(secretLookingFailure.message).toBe("AWS CLI 不可用或与当前配置不兼容，请检查安装、路径和版本。");
    expect(wrappedSecretLookingFailure.message).toBe("AWS CLI 不可用或与当前配置不兼容，请检查安装、路径和版本。");
    expect(appendedNormalizedFailure.message).toBe("AWS CLI 不可用或与当前配置不兼容，请检查安装、路径和版本。");
    expect(`${unknownFailure.message}\n${secretLookingFailure.message}\n${wrappedSecretLookingFailure.message}\n${appendedNormalizedFailure.message}`).not.toContain("super-secret");
  });

  it("maps safe Windows Installer failures without exposing backend diagnostics", () => {
    const fatal = normalizeClientError({
      code: "FT_AWS_CLI_INSTALL_FAILED",
      message: "AWS CLI installation failed: Windows Installer returned code 1603. Diagnostic log: C:\\Users\\tester\\AppData\\Local\\Temp\\FileTools-aws-cli-install.log",
    });
    const busy = normalizeClientError({
      code: "FT_AWS_CLI_INSTALL_FAILED",
      message: "AWS CLI installation failed: AWS CLI installer exited with Some(1618)",
    });
    const unknown = normalizeClientError({
      code: "FT_AWS_CLI_INSTALL_FAILED",
      message: "AWS CLI installation failed: Windows Installer returned code 9999. Diagnostic log: C:\\Temp\\FileTools-aws-cli-install.log",
    });
    const unsafe = normalizeClientError({
      code: "FT_AWS_CLI_INSTALL_FAILED",
      message: "AWS CLI installation failed: Windows Installer returned code 1603. Diagnostic log: C:\\Temp\\FileTools-aws-cli-install.log secret_key=super-secret",
    });

    expect(fatal.message).toContain("Windows Installer 返回 1603");
    expect(fatal.message).toContain("%TEMP%\\FileTools-aws-cli-install.log");
    expect(busy.message).toBe("另一个 Windows 安装程序正在运行。请等待其完成后重试。");
    expect(unknown.message).toContain("Windows Installer 错误 9999");
    expect(unsafe.message).toBe("AWS CLI 自动安装失败，请重试；若仍失败，请检查 Windows Installer 状态或安装日志。");
    expect(`${fatal.message}\n${busy.message}\n${unknown.message}\n${unsafe.message}`).not.toContain("tester");
    expect(`${fatal.message}\n${busy.message}\n${unknown.message}\n${unsafe.message}`).not.toContain("super-secret");
  });

  it("explains post-install verification failures without exposing raw paths", () => {
    const normalized = normalizeClientError({
      code: "FT_AWS_CLI_INSTALL_FAILED",
      message: "AWS CLI installation failed: 安装完成后 AWS CLI 复检失败: AWS CLI is not compatible: C:\\secret\\aws.exe",
    });

    expect(normalized.message).toContain("安装器已完成");
    expect(normalized.message).not.toContain("C:\\secret");
  });

  it.each([
    ...[1601, 1603, 1618, 1619, 1620, 1625, 1638, 9999].map((code) =>
      `AWS CLI installation failed: Windows Installer returned code ${code}. Diagnostic log: C:\\Temp\\FileTools-aws-cli-install.log`),
    "AWS CLI installation failed: AWS CLI installer timed out",
    "AWS CLI installation failed: Windows Installer could not be started: access denied",
    "AWS CLI installation failed: 安装完成后 AWS CLI 复检失败: unavailable",
  ])("preserves installer guidance across IPC and UI normalization: %s", (message) => {
    const normalized = normalizeClientError({ code: "FT_AWS_CLI_INSTALL_FAILED", message });
    expect(normalized.message).not.toBe("AWS CLI 自动安装失败，请重试；若仍失败，请检查 Windows Installer 状态或安装日志。");
    expect(normalizeClientError(normalizeClientError(normalized)).message).toBe(normalized.message);
    const unsafe = normalizeClientError(new FileToolsClientError(
      normalized.code,
      `${normalized.message} secret_key=super-secret`,
    ));
    expect(unsafe.message).toBe("AWS CLI 自动安装失败，请重试；若仍失败，请检查 Windows Installer 状态或安装日志。");
  });
});
