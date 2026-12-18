import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ToastProvider } from "@/components/ui/toast";
import { useToast } from "@/components/ui/toast-context";

function ToastTrigger() {
  const { toast } = useToast();
  return <button type="button" onClick={() => toast({ title: "Saved", tone: "success" })}>Show toast</button>;
}

describe("ToastProvider", () => {
  afterEach(() => vi.restoreAllMocks());

  it("clears pending dismiss timers when the provider unmounts", () => {
    const clearTimeout = vi.spyOn(window, "clearTimeout");
    const view = render(<ToastProvider><ToastTrigger /></ToastProvider>);

    fireEvent.click(screen.getByRole("button", { name: "Show toast" }));
    expect(screen.getByText("Saved")).toBeVisible();

    view.unmount();
    expect(clearTimeout).toHaveBeenCalledTimes(1);
  });
});
