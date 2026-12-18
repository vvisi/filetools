import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

vi.mock("@tanstack/react-virtual", () => ({
  useVirtualizer: ({ count }: { count: number }) => ({
    getTotalSize: () => count * 44,
    getVirtualItems: () => Array.from({ length: count }, (_, index) => ({ index, start: index * 44 })),
  }),
}));

import { VirtualDataTable, type GridColumn } from "@/components/shared/virtual-data-table";

type TestRow = {
  id: string;
  name: string;
  status: string;
};

const data: TestRow[] = [
  { id: "row-1", name: "Task 1", status: "Completed" },
  { id: "row-2", name: "Task 2", status: "Waiting" },
  { id: "row-3", name: "Task 3", status: "Completed" },
];

const columns: GridColumn<TestRow>[] = [
  { accessorKey: "name", header: "Name" },
  { accessorKey: "status", header: "Status" },
];

describe("VirtualDataTable", () => {
  it("exposes virtualized rows as an indexed selectable grid", () => {
    render(<VirtualDataTable columns={columns} data={data} getRowId={(row) => row.id} selectedRowId="row-2" />);

    const grid = screen.getByRole("grid");
    expect(grid).toHaveAttribute("aria-colcount", "2");
    expect(grid).toHaveAttribute("aria-rowcount", "4");
    expect(within(grid).getAllByRole("rowgroup")).toHaveLength(2);

    const rows = within(grid).getAllByRole("row");
    expect(rows).toHaveLength(4);
    expect(rows[0]).toHaveAttribute("aria-rowindex", "1");
    expect(rows[1]).toHaveAttribute("aria-rowindex", "2");
    expect(rows[2]).toHaveAttribute("aria-rowindex", "3");
    expect(rows[2]).toHaveAttribute("aria-selected", "true");
    expect(rows[3]).toHaveAttribute("aria-rowindex", "4");
    expect(within(rows[1]!).getAllByRole("gridcell")).toHaveLength(2);
  });

  it("keeps rows tabbable and activates them with Enter and Space", async () => {
    const user = userEvent.setup();
    const onRowClick = vi.fn();
    render(<>
      <button type="button">Before table</button>
      <VirtualDataTable columns={columns} data={data} getRowId={(row) => row.id} onRowClick={onRowClick} />
    </>);

    const rows = screen.getAllByRole("row").slice(1);
    await user.tab();
    expect(screen.getByRole("button", { name: "Before table" })).toHaveFocus();
    await user.tab();
    expect(rows[0]).toHaveFocus();
    await user.keyboard("{Enter}");
    expect(onRowClick).toHaveBeenLastCalledWith(data[0]);
    await user.tab();
    expect(rows[1]).toHaveFocus();
    await user.keyboard(" ");
    expect(onRowClick).toHaveBeenLastCalledWith(data[1]);
  });
});
