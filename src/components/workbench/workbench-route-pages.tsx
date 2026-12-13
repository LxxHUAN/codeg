"use client"

import { Loader2 } from "lucide-react"
import dynamic from "next/dynamic"
import { useTranslations } from "next-intl"

const loaders = {
  usageLimits: () => import("@/components/usage-limits/usage-limits-page"),
  extension: () => import("@/components/extensions/extension-page"),
  automations: () => import("@/components/automations/automations-page"),
  canvas: () => import("@/components/canvas/canvas-page"),
  forge: () => import("@/components/forge/forge-page"),
  groupChat: () => import("@/components/group-chat/group-chat-page"),
  harness: () => import("@/components/harness/harness-page"),
  tasks: () => import("@/components/tasks/tasks-page"),
  todo: () => import("@/components/todo/todo-page"),
  tokenUsage: () => import("@/components/token-usage/token-usage-page"),
}

export type LazyWorkbenchRouteId = keyof typeof loaders

export function preloadWorkbenchRoute(routeId: LazyWorkbenchRouteId) {
  // The browser reuses the same chunk when the route mounts. A speculative
  // load failure should leave navigation free to attempt the import again.
  void loaders[routeId]().catch(() => {})
}

function WorkbenchRouteLoading() {
  const t = useTranslations("Folder.common")
  return (
    <div
      role="status"
      aria-label={t("loading")}
      className="flex h-full items-center justify-center"
    >
      <Loader2
        className="size-5 animate-spin text-muted-foreground/60"
        aria-hidden="true"
      />
    </div>
  )
}

// Keep imports inline for Next's chunk metadata. The aux panel and full
// Forge route render the same lazy component.
export const LazyForgePage = dynamic(
  () => import("@/components/forge/forge-page").then((mod) => mod.ForgePage),
  { ssr: false, loading: WorkbenchRouteLoading }
)

export const lazyWorkbenchPages = {
  usageLimits: dynamic(
    () =>
      import("@/components/usage-limits/usage-limits-page").then(
        (mod) => mod.UsageLimitsPage
      ),
    { ssr: false, loading: WorkbenchRouteLoading }
  ),
  extension: dynamic(
    () =>
      import("@/components/extensions/extension-page").then(
        (mod) => mod.ExtensionPage
      ),
    { ssr: false, loading: WorkbenchRouteLoading }
  ),
  automations: dynamic(
    () =>
      import("@/components/automations/automations-page").then(
        (mod) => mod.AutomationsPage
      ),
    { ssr: false, loading: WorkbenchRouteLoading }
  ),
  canvas: dynamic(
    () =>
      import("@/components/canvas/canvas-page").then((mod) => mod.CanvasPage),
    { ssr: false, loading: WorkbenchRouteLoading }
  ),
  forge: () => <LazyForgePage />,
  groupChat: dynamic(
    () =>
      import("@/components/group-chat/group-chat-page").then(
        (mod) => mod.GroupChatPage
      ),
    { ssr: false, loading: WorkbenchRouteLoading }
  ),
  harness: dynamic(
    () =>
      import("@/components/harness/harness-page").then(
        (mod) => mod.HarnessPage
      ),
    { ssr: false, loading: WorkbenchRouteLoading }
  ),
  tasks: dynamic(
    () => import("@/components/tasks/tasks-page").then((mod) => mod.TasksPage),
    { ssr: false, loading: WorkbenchRouteLoading }
  ),
  todo: dynamic(
    () => import("@/components/todo/todo-page").then((mod) => mod.TodoPage),
    { ssr: false, loading: WorkbenchRouteLoading }
  ),
  tokenUsage: dynamic(
    () =>
      import("@/components/token-usage/token-usage-page").then(
        (mod) => mod.TokenUsagePage
      ),
    { ssr: false, loading: WorkbenchRouteLoading }
  ),
}
