import { Copy, Download } from "lucide-react";

import { Button } from "@/components/ui/button";
import { useToast } from "@/components/ui/toast-context";
import { normalizeClientError } from "@/lib/errors";

export function CopyExportControls({ copyText, onExport, exportDisabled = false }: { copyText: string; onExport?: () => Promise<void> | void; exportDisabled?: boolean }) {
  const { toast } = useToast();

  async function handleCopy() {
    try {
      await navigator.clipboard.writeText(copyText);
      toast({ tone: "success", title: "内容已复制" });
    } catch (error) {
      toast({ tone: "error", title: "复制失败", description: normalizeClientError(error).message });
    }
  }

  async function handleExport() {
    if (!onExport) return;
    try {
      await onExport();
      toast({ tone: "success", title: "导出已完成" });
    } catch (error) {
      toast({ tone: "error", title: "导出失败", description: normalizeClientError(error).message });
    }
  }

  return <div className="flex items-center gap-2">
    <Button type="button" onClick={() => void handleCopy()}><Copy className="size-4" aria-hidden="true" />复制</Button>
    <Button type="button" onClick={() => void handleExport()} disabled={!onExport || exportDisabled}><Download className="size-4" aria-hidden="true" />导出</Button>
  </div>;
}
