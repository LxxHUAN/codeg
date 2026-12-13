import { fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"

// The registry is what is under test, not the pages it points at — each is
// replaced by a marker, which also keeps their data layers out of the test.
const loaders = vi.hoisted(() => ({
  imported: vi.fn(),
  waitForAutomations: undefined as Promise<void> | undefined,
}))
vi.mock("@/components/automations/automations-page", async () => {
  loaders.imported("automations")
  await loaders.waitForAutomations
  return {
    AutomationsPage: () => <div>PAGE automations</div>,
  }
})
vi.mock("@/components/automations/automations-chrome", () => ({
  AutomationsPageTitle: () => <div>TITLE automations</div>,
}))
vi.mock("@/components/tasks/tasks-page", () => {
  loaders.imported("tasks")
  return {
    TasksPage: () => <div>PAGE tasks</div>,
  }
})
vi.mock("@/components/tasks/tasks-page-title", () => ({
  TasksPageTitle: () => <div>TITLE tasks</div>,
}))
vi.mock("@/components/tasks/tasks-chrome-actions", () => ({
  TasksChromeActions: () => <div>ACTIONS tasks</div>,
}))
vi.mock("@/components/todo/todo-page", () => {
  loaders.imported("todo")
  return { TodoPage: () => <div>PAGE todo</div> }
})
vi.mock("@/components/todo/todo-chrome", () => ({
  TodoPageTitle: () => <div>TITLE todo</div>,
  TodoChromeActions: () => <div>ACTIONS todo</div>,
}))
vi.mock("@/components/group-chat/group-chat-page", () => {
  loaders.imported("groupChat")
  return {
    GroupChatPage: () => <div>PAGE groupChat</div>,
  }
})
vi.mock("@/components/group-chat/group-chat-page-title", () => ({
  GroupChatPageTitle: () => <div>TITLE groupChat</div>,
}))
vi.mock("@/components/forge/forge-page", () => {
  loaders.imported("forge")
  return {
    ForgePage: () => <div>PAGE forge</div>,
  }
})
vi.mock("@/components/forge/forge-chrome-actions", () => ({
  ForgeChromeActions: () => <div>ACTIONS forge</div>,
  ForgePageTitle: () => <div>TITLE forge</div>,
}))
vi.mock("@/components/token-usage/token-usage-page", () => {
  loaders.imported("tokenUsage")
  return {
    TokenUsagePage: () => <div>PAGE tokenUsage</div>,
  }
})
vi.mock("@/components/token-usage/token-usage-page-title", () => ({
  TokenUsagePageTitle: () => <div>TITLE tokenUsage</div>,
}))
vi.mock("@/components/token-usage/token-usage-chrome-actions", () => ({
  TokenUsageChromeActions: () => <div>ACTIONS tokenUsage</div>,
}))
vi.mock("@/components/usage-limits/usage-limits-page", () => {
  loaders.imported("usageLimits")
  return { UsageLimitsPage: () => <div>PAGE usageLimits</div> }
})
vi.mock("@/components/usage-limits/usage-limits-chrome", () => ({
  UsageLimitsPageTitle: () => <div>TITLE usageLimits</div>,
  UsageLimitsChromeActions: () => <div>ACTIONS usageLimits</div>,
}))
vi.mock("@/components/canvas/canvas-page", () => {
  loaders.imported("canvas")
  return {
    CanvasPage: () => <div>PAGE canvas</div>,
  }
})
vi.mock("@/components/canvas/canvas-page-title", () => ({
  CanvasPageTitle: () => <div>TITLE canvas</div>,
}))
vi.mock("@/components/personal-agent/personal-agent-page", () => ({
  PersonalAgentPage: () => <div>PAGE personalAgent</div>,
  PersonalAgentPageTitle: () => <div>TITLE personalAgent</div>,
  PersonalAgentChromeActions: () => <div>ACTIONS personalAgent</div>,
}))
vi.mock("@/components/harness/harness-chrome-actions", () => ({
  HarnessChromeActions: () => <div>ACTIONS harness</div>,
}))
vi.mock("@/components/extensions/extension-page", () => {
  loaders.imported("extension")
  return { ExtensionPage: () => <div>PAGE extension</div> }
})
vi.mock("@/components/extensions/extension-page-chrome", () => ({
  ExtensionPageTitle: () => <div>TITLE extension</div>,
}))
vi.mock("@/components/extensions/page-actions", () => ({
  ExtensionChromeActions: () => <div>ACTIONS extension</div>,
}))
vi.mock("@/components/harness/harness-page", () => {
  loaders.imported("harness")
  return {
    HarnessPage: () => <div>PAGE harness</div>,
  }
})
vi.mock("@/components/harness/harness-section-nav", () => ({
  HarnessPageTitle: () => <div>TITLE harness</div>,
}))

import {
  WorkbenchRouteProvider,
  useWorkbenchRoute,
  type WorkbenchRouteId,
} from "@/contexts/workbench-route-context"
import { SIDEBAR_NAV_ITEM_IDS } from "@/lib/sidebar-view-mode-storage"
import {
  WorkbenchRouteChromeActions,
  WorkbenchRoutePage,
  WorkbenchRouteStrip,
  useHasWorkbenchRouteStrip,
} from "./workbench-content"
import { preloadWorkbenchRoute } from "./workbench-route-pages"
import { WorkbenchRouteErrorBoundary } from "./workbench-route-error-boundary"

const FULL_PAGE_ROUTES: WorkbenchRouteId[] = [
  "personalAgent",
  "automations",
  "tasks",
  "todo",
  "groupChat",
  "forge",
  "tokenUsage",
  "usageLimits",
  "canvas",
  "harness",
  "extension",
]

function Go({ to }: { to: WorkbenchRouteId }) {
  const { setRoute } = useWorkbenchRoute()
  return (
    <button type="button" onClick={() => setRoute(to)}>
      go {to}
    </button>
  )
}

function HasStrip() {
  return (
    <span data-testid="has-strip">{String(useHasWorkbenchRouteStrip())}</span>
  )
}

function renderWorkbench(routes: WorkbenchRouteId[]) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <WorkbenchRouteProvider>
        {routes.map((route) => (
          <Go key={route} to={route} />
        ))}
        <HasStrip />
        <div data-testid="strip">
          <WorkbenchRouteStrip />
        </div>
        <div data-testid="actions">
          <WorkbenchRouteChromeActions buttonClassName="" iconClassName="" />
        </div>
        <div data-testid="page">
          <WorkbenchRoutePage />
        </div>
      </WorkbenchRouteProvider>
    </NextIntlClientProvider>
  )
}

