import { QueryClientProvider } from "@tanstack/react-query";

import { queryClient } from "@/app/query-client";
import { RuntimeErrorBoundary } from "@/app/runtime-error-boundary";
import { ThemeProvider } from "@/app/theme-provider";
import { ToastProvider } from "@/components/ui/toast";
import { TaskEventsProvider } from "@/features/tasks/task-events-provider";

export function AppProviders({ children }: React.PropsWithChildren) {
  return <QueryClientProvider client={queryClient}>
    <ThemeProvider>
      <ToastProvider>
        <RuntimeErrorBoundary>
          <TaskEventsProvider>{children}</TaskEventsProvider>
        </RuntimeErrorBoundary>
      </ToastProvider>
    </ThemeProvider>
  </QueryClientProvider>;
}
