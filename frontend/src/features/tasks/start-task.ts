import type { Preflight } from "@/lib/domain";
import { fileToolsClient } from "@/lib/tauri-client";
import { normalizeClientError } from "@/lib/errors";

// A click or drop authorizes one request. Re-check the initiating context
// before granting consent and before spending the single-use grant.
export class StaleTaskRequest extends Error {}
export async function startCheckedTask(check: Preflight, current: () => boolean, warn: (message: string) => void) {
  if (!current()) throw new StaleTaskRequest();
  const problems = check.checks?.filter(item => item.status !== "pass") ?? [];
  const failure = problems.find(item => item.status === "fail");
  if (check.capacity?.sufficient === false) throw new Error("可用空间不足，请清理磁盘或更换目标目录。");
  if (failure) throw new Error(failure.key === "capacity" ? "可用空间不足，请清理磁盘或更换目标目录。" : failure.detail || failure.label);
  for (const warning of problems) {
    warn(warning.key === "capacity" ? "暂时无法读取剩余空间，传输时将继续检查。" : warning.detail || warning.label);
  }
  const token = check.confirmation_required ? (await fileToolsClient.confirmPreflight(check.id)).token : null;
  if (!current()) throw new StaleTaskRequest();
  return fileToolsClient.createTask(check.id, token);
}

export function taskProblem(error: unknown) {
  const { code, message } = normalizeClientError(error);
  if (code === "FT_OBS_BOUNDARY_CONFLICT") return "云端路径与当前账户不匹配，请重新选择目标目录。";
  if (code === "FT_LOCAL_BOUNDARY_CONFLICT") return "文件不在所选目录内，请重新选择本地路径。";
  if (code === "FT_SYMLINK_ESCAPE") return "路径含有指向目录外的链接，请直接选择原文件。";
  if (code === "FT_TRANSFER_UNSUPPORTED") return "当前传输路线不支持此操作，请调整来源或目标。";
  if (code === "FT_SECRET_UNAVAILABLE") return "无法读取云端账户的凭据，请在设置中重新连接。";
  if (code === "FT_MANIFEST_CORRUPT") return "保存的任务进度已损坏，请重新创建任务。";
  if (code === "FT_CANCELLED") return "操作已取消。";
  if (code === "FT_TARGET_CONFLICT") return "目标文件冲突，请更换名称或目标目录。";
  if (code === "FT_TASK_QUEUE_FULL") return "任务队列已满，请等待正在执行的任务完成。";
  if (code === "FT_INSUFFICIENT_STORAGE" || /空间不足|insufficient|not enough space|disk full/iu.test(message)) return "可用空间不足，请清理磁盘或更换目标目录。";
  if (/access denied|permission denied/iu.test(message) || code === "FT_OBS_ACCESS_DENIED") return "没有访问权限，请核对文件夹权限和云端账户。";
  if (/timeout|timed out/iu.test(message) || code === "FT_TIMEOUT") return "连接超时，请检查网络后重试。";
  if (/not found|does not exist|no such file/iu.test(message)) return "找不到文件或文件夹，请检查路径。";
  if (code === "FT_OBS_SERVICE_ERROR") return "云端暂时不可用，请检查网络或稍后重试。";
  if (/[一-鿿]/u.test(message)) return message.replace(/\s*\(os error \d+\)/giu, "");
  if (code === "FT_IO_ERROR") return "文件读写失败，请检查磁盘连接和访问权限。";
  return "任务未能执行，请检查路径、权限和网络后重试。";
}
