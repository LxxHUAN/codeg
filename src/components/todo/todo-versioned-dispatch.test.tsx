import { fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import messages from "@/i18n/messages/en.json"
import { todoDispatch, todoReopenGoal } from "@/lib/api"
import type {
  TodoDispatchReceipt,
  TodoDispatchRequest,
  TodoGoalDetail,
} from "@/lib/types"
import { TodoDispatchDialog } from "./todo-dispatch-dialog"
import * as todoMarkdown from "./todo-markdown"

vi.mock("@/lib/api", async (original) => ({
  ...(await original<typeof import("@/lib/api")>()),
  todoDispatch: vi.fn(),
  todoReopenGoal: vi.fn(),
  personalAgentBots: vi
    .fn()
    .mockResolvedValue([{ id: 2, has_brain: true, name: "Reviewer" }]),
}))

vi.mock("@/contexts/tab-context", () => ({
  useTabActions: () => ({ openTab: vi.fn() }),
}))

vi.mock("@/contexts/workbench-route-context", () => ({
  useOptionalWorkbenchRoute: () => null,
}))

vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: (select: (state: unknown) => unknown) =>
    select({
      allFolders: [{ id: 7, name: "Engineering", kind: "regular" }],
      conversations: [{ id: 42, title: "Original thread" }],
    }),
}))

const original: TodoGoalDetail = {
  id: "goal",
  title: "Release review",
  descriptionMd: "Verify the release",
  subgoalsMd: "### Release\n- [x] Test\n  - [x] Test on both platforms",
  subgoals: [
    { ordinal: 0, id: "first" },
    { ordinal: 1, id: "platforms" },
  ],
  status: "done",
  writeVersion: 9007199254740992,
  writeVersionDecimal: "9007199254740993",
  linkedConversationIds: [42],
  priority: "p2",
  color: "#000",
  dueDate: null,
  pinned: false,
  tags: [],
  folderId: 7,
  folderName: "Engineering",
  mdSyncEnabled: false,
  mdSyncPath: null,
  mdLastSyncedAt: null,
  sortOrder: 0,
  createdAt: "2026-12-10T08:00:00Z",
  updatedAt: "2026-12-10T08:00:00Z",
  attachments: [],
}

function receiptFor(request: TodoDispatchRequest): TodoDispatchReceipt {
  return {
    ...request,
    dispatchId: "dispatch",
    subgoalId: request.subgoalId ?? null,
    goalTitleSnapshot: original.title,
    writeVersion: "9007199254740994",
    status: "sent",
    conversationId: null,
    workTaskId: null,
    reasonCode: null,
    createdAt: original.createdAt,
    updatedAt: original.updatedAt,
  }
}

function showDialog(goal: TodoGoalDetail, selected = false) {
  const onClose = vi.fn()
  const onGoalChanged = vi.fn()
  const onRefresh = vi.fn(async () => {})
  render(
    <NextIntlClientProvider locale="en" messages={messages} timeZone="UTC">
      <TodoDispatchDialog
        goal={goal}
        subgoalId={selected ? "platforms" : null}
        subgoalIndex={selected ? 2 : null}
        open
        onOpenChange={onClose}
        onGoalChanged={onGoalChanged}
        onRefreshGoal={onRefresh}
      />
    </NextIntlClientProvider>
  )
  return { onClose, onGoalChanged, onRefresh }
}

beforeEach(() => {
  vi.mocked(todoDispatch)
    .mockReset()
    .mockImplementation(async (request) => receiptFor(request))
  vi.mocked(todoReopenGoal).mockReset()
})

it("keeps the frozen checklist parsed while the continuation text changes", () => {
  const parse = vi.spyOn(todoMarkdown, "parseSubgoalsMd")
  try {
    showDialog({ ...original, id: "typing" }, true)
    expect(parse).toHaveBeenCalled()
    const initialCalls = parse.mock.calls.length
    const input = screen.getByRole("textbox", {
      name: messages.Todo.changeDescription,
    })
    const button = screen.getByRole("button", {
      name: messages.Todo.reopenAndDispatch,
    })
    expect(button).toBeDisabled()
    fireEvent.change(input, { target: { value: "Fix" } })
    expect(button).toBeEnabled()
    fireEvent.change(input, { target: { value: "Fix the tests" } })
    expect(parse).toHaveBeenCalledTimes(initialCalls)
  } finally {
    parse.mockRestore()
  }
})

