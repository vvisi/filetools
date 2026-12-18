import type { LucideIcon } from "lucide-react";
import { cn } from "@/lib/utils";

export interface SegmentedControlOption<T extends string> {
  value: T;
  label: string;
  icon?: LucideIcon;
}

export interface SegmentedControlProps<T extends string> {
  options: SegmentedControlOption<T>[];
  value: T;
  onChange: (value: T) => void;
  ariaLabel: string;
  role?: "tablist" | "group";
}

export function SegmentedControl<T extends string>({ options, value, onChange, ariaLabel, role = "group" }: SegmentedControlProps<T>) {
  const isTablist = role === "tablist";
  return (
    <div role={role} aria-label={ariaLabel} className="segments grid gap-1 rounded-lg bg-[var(--ft-surface-muted)] p-1" style={{ gridTemplateColumns: `repeat(${options.length}, minmax(0, 1fr))` }}>
      {options.map((option) => {
        const Icon = option.icon;
        const selected = option.value === value;
        return (
          <button
            key={option.value}
            type="button"
            role={isTablist ? "tab" : undefined}
            aria-selected={isTablist ? selected : undefined}
            aria-pressed={isTablist ? undefined : selected}
            onClick={() => onChange(option.value)}
            className={cn("inline-flex h-8 items-center justify-center gap-2 rounded-md px-2 text-sm text-[var(--ft-muted)]", selected && "bg-[var(--ft-surface)] font-semibold text-[var(--ft-text)] shadow-sm")}
          >
            {Icon ? <Icon aria-hidden="true" /> : null}{option.label}
          </button>
        );
      })}
    </div>
  );
}
