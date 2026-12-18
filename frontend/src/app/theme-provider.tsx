import { useLayoutEffect } from "react";

import { useShellStore } from "@/app/shell-store";

export function ThemeProvider({ children }: React.PropsWithChildren) {
  const theme = useShellStore((state) => state.theme);

  useLayoutEffect(() => {
    const root = document.documentElement;
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const apply = () => root.classList.toggle("dark", theme === "dark" || (theme === "system" && media.matches));
    apply();
    media.addEventListener("change", apply);
    return () => media.removeEventListener("change", apply);
  }, [theme]);

  return children;
}
