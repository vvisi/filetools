import { useVirtualizer } from "@tanstack/react-virtual";
import { useRef } from "react";

import { cn } from "@/lib/utils";

export interface GridColumn<T> {
  header: string;
  accessorKey?: keyof T;
  cell?: (context: { row: { original: T } }) => React.ReactNode;
  id?: string;
}

export function VirtualDataTable<TData>({ columns, data, getRowId, onRowClick, selectedRowId, height = 352 }: { columns: GridColumn<TData>[]; data: TData[]; getRowId?: (row: TData, index: number) => string; onRowClick?: (row: TData) => void; selectedRowId?: string | null; height?: number }) {
  const parentRef = useRef<HTMLDivElement>(null);
  const virtualizer = useVirtualizer({ count: data.length, getScrollElement: () => parentRef.current, estimateSize: () => 44, overscan: 8 });

  return <div className="overflow-hidden rounded-lg border border-[var(--ft-border)]" role="grid" aria-colcount={columns.length} aria-rowcount={data.length + 1}>
    <div role="rowgroup">
      <div className="grid min-h-9 grid-cols-[repeat(var(--ft-columns),minmax(0,1fr))] border-b border-[var(--ft-border)] bg-[var(--ft-surface-muted)] px-3 text-xs font-semibold text-[var(--ft-muted)]" style={{ "--ft-columns": columns.length } as React.CSSProperties} role="row" aria-rowindex={1}>
        {columns.map((column) => <div key={column.header} className="flex items-center px-2" role="columnheader">{column.header}</div>)}
      </div>
    </div>
    <div ref={parentRef} className="overflow-auto" style={{ height }}>
      <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }} role="rowgroup">
        {virtualizer.getVirtualItems().map((virtualRow) => {
          const original = data[virtualRow.index];
          if (original == null) return null;
          const id = getRowId?.(original, virtualRow.index) ?? String(virtualRow.index);
          const selected = selectedRowId === id;
          return <button key={id} type="button" role="row" aria-rowindex={virtualRow.index + 2} aria-selected={selected} onClick={() => onRowClick?.(original)} className={cn("absolute left-0 grid h-11 w-full grid-cols-[repeat(var(--ft-columns),minmax(0,1fr))] items-center border-b border-[var(--ft-border)] bg-[var(--ft-surface)] px-3 text-left text-sm hover:bg-[var(--ft-surface-muted)]", selected && "bg-[var(--ft-accent-soft)]")} style={{ transform: `translateY(${virtualRow.start}px)`, "--ft-columns": columns.length } as React.CSSProperties}>
            {columns.map((column) => <span key={column.header} className="truncate px-2" role="gridcell">{column.cell ? column.cell({ row: { original } }) : column.accessorKey ? String(original[column.accessorKey] ?? "") : null}</span>)}
          </button>;
        })}
      </div>
    </div>
  </div>;
}
