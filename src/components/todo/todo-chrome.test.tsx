import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { expect, it, vi } from "vitest"
import {
  useWorkbenchRoute,
  WorkbenchRouteProvider,
} from "@/contexts/workbench-route-context"
import messages from "@/i18n/messages/zh-CN.json"
import { TodoChromeActions } from "./todo-chrome"
import { listenForTodoChromeActions } from "./todo-chrome-action"

it("clears queued chrome actions when leaving TODO before its page mounts", () => {
  function Chrome() {
    const { routeId, setRoute } = useWorkbenchRoute()
    return (
      <>
        <button onClick={() => setRoute("todo")}>Enter TODO</button>
        <button onClick={() => setRoute("conversations")}>Leave TODO</button>
        {routeId === "todo" && (
          <TodoChromeActions buttonClassName="" iconClassName="" />
        )}
      </>
    )
  }

  const { container } = render(
    <NextIntlClientProvider locale="zh-CN" messages={messages}>
      <WorkbenchRouteProvider>
        <Chrome />
      </WorkbenchRouteProvider>
    </NextIntlClientProvider>
  )
  fireEvent.click(screen.getByText("Enter TODO"))
  fireEvent.click(screen.getByTitle(messages.Todo.newGoal))
  const file = new File(["# Goal"], "goal.md", { type: "text/markdown" })
  fireEvent.change(container.querySelector('input[type="file"]')!, {
    target: { files: [file] },
  })
  fireEvent.click(screen.getByText("Leave TODO"))
  fireEvent.click(screen.getByText("Enter TODO"))

  const onAction = vi.fn()
  const unlisten = listenForTodoChromeActions(onAction)
  try {
    expect(onAction).not.toHaveBeenCalled()
    fireEvent.click(screen.getByTitle(messages.Todo.newGoal))
    expect(onAction).toHaveBeenCalledExactlyOnceWith({ type: "new" })
    fireEvent.change(container.querySelector('input[type="file"]')!, {
      target: { files: [file] },
    })
    expect(onAction).toHaveBeenLastCalledWith({ type: "import", file })
    expect(onAction).toHaveBeenCalledTimes(2)
  } finally {
    unlisten()
  }
})
