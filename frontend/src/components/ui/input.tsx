import type * as React from "react";

import { cn } from "@/lib/utils";

export function Input({ className, ...props }: React.InputHTMLAttributes<HTMLInputElement>) {
  return <input className={cn("h-9 min-w-0 rounded-md border border-[var(--ft-border)] bg-[var(--ft-surface)] px-3 text-sm text-[var(--ft-text)] placeholder:text-[var(--ft-muted)]", className)} {...props} />;
}

export function Textarea({ className, ...props }: React.TextareaHTMLAttributes<HTMLTextAreaElement>) {
  return <textarea className={cn("min-h-24 resize-y rounded-md border border-[var(--ft-border)] bg-[var(--ft-surface)] px-3 py-2 text-sm text-[var(--ft-text)] placeholder:text-[var(--ft-muted)]", className)} {...props} />;
}

export function Select({ className, ...props }: React.SelectHTMLAttributes<HTMLSelectElement>) {
  return <select className={cn("h-9 min-w-0 rounded-md border border-[var(--ft-border)] bg-[var(--ft-surface)] px-3 text-sm text-[var(--ft-text)]", className)} {...props} />;
}
