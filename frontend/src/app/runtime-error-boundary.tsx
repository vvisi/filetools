import { Component, type ErrorInfo, type ReactNode } from "react";
import { AlertTriangle, RotateCw } from "lucide-react";

import { Button } from "@/components/ui/button";

interface RuntimeErrorBoundaryProps {
  children: ReactNode;
}

interface RuntimeErrorBoundaryState {
  error: Error | null;
}

export class RuntimeErrorBoundary extends Component<RuntimeErrorBoundaryProps, RuntimeErrorBoundaryState> {
  state: RuntimeErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): RuntimeErrorBoundaryState {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error("FileTools frontend runtime error", error, info);
  }

  private reset = (): void => {
    this.setState({ error: null });
  };

  render() {
    if (!this.state.error) return this.props.children;

    return <main className="flex h-full items-center justify-center bg-[var(--ft-background)] p-6 text-[var(--ft-text)]">
      <section role="alert" className="w-full max-w-lg rounded-xl border border-[var(--ft-border)] bg-[var(--ft-surface)] p-6 shadow-[var(--ft-shadow)]">
        <AlertTriangle className="size-8 text-[var(--ft-danger)]" aria-hidden="true" />
        <h1 className="mt-4 text-xl font-semibold">页面运行异常</h1>
        <p className="mt-2 text-sm leading-6 text-[var(--ft-muted)]">前端已停止渲染故障页面，后台任务不会因此被视为失败或已取消。</p>
        <p className="mt-3 break-words font-mono text-xs text-[var(--ft-muted)]">{this.state.error.message || "未知运行时错误"}</p>
        <div className="mt-5 flex flex-wrap gap-2">
          <Button type="button" onClick={this.reset}><RotateCw className="size-4" aria-hidden="true" />重试页面</Button>
          <Button type="button" variant="primary" onClick={() => window.location.reload()}>重新启动前端</Button>
        </div>
      </section>
    </main>;
  }
}
