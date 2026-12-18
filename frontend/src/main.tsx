import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { AppShell } from "@/app/app-shell";
import { BootstrapBoundary } from "@/app/bootstrap-boundary";
import { AppProviders } from "@/app/providers";
import "@/styles.css";

const root = document.getElementById("root");
if (!root) throw new Error("Root element is missing");

createRoot(root).render(
  <StrictMode>
    <AppProviders>
      <BootstrapBoundary>
        <AppShell />
      </BootstrapBoundary>
    </AppProviders>
  </StrictMode>,
);