it("does not dispatch the whole goal when subgoal identity is missing", () => {
  showDialog({ ...original, id: "missing-subgoal", subgoals: [] }, true)
  fireEvent.change(
    screen.getByRole("textbox", { name: messages.Todo.changeDescription }),
    {
      target: { value: "Review this item" },
    }
  )
  expect(
    screen.getByRole("button", { name: messages.Todo.reopenAndDispatch })
  ).toBeDisabled()
  expect(todoDispatch).not.toHaveBeenCalled()
})

it("retries the frozen original-conversation request with its stable subgoal ID and decimal version", async () => {
  vi.mocked(todoDispatch).mockRejectedValueOnce(new Error("Connection closed"))
  showDialog(original, true)
  expect(screen.getByText("Test on both platforms")).toBeVisible()
  expect(screen.getByText("9007199254740993")).toBeVisible()
  const change = screen.getByRole("textbox", {
    name: messages.Todo.changeDescription,
  })
  fireEvent.change(change, { target: { value: "Fix the test on Windows" } })
  fireEvent.click(
    screen.getByRole("button", { name: messages.Todo.reopenAndDispatch })
  )
  const retry = await screen.findByRole("button", {
    name: messages.Todo.retryDispatch,
  })
  await waitFor(() => expect(retry).toBeEnabled())
  expect(change).toBeDisabled()
  fireEvent.click(retry)
  await screen.findByText(messages.Todo.dispatchSent)
  const [first, second] = vi.mocked(todoDispatch).mock.calls
  expect(first[0]).toEqual({
    idempotencyKey: expect.any(String),
    goalId: original.id,
    subgoalId: "platforms",
    expectedWriteVersion: "9007199254740993",
    reopen: true,
    channel: "continue_conversation",
    target: {
      conversationId: 42,
      changeDescription: "Fix the test on Windows",
    },
    attachmentIds: [],
  })
  expect(first).toEqual(second)
})

it("can reopen without creating a dispatch", async () => {
  const reopened = { ...original, status: "active" }
  vi.mocked(todoReopenGoal).mockResolvedValueOnce(reopened)
  const { onGoalChanged, onClose } = showDialog(original, true)
  fireEvent.click(
    screen.getByRole("button", { name: messages.Todo.reopenOnly })
  )
  await waitFor(() => expect(onGoalChanged).toHaveBeenCalledWith(reopened))
  expect(onClose).toHaveBeenCalledWith(false)
  expect(todoReopenGoal).toHaveBeenCalledWith({
    goalId: original.id,
    subgoalId: "platforms",
    expectedWriteVersion: "9007199254740993",
  })
  expect(todoDispatch).not.toHaveBeenCalled()
})

it.each([
  ["conversation", "new_conversation", { folderId: 7 }],
  ["taskBoard", "work_task", { folderId: 7 }],
  ["assistant", "assistant", { assistantId: 2 }],
] as const)("uses the unified API for %s", async (label, channel, target) => {
  showDialog({ ...original, id: channel, status: "active" })
  fireEvent.click(screen.getByRole("radio", { name: messages.Todo[label] }))
  const submit = screen.getByRole("button", { name: messages.Todo.dispatch })
  await waitFor(() => expect(submit).toBeEnabled())
  fireEvent.click(submit)
  await screen.findByText(messages.Todo.dispatchSent)
  expect(todoDispatch).toHaveBeenCalledWith(
    expect.objectContaining({ channel, target, reopen: false })
  )
})

it("lets the user review a newer goal after a conflict", async () => {
  vi.mocked(todoDispatch).mockRejectedValueOnce({
    code: "todo_version_conflict",
    message: "Goal changed",
  })
  const { onClose, onRefresh } = showDialog({
    ...original,
    id: "conflict",
    linkedConversationIds: [],
    status: "active",
  })
  fireEvent.click(screen.getByRole("button", { name: messages.Todo.dispatch }))
  expect(await screen.findByRole("alert")).toHaveTextContent(
    messages.Todo.goalWriteConflict
  )
  fireEvent.click(
    screen.getByRole("button", { name: messages.Todo.reviewLatestGoal })
  )
  await waitFor(() => expect(onClose).toHaveBeenCalledWith(false))
  expect(onRefresh).toHaveBeenCalledTimes(1)
  expect(todoDispatch).toHaveBeenCalledTimes(1)
})
