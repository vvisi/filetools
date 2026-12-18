import type * as React from "react";

import { cn } from "@/lib/utils";

export function Badge({ className, tone = "neutral", ...props }: React.HTMLAttributes<HTMLSpanElement> & { tone?: "neutral" | "info" | "success" | "warning" | "danger" }) {
  return <span className={cn("inline-flex h-6 items-center rounded-full border px-2 text-xs font-semibold", {
    "border-[var(--ft-border)] bg-[var(--ft-surface-muted)] text-[var(--ft-muted)]": tone === "neutral",
    "border-[var(--ft-accent)] bg-[var(--ft-accent-soft)] text-[var(--ft-accent-strong)]": tone === "info",
    "border-[var(--ft-success-border)] bg-[var(--ft-success-soft)] text-[var(--ft-success)]": tone === "success",
    "border-[var(--ft-warning-border)] bg-[var(--ft-warning-soft)] text-[var(--ft-warning)]": tone === "warning",
    "border-[var(--ft-danger-border)] bg-[var(--ft-danger-soft)] text-[var(--ft-danger)]": tone === "danger",
  }, className)} {...props} />;
}
