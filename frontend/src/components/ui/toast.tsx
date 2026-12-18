import { CheckCircle2, CircleAlert, Info, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { ToastContext, type ToastInput, type ToastTone } from "@/components/ui/toast-context";
import { cn } from "@/lib/utils";

interface ToastMessage {
  id: number;
  title: string;
  description?: string;
  tone: ToastTone;
}

export function ToastProvider({ children }: React.PropsWithChildren) {
  const [messages, setMessages] = useState<ToastMessage[]>([]);
  const dismissTimers = useRef(new Map<number, number>());

  const dismiss = useCallback((id: number) => {
    const timer = dismissTimers.current.get(id);
    if (timer !== undefined) {
      window.clearTimeout(timer);
      dismissTimers.current.delete(id);
    }
    setMessages((current) => current.filter((message) => message.id !== id));
  }, []);

  const toast = useCallback((message: ToastInput) => {
    const id = Date.now() + Math.round(Math.random() * 1000);
    setMessages((current) => [...current.slice(-3), { ...message, id }]);
    const timer = window.setTimeout(() => dismiss(id), 4500);
    dismissTimers.current.set(id, timer);
  }, [dismiss]);

  useEffect(() => () => {
    for (const timer of dismissTimers.current.values()) window.clearTimeout(timer);
    dismissTimers.current.clear();
  }, []);

  const value = useMemo(() => ({ toast }), [toast]);

  return <ToastContext.Provider value={value}>
    {children}
    <div aria-live="polite" aria-relevant="additions" className="pointer-events-none fixed bottom-5 right-5 flex w-96 flex-col gap-2">
      {messages.map((message) => {
        const Icon = message.tone === "success" ? CheckCircle2 : message.tone === "error" ? CircleAlert : Info;
        return <div key={message.id} className={cn("pointer-events-auto flex items-start gap-3 rounded-lg border bg-[var(--ft-surface)] p-4 shadow-xl", {
          "border-[var(--ft-border)]": message.tone === "info",
          "border-[var(--ft-success-border)]": message.tone === "success",
          "border-[var(--ft-danger-border)]": message.tone === "error",
        })}>
          <Icon className={cn("mt-0.5 size-5 shrink-0", {
            "text-[var(--ft-accent)]": message.tone === "info",
            "text-[var(--ft-success)]": message.tone === "success",
            "text-[var(--ft-danger)]": message.tone === "error",
          })} aria-hidden="true" />
          <div className="min-w-0 flex-1"><p className="text-sm font-semibold">{message.title}</p>{message.description ? <p className="mt-1 text-sm text-[var(--ft-muted)]">{message.description}</p> : null}</div>
          <button type="button" onClick={() => dismiss(message.id)} aria-label="关闭通知" className="inline-flex size-8 items-center justify-center rounded-md text-[var(--ft-muted)] hover:bg-[var(--ft-surface-muted)]"><X className="size-4" aria-hidden="true" /></button>
        </div>;
      })}
    </div>
  </ToastContext.Provider>;
}
