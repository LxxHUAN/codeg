"use client"

import type { ComponentType } from "react"
import {
  useWorkbenchRoute,
  type WorkbenchRouteId,
} from "@/contexts/workbench-route-context"
import { AutomationsPageTitle } from "@/components/automations/automations-chrome"
import { CanvasPageTitle } from "@/components/canvas/canvas-page-title"
import {
  ForgeChromeActions,
  ForgePageTitle,
} from "@/components/forge/forge-chrome-actions"
import { GroupChatPageTitle } from "@/components/group-chat/group-chat-page-title"
import { ExtensionPageTitle } from "@/components/extensions/extension-page-chrome"
import { ExtensionChromeActions } from "@/components/extensions/page-actions"
import {
  PersonalAgentChromeActions,
  PersonalAgentPage,
  PersonalAgentPageTitle,
} from "@/components/personal-agent/personal-agent-page"
import { HarnessChromeActions } from "@/components/harness/harness-chrome-actions"
import { HarnessPageTitle } from "@/components/harness/harness-section-nav"
import { TasksChromeActions } from "@/components/tasks/tasks-chrome-actions"
import { TasksPageTitle } from "@/components/tasks/tasks-page-title"
import { TodoPageTitle, TodoChromeActions } from "@/components/todo/todo-chrome"
import { TokenUsagePageTitle } from "@/components/token-usage/token-usage-page-title"
import { lazyWorkbenchPages } from "./workbench-route-pages"
import { WorkbenchRouteErrorBoundary } from "./workbench-route-error-boundary"
import { TokenUsageChromeActions } from "@/components/token-usage/token-usage-chrome-actions"
import {
  UsageLimitsChromeActions,
  UsageLimitsPageTitle,
} from "@/components/usage-limits/usage-limits-chrome"

/**
 * Registry of full-page routes that take over the main content region. The
 * `"conversations"` route is the default workspace and is intentionally absent
 * here — it is the fallback rendered underneath. To add a new left-sidebar
 * route: extend WorkbenchRouteId, add an entry below, and add a SidebarNavButton
 * that calls `setRoute("<id>")`.
 */
const WORKBENCH_ROUTES: Partial<Record<WorkbenchRouteId, ComponentType>> = {
  ...lazyWorkbenchPages,
  personalAgent: PersonalAgentPage,
}

/** Optional per-route content for the window-chrome strip above the page
 *  (the h-10 band the fixed corner overlays sit on) — e.g. the page title. */
const WORKBENCH_ROUTE_STRIPS: Partial<Record<WorkbenchRouteId, ComponentType>> =
  {
    personalAgent: PersonalAgentPageTitle,
    automations: AutomationsPageTitle,
    tasks: TasksPageTitle,
    todo: TodoPageTitle,
    groupChat: GroupChatPageTitle,
    forge: ForgePageTitle,
    tokenUsage: TokenUsagePageTitle,
    usageLimits: UsageLimitsPageTitle,
    canvas: CanvasPageTitle,
    harness: HarnessPageTitle,
    extension: ExtensionPageTitle,
  }

/** What a chrome cluster hands its route's buttons: the host's own button
 *  metrics, so one component fits both the desktop overlay (`h-6`) and the
 *  mobile title bar (`h-8`) without knowing which it is in. */
export interface WorkbenchChromeActionsProps {
  buttonClassName: string
  iconClassName: string
}

/** Optional per-route buttons for the window's top-right chrome cluster, drawn
 *  to the LEFT of the settings gear. A full-page route hides the terminal and
 *  aux toggles (they act on the workspace it covers), so its own page-level
 *  controls take that space instead of crowding the page. */
const WORKBENCH_ROUTE_CHROME_ACTIONS: Partial<
  Record<WorkbenchRouteId, ComponentType<WorkbenchChromeActionsProps>>
> = {
  personalAgent: PersonalAgentChromeActions,
  forge: ForgeChromeActions,
  tasks: TasksChromeActions,
  todo: TodoChromeActions,
  harness: HarnessChromeActions,
  tokenUsage: TokenUsageChromeActions,
  usageLimits: UsageLimitsChromeActions,
  extension: ExtensionChromeActions,
}

/**
 * Renders the active non-conversation route page, or nothing when the
 * conversation workspace is active. WorkspaceContent overlays this on top of the
 * (kept-mounted, hidden) conversation surface so live sessions survive the swap.
 */
export function WorkbenchRoutePage() {
  const { routeId } = useWorkbenchRoute()
  const Page = WORKBENCH_ROUTES[routeId]
  if (!Page) return null
  if (routeId === "personalAgent") return <Page />
  return (
    <WorkbenchRouteErrorBoundary key={routeId}>
      <Page />
    </WorkbenchRouteErrorBoundary>
  )
}

/** The active route's strip content (page title), or nothing. */
export function WorkbenchRouteStrip() {
  const { routeId } = useWorkbenchRoute()
  const Strip = WORKBENCH_ROUTE_STRIPS[routeId]
  return Strip ? <Strip /> : null
}

/** The active route's chrome-cluster buttons, or nothing. Rendered by both
 *  chrome hosts (RightEdgeChrome on desktop, FolderTitleBar on mobile). */
export function WorkbenchRouteChromeActions(
  props: WorkbenchChromeActionsProps
) {
  const { routeId } = useWorkbenchRoute()
  const Actions = WORKBENCH_ROUTE_CHROME_ACTIONS[routeId]
  return Actions ? <Actions {...props} /> : null
}

/** Whether the active route contributes chrome-strip content — lets the host
 *  style the band (e.g. its bottom border) only when a title renders. */
export function useHasWorkbenchRouteStrip(): boolean {
  const { routeId } = useWorkbenchRoute()
  return WORKBENCH_ROUTE_STRIPS[routeId] != null
}
