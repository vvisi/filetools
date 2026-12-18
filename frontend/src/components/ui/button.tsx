import { Slot } from "@radix-ui/react-slot";
import { cva, type VariantProps } from "class-variance-authority";
import type * as React from "react";

import { cn } from "@/lib/utils";

const buttonVariants = cva(
  "inline-flex h-9 shrink-0 items-center justify-center gap-2 whitespace-nowrap rounded-lg border px-3 text-sm font-semibold transition-colors disabled:pointer-events-none disabled:opacity-50",
  {
    variants: {
      variant: {
        primary: "ft-primary border-transparent text-white",
        secondary: "border-[var(--ft-border)] bg-[var(--ft-surface)] text-[var(--ft-text)] hover:bg-[var(--ft-surface-muted)]",
        ghost: "border-transparent bg-transparent text-[var(--ft-muted)] hover:bg-[var(--ft-surface-muted)] hover:text-[var(--ft-text)]",
        danger: "border-transparent bg-[var(--ft-window-close)] text-white hover:brightness-110",
        link: "h-auto border-transparent bg-transparent px-0 text-[var(--ft-accent)] underline-offset-4 hover:underline",
      },
      size: {
        sm: "h-8 px-2.5 text-xs",
        md: "h-9",
        lg: "h-10 px-4",
        icon: "size-9 px-0",
        "icon-sm": "size-8 px-0",
      },
    },
    defaultVariants: { variant: "secondary", size: "md" },
  },
);

export interface ButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement>, VariantProps<typeof buttonVariants> {
  asChild?: boolean;
}

export function Button({ className, variant, size, asChild = false, ...props }: ButtonProps) {
  const Comp = asChild ? Slot : "button";
  return <Comp data-slot="button" data-variant={variant ?? "secondary"} className={cn(buttonVariants({ variant, size, className }))} {...props} />;
}
