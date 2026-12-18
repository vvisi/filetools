const byteUnits = ["B", "KB", "MB", "GB", "TB", "PB"] as const;

export function formatBytes(value: number | null | undefined): string {
  if (value === null || value === undefined) return "—";
  if (value === 0) return "0 B";
  const index = Math.min(Math.floor(Math.log(value) / Math.log(1024)), byteUnits.length - 1);
  const scaled = value / 1024 ** index;
  return `${new Intl.NumberFormat("zh-CN", { maximumFractionDigits: scaled >= 10 ? 1 : 2 }).format(scaled)} ${byteUnits[index]}`;
}

export function formatDateTime(value: string | null | undefined): string {
  if (!value) return "—";
  const date = new Date(value);
  if (Number.isNaN(date.valueOf())) return "—";
  return new Intl.DateTimeFormat("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  }).format(date);
}

export function displayWindowsPath(value: string): string {
  return formatWindowsPathsInText(value);
}

export function formatWindowsPathsInText(value: string): string {
  return value
    .replace(/\\\\\?\\UNC\\(?=[^\\/\s]+[\\/][^\\/\s]+)/giu, "\\\\")
    .replace(/\\\\\?\\(?=[A-Za-z]:\\)/gu, "");
}
