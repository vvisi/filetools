import type { PageId } from "@/app/shell-store";
import type { TaskStatus } from "@/lib/domain";

export const pageLabels: Record<PageId, string> = {
  transfer: "传输中心",
  browser: "资源浏览器",
  history: "任务历史",
  settings: "设置",
};

export const taskStatusLabels: Record<TaskStatus, string> = {
  queued: "排队中",
  running: "运行中",
  cancelling: "取消中",
  recoverable: "可恢复",
  succeeded: "已完成",
  partial: "部分完成",
  failed: "失败",
  cancelled: "已取消",
  interrupted: "已中断",
};

export const operationLabels = {
  copy: "复制",
  sync: "同步",
  statistics: "统计",
  list: "列出",
  read: "读取",
  mkdir: "新建目录",
  move: "移动",
  rename: "重命名",
  delete: "删除",
  cleanup: "清理杂项",
} as const;
