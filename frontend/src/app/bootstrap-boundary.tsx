import { useQuery } from "@tanstack/react-query";
import { AlertTriangle, RotateCw } from "lucide-react";

import { Button } from "@/components/ui/button";
import { LoadingState } from "@/components/ui/status-state";
import { normalizeClientError } from "@/lib/errors";
import { bootstrapSession } from "@/lib/tauri-client";

export function BootstrapBoundary({ children }: React.PropsWithChildren) {
  const bootstrap = useQuery({ queryKey: ["session", "bootstrap"], queryFn: bootstrapSession, retry: false, staleTime: Infinity });
  if (bootstrap.isPending) return <div className="flex h-full items-center justify-center"><LoadingState label="正在建立安全会话" /></div>;
  if (bootstrap.isError) {
    const error = normalizeClientError(bootstrap.error);
    return <main className="flex h-full items-center justify-center bg-[var(--ft-background)] p-6 text-[var(--ft-text)]"><section role="alert" className="w-full max-w-lg rounded-xl border border-[var(--ft-border)] bg-[var(--ft-surface)] p-6 shadow-[var(--ft-shadow)]"><AlertTriangle className="size-8 text-[var(--ft-danger)]" aria-hidden="true" /><h1 className="mt-4 text-xl font-semibold">无法建立应用会话</h1><p className="mt-2 text-sm leading-6 text-[var(--ft-muted)]">{error.message}</p><p className="mt-3 font-mono text-xs text-[var(--ft-muted)]">{error.code}</p><Button type="button" className="mt-5" onClick={() => window.location.reload()}><RotateCw className="size-4" aria-hidden="true" />重新启动前端</Button></section></main>;
  }
  return children;
}
