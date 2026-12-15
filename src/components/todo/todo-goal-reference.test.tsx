import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import messages from "@/i18n/messages/zh-CN.json"
import { todoListGoals } from "@/lib/api"
import type { TodoConversationContext, TodoGoalDetail } from "@/lib/types"
import { TodoGoalReference } from "./todo-goal-reference"

vi.mock("@/contexts/workbench-route-context", () => ({
  useOptionalWorkbenchRoute: () => null,
}))

vi.mock("@/lib/api", () => ({ todoListGoals: vi.fn() }))

const onLinkGoal = vi.fn()
const onUnlinkGoal = vi.fn()
beforeEach(() => {
  vi.clearAllMocks()
})

function assistant(
  conversationId: number,
  status = "active",
  editable = false,
  explicit = true
) {
  // Older servers can include another conversation's goal in linkedGoals.
  const context: TodoConversationContext = {
    conversationId,
    eligible: false,
    trackingEnabled: false,
    policy: {
      enabled: true,
      mode: "off",
      origin: explicit ? "assistant_selection" : "default",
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
      <TodoGoalReference
        key={conversationId}
        context={context}
        onLinkGoal={editable ? onLinkGoal : undefined}
        onUnlinkGoal={editable ? onUnlinkGoal : undefined}
      />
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

it("never shows an inferred goal even if the conversation has a historical link", () => {
  const { container } = render(assistant(1, "active", false, false))
  expect(container.textContent).toBe("")
})

it("requires a deliberate choice and confirmation, and permits unlinking without deleting", async () => {
  vi.mocked(todoListGoals).mockResolvedValue([
    { id: "review", title: "算力评审", status: "active" },
    { id: "closed", title: "已结束", status: "done" },
  ] as TodoGoalDetail[])
  const { rerender } = render(assistant(1, "active", true, false))
  expect(todoListGoals).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole("button", { name: "关联到助手" }))
  const select = await screen.findByRole("combobox")
  expect(screen.queryByRole("option", { name: "已结束" })).toBeNull()
  expect(select).toHaveValue("")
  expect(screen.getByRole("button", { name: "关联到助手" })).toBeDisabled()
  fireEvent.change(select, { target: { value: "review" } })
  expect(onLinkGoal).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole("button", { name: "关联到助手" }))
  expect(onLinkGoal).toHaveBeenCalledExactlyOnceWith("review")
  rerender(assistant(1, "active", true))
  fireEvent.click(
    screen.getByRole("button", { name: messages.Todo.sessionUnlinkGoal })
  )
  expect(onUnlinkGoal).toHaveBeenCalledExactlyOnceWith("review")
})

it("discards an unfinished choice when switching assistants", async () => {
  vi.mocked(todoListGoals).mockResolvedValue([
    { id: "review", title: "算力评审", status: "active" },
  ] as TodoGoalDetail[])
  const { rerender } = render(assistant(1, "active", true, false))
  fireEvent.click(screen.getByRole("button", { name: "关联到助手" }))
  fireEvent.change(await screen.findByRole("combobox"), {
    target: { value: "review" },
  })
  rerender(assistant(2, "active", true, false))
  expect(screen.queryByRole("combobox")).toBeNull()
  expect(onLinkGoal).not.toHaveBeenCalled()
})
