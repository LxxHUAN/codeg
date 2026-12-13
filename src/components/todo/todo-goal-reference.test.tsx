import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { expect, it, vi } from "vitest"
import messages from "@/i18n/messages/zh-CN.json"
import type { TodoConversationContext } from "@/lib/types"
import { TodoGoalReference } from "./todo-goal-reference"

vi.mock("@/contexts/workbench-route-context", () => ({
  useOptionalWorkbenchRoute: () => null,
}))

function assistant(conversationId: number, status = "active") {
  // Older servers can include another conversation's goal in linkedGoals.
  const context: TodoConversationContext = {
    conversationId,
    eligible: false,
    trackingEnabled: false,
    policy: {
      enabled: true,
      mode: "off",
      origin: "default",
      ownerFolderId: null,
      ownerSource: "unassigned_bucket",
      effect: "reference",
      canTrack: false,
      canAddMessage: true,
    },
    activeGoalId: "review",
    linkedGoals: [
      {
        id: "review",
        title: "算力评审",
        descriptionMd: "评审说明",
        subgoalsMd: "- [x] 一\n- [x] 二\n- [x] 三",
        status,
        folderId: null,
        origin: "agent",
        lockedFields: [],
        rev: 1,
        linkedConversationIds: [1],
      },
    ],
    recentEvents: [],
  }
  return (
    <NextIntlClientProvider locale="zh-CN" messages={messages}>
      <TodoGoalReference context={context} />
    </NextIntlClientProvider>
  )
}

it("removes another assistant's reference on switch and restores it on return", () => {
  const { rerender, container } = render(assistant(1))
  expect(screen.getByText("算力评审")).toBeTruthy()
  expect(container.textContent).toContain("3/3")
  rerender(assistant(2))
  expect(container.textContent).toBe("")
  rerender(assistant(1))
  expect(screen.getByText("算力评审")).toBeTruthy()
})

it("ignores an inactive reference even when the conversation is linked", () => {
  const { container } = render(assistant(1, "done"))
  expect(container.textContent).toBe("")
})
