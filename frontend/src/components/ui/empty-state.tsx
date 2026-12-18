import { Inbox } from "lucide-react";

import { cn } from "@/lib/utils";

export function EmptyState({ title, description, action, className }: { title: string; description: string; action?: React.ReactNode; className?: string }) {
  return <div className={cn("flex min-h-44 flex-col items-center justify-center rounded-lg border border-dashed border-[var(--ft-border-strong)] px-6 py-8 text-center", className)}>
    <Inbox className="mb-3 size-8 text-[var(--ft-muted)]" aria-hidden="true" />
    <h3 className="text-sm font-semibold">{title}</h3>
    <p className="mt-1 max-w-md text-sm text-[var(--ft-muted)]">{description}</p>
    {action ? <div className="mt-4">{action}</div> : null}
  </div>;
}
