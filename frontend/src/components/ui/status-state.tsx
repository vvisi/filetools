import { AlertCircle, LoaderCircle } from "lucide-react";

export function LoadingState({ label = "正在加载" }: { label?: string }) {
  return <div role="status" className="flex min-h-44 items-center justify-center gap-2 text-sm text-[var(--ft-muted)]"><LoaderCircle className="size-4 animate-spin" aria-hidden="true" />{label}</div>;
}

export function ErrorState({ title = "加载失败", description = "请检查应用状态后重试。", action }: { title?: string; description?: string; action?: React.ReactNode }) {
  return <div role="alert" className="flex min-h-44 flex-col items-center justify-center px-6 py-8 text-center"><AlertCircle className="mb-3 size-8 text-[var(--ft-danger)]" aria-hidden="true" /><h3 className="text-sm font-semibold">{title}</h3><p className="mt-1 text-sm text-[var(--ft-muted)]">{description}</p>{action ? <div className="mt-4">{action}</div> : null}</div>;
}
