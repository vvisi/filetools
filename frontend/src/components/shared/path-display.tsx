import { Copy } from "lucide-react";

import { Button } from "@/components/ui/button";
import { useToast } from "@/components/ui/toast-context";
import { displayWindowsPath } from "@/lib/formatters";

export function PathDisplay({ value, label = "路径" }: { value: string; label?: string }) {
  const { toast } = useToast();
  const displayValue = displayWindowsPath(value);

  async function copyPath() {
    await navigator.clipboard.writeText(displayValue);
    toast({ tone: "success", title: "路径已复制" });
  }

  return <div className="flex min-w-0 items-center gap-2 rounded-md border border-[var(--ft-border)] bg-[var(--ft-surface-muted)] px-3 py-2">
    <span className="sr-only">{label}</span>
    <span title={displayValue} className="min-w-0 flex-1 truncate font-mono text-sm">{displayValue || "未选择"}</span>
    <Button type="button" variant="ghost" size="icon" onClick={() => void copyPath()} aria-label={`复制${label}`} disabled={!displayValue}><Copy className="size-4" aria-hidden="true" /></Button>
  </div>;
}
