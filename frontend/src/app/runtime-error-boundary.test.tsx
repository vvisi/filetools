import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { RuntimeErrorBoundary } from "@/app/runtime-error-boundary";

describe("RuntimeErrorBoundary", () => {
  beforeEach(() => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
  });

  it("contains a render failure and can retry without reloading", async () => {
    let shouldThrow = true;
    function UnstableContent() {
      if (shouldThrow) throw new Error("render exploded");
      return <p>页面已恢复</p>;
    }

    const user = userEvent.setup();
    render(<RuntimeErrorBoundary><UnstableContent /></RuntimeErrorBoundary>);

    expect(screen.getByRole("alert")).toHaveTextContent("页面运行异常");
    expect(screen.getByText("render exploded")).toBeVisible();

    shouldThrow = false;
    await user.click(screen.getByRole("button", { name: "重试页面" }));
    expect(screen.getByText("页面已恢复")).toBeVisible();
  });
});
