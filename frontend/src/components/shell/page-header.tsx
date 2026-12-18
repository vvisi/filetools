export function PageHeader({ title, description, actions }: { title: string; description?: string; actions?: React.ReactNode }) {
  return <header className="flex min-h-14 items-start justify-between gap-6">
    <div className="min-w-0"><h1 className="text-2xl font-semibold tracking-tight">{title}</h1>{description ? <p className="mt-1 text-sm text-[var(--ft-muted)]">{description}</p> : null}</div>
    {actions ? <div className="flex shrink-0 items-center gap-2">{actions}</div> : null}
  </header>;
}