describe("workbench route registry", () => {
  beforeEach(() => localStorage.clear())

  it("renders nothing over the conversation workspace", () => {
    renderWorkbench([])

    expect(screen.getByTestId("page").textContent).toBe("")
    expect(screen.getByTestId("strip").textContent).toBe("")
    expect(screen.getByTestId("has-strip").textContent).toBe("false")
    expect(loaders.imported).not.toHaveBeenCalled()
  })

  it("renders the restored personal agent immediately", () => {
    localStorage.setItem("workspace:last-view:local", "personalAgent")
    renderWorkbench([])
    expect(screen.getByText("PAGE personalAgent")).toBeVisible()
    expect(screen.getByText("TITLE personalAgent")).toBeVisible()
    expect(loaders.imported).not.toHaveBeenCalled()
  })

  it("keeps the title mounted during a cold navigation without preloading", async () => {
    let resolve!: () => void
    loaders.waitForAutomations = new Promise<void>((done) => {
      resolve = done
    })
    try {
      renderWorkbench(["automations"])
      expect(loaders.imported).not.toHaveBeenCalledWith("automations")

      fireEvent.click(screen.getByText("go automations"))
      const title = screen.getByText("TITLE automations")
      expect(title).toBeVisible()
      expect(screen.getByRole("status")).toBeInTheDocument()
      expect(screen.queryByText("PAGE automations")).toBeNull()

      resolve()
      expect(await screen.findByText("PAGE automations")).toBeVisible()
      expect(screen.getByText("TITLE automations")).toBe(title)
      expect(screen.queryByRole("status")).toBeNull()
    } finally {
      resolve()
    }
  })

  it("preloads a route module without changing the current view", async () => {
    renderWorkbench(["canvas"])
    preloadWorkbenchRoute("canvas")
    await vi.waitFor(() =>
      expect(loaders.imported).toHaveBeenCalledWith("canvas")
    )
    expect(screen.getByTestId("page")).toBeEmptyDOMElement()
    expect(screen.getByTestId("strip")).toBeEmptyDOMElement()
    fireEvent.click(screen.getByText("go canvas"))
    expect(await screen.findByText("PAGE canvas")).toBeVisible()
  })

  it("contains a route load failure alongside the conversation surface", () => {
    const failure = new Error("Route chunk unavailable")
    function FailedPage(): never {
      throw failure
    }
    const caught = vi.fn()
    const view = render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <div data-testid="conversation">Live conversation</div>
        <WorkbenchRouteErrorBoundary>
          <FailedPage />
        </WorkbenchRouteErrorBoundary>
      </NextIntlClientProvider>,
      { onCaughtError: caught }
    )
    const conversation = screen.getByTestId("conversation")
    expect(screen.getByRole("alert")).toHaveTextContent(failure.message)
    expect(caught).toHaveBeenCalledWith(failure, expect.anything())

    view.rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <div data-testid="conversation">Next streamed text</div>
      </NextIntlClientProvider>
    )
    expect(screen.getByTestId("conversation")).toBe(conversation)
    expect(conversation).toHaveTextContent("Next streamed text")
  })

  it.each(FULL_PAGE_ROUTES)(
    "gives the %s route its page and its title strip",
    async (route) => {
      renderWorkbench([route])
      fireEvent.click(screen.getByText(`go ${route}`))

      expect(screen.getByTestId("strip").textContent).toBe(`TITLE ${route}`)
      // The layout draws the strip's bottom border from this answer.
      expect(screen.getByTestId("has-strip").textContent).toBe("true")
      expect(
        await within(screen.getByTestId("page")).findByText(`PAGE ${route}`)
      ).toBeVisible()
    }
  )

  it("swaps the page when the route changes, and clears it on the way back", async () => {
    renderWorkbench(["harness", "tasks", "conversations"])

    fireEvent.click(screen.getByText("go harness"))
    expect(await screen.findByText("PAGE harness")).toBeVisible()

    fireEvent.click(screen.getByText("go tasks"))
    expect(await screen.findByText("PAGE tasks")).toBeVisible()

    fireEvent.click(screen.getByText("go conversations"))
    expect(screen.getByTestId("page").textContent).toBe("")
  })

  it("renders the active route's actions in the window chrome", () => {
    renderWorkbench([
      "harness",
      "tasks",
      "groupChat",
      "todo",
      "tokenUsage",
      "usageLimits",
      "canvas",
      "extension",
    ])

    fireEvent.click(screen.getByText("go harness"))
    expect(screen.getByTestId("actions").textContent).toBe("ACTIONS harness")

    // Token usage keeps a way to the limits page that switches cannot hide.
    fireEvent.click(screen.getByText("go tokenUsage"))
    expect(screen.getByTestId("actions").textContent).toBe("ACTIONS tokenUsage")
    // …and the limits page one back to the dashboard.
    fireEvent.click(screen.getByText("go usageLimits"))
    expect(screen.getByTestId("actions").textContent).toBe(
      "ACTIONS usageLimits"
    )

    fireEvent.click(screen.getByText("go tasks"))
    expect(screen.getByTestId("actions").textContent).toBe("ACTIONS tasks")

    fireEvent.click(screen.getByText("go groupChat"))
    expect(screen.getByTestId("actions").textContent).toBe("")

    fireEvent.click(screen.getByText("go todo"))
    expect(screen.getByTestId("actions").textContent).toBe("ACTIONS todo")
    // An extension page: the page's own header actions (API 1.3).
    fireEvent.click(screen.getByText("go extension"))
    expect(screen.getByTestId("actions").textContent).toBe("ACTIONS extension")

    // Control: a route with nothing of its own leaves the slot empty.
    fireEvent.click(screen.getByText("go canvas"))
    expect(screen.getByTestId("actions").textContent).toBe("")
  })

  it("has a page behind every row the sidebar can show", async () => {
    // The sidebar builds its rows from this list and calls `setRoute(id)` for
    // each: an id with no page would be a row that opens a blank screen.
    renderWorkbench([...SIDEBAR_NAV_ITEM_IDS])

    for (const id of SIDEBAR_NAV_ITEM_IDS) {
      fireEvent.click(screen.getByText(`go ${id}`))
      expect(screen.getByTestId("strip").textContent).toBe(`TITLE ${id}`)
      expect(
        await within(screen.getByTestId("page")).findByText(`PAGE ${id}`)
      ).toBeVisible()
    }
  })
})
