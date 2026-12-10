import {
  act,
  fireEvent,
  render,
  screen,
  within,
  waitFor,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import { beforeEach, expect, it, vi } from "vitest"
import { AuxPanelTodoTab } from "@/components/layout/aux-panel-todo-tab"
import {
  useWorkbenchRoute,
  WorkbenchRouteProvider,
} from "@/contexts/workbench-route-context"
import messages from "@/i18n/messages/zh-CN.json"
import {
  todoGetGoal,
  todoCreateGoal,
  todoImportMarkdown,
  todoListGoals,
  todoListTurnEvents,
  todoUpdateGoal,
  todoUndoConversationTurnEvent,
  todoRebindConversationTurnEvent,
  todoGetPolicyV2,
  todoAssignGoals,
} from "@/lib/api"
import type {
  TodoGoalDetail,
  TodoConversationTurnEventItem,
  TodoConversationSyncEventPayload,
  TodoTurnEventListQuery,
} from "@/lib/types"
import { TodoChromeActions } from "./todo-chrome"
import { TodoPage } from "./todo-page"
import { announceTodoChanged, requestSelectTodoGoal } from "./todo-shared"

vi.mock("@/lib/api", () => ({
  todoGetGoal: vi.fn(),
  todoCreateGoal: vi.fn(),
  todoImportMarkdown: vi.fn(),
  todoListGoals: vi.fn(),
  todoListTurnEvents: vi.fn(async () => []),
  todoUpdateGoal: vi.fn(),
  todoUndoConversationTurnEvent: vi.fn(),
  todoRebindConversationTurnEvent: vi.fn(),
  todoGetPolicyV2: vi.fn(),
  todoListDispatches: vi.fn(async () => []),
  todoListSuggestions: vi.fn(async () => []),
  todoAssignGoals: vi.fn(),
}))
const { subscribe, onTransportReconnect } = vi.hoisted(() => ({
  subscribe: vi
    .fn<
      (
        name: string,
        handler: (event: TodoConversationSyncEventPayload) => void
      ) => Promise<() => void>
    >()
    .mockResolvedValue(() => {}),
  onTransportReconnect: vi.fn<(callback: () => void) => () => void>(
    () => () => {}
  ),
}))
vi.mock("@/lib/platform", () => ({
  subscribe,
  onTransportReconnect,
}))
vi.mock("@/contexts/tab-context", () => ({
  useTabActions: () => ({ openTab: vi.fn() }),
}))
vi.mock("./todo-dispatch-dialog", () => ({ TodoDispatchDialog: () => null }))
const workspaceFolders = vi.hoisted(
  () => [] as { id: number; name: string; kind: string }[]
)
vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: (select: (state: unknown) => unknown) =>
    select({ allFolders: workspaceFolders }),
}))
const [first, second] = ["First", "Second"].map<TodoGoalDetail>((title) => ({
  id: title,
  title,
  subgoalsMd: `- [ ] ${title} task`,
  descriptionMd: "",
  status: "active",
  tags: [],
  attachments: [],
  priority: "p2",
  folderId: null,
  folderName: null,
  color: "#000",
  dueDate: null,
  pinned: false,
  mdSyncEnabled: false,
  mdSyncPath: null,
  mdLastSyncedAt: null,
  createdAt: "",
  updatedAt: "",
  sortOrder: 0,
}))

beforeEach(() => {
  vi.clearAllMocks()
  localStorage.clear()
  sessionStorage.clear()
  vi.mocked(todoListGoals).mockResolvedValue([first, second])
  vi.mocked(todoListTurnEvents).mockResolvedValue([])
  vi.mocked(todoGetPolicyV2).mockResolvedValue({ enabled: false })
  workspaceFolders.length = 0
})

function mount() {
  return render(
    <NextIntlClientProvider locale="zh-CN" messages={messages}>
      <TodoPage />
    </NextIntlClientProvider>
  )
}

it("reminds about older unassigned goals and assigns the selected batch to a regular project", async () => {
  const old = new Date(Date.now() - 25 * 60 * 60 * 1000).toISOString()
  const before = [
    { ...first, createdAt: old },
    { ...second, folderId: 8 },
  ]
  workspaceFolders.push(
    { id: 7, name: "Engineering", kind: "regular" },
    { id: 8, name: "Chat scratch", kind: "chat" }
  )
  vi.mocked(todoListGoals).mockResolvedValue(before)
  vi.mocked(todoGetPolicyV2).mockResolvedValue({ enabled: true })
  vi.mocked(todoAssignGoals).mockResolvedValue(
    before.map((goal) => ({ ...goal, folderId: 7, folderName: "Engineering" }))
  )
  mount()

  fireEvent.click(await screen.findByRole("button", { name: /^待归属/ }))
  expect(await screen.findByText("超过 24 小时未归属（1 项）")).toBeVisible()
  fireEvent.click(
    screen.getByRole("checkbox", { name: messages.Todo.selectVisibleGoals })
  )
  const projects = screen.getByRole("combobox", {
    name: messages.Todo.targetFolder,
  })
  expect(
    within(projects).queryByRole("option", { name: "Chat scratch" })
  ).not.toBeInTheDocument()
  fireEvent.change(projects, { target: { value: "7" } })
  fireEvent.click(screen.getByRole("button", { name: "批量归属（2 项）" }))
  await waitFor(() =>
    expect(todoAssignGoals).toHaveBeenCalledWith({
      goalIds: [first.id, second.id],
      folderId: 7,
    })
  )
  expect(await screen.findByText(messages.Todo.noGoals)).toBeVisible()
})

it.each(["newGoal", "import"] as const)(
  "handles a cold chrome %s click when the TODO page mounts",
  async (action) => {
    const picker = vi
      .spyOn(HTMLInputElement.prototype, "click")
      .mockImplementation(() => {})
    const renderTodo = (ready: boolean) => (
      <NextIntlClientProvider locale="zh-CN" messages={messages}>
        <TodoChromeActions buttonClassName="" iconClassName="" />
        {ready && <TodoPage />}
      </NextIntlClientProvider>
    )
    const { container, rerender } = render(renderTodo(false))
    try {
      fireEvent.click(screen.getByTitle(messages.Todo[action]))
      const markdown = "# Imported goal"
      if (action === "import") {
        expect(picker).toHaveBeenCalledTimes(1)
        vi.mocked(todoImportMarkdown).mockResolvedValue(first)
        const file = new File([markdown], "goal.md", { type: "text/markdown" })
        Object.defineProperty(file, "text", { value: async () => markdown })
        fireEvent.change(container.querySelector('input[type="file"]')!, {
          target: { files: [file] },
        })
        expect(todoImportMarkdown).not.toHaveBeenCalled()
      }

      rerender(renderTodo(true))
      if (action === "newGoal") {
        expect(
          await screen.findByRole("dialog", { name: messages.Todo.newGoal })
        ).toBeVisible()
      } else {
        await waitFor(() =>
          expect(todoImportMarkdown).toHaveBeenCalledExactlyOnceWith({
            markdown,
            folderId: null,
            mdSyncPath: null,
          })
        )
      }
    } finally {
      picker.mockRestore()
    }
  }
)

it("sorts auxiliary goals, updates saved progress in place and opens the selected goal", async () => {
  const user = userEvent.setup()
  const pinned = { ...second, pinned: true, priority: "p3" }
  const urgent = { ...first, id: "urgent", title: "Urgent", priority: "high" }
  const list = vi.mocked(todoListGoals)
  list.mockResolvedValue([first, pinned, urgent])
  const updated = { ...pinned, subgoalsMd: "- [x] Second task" }
  vi.mocked(todoUpdateGoal).mockResolvedValue(updated)

  function TodoSurface() {
    const { routeId } = useWorkbenchRoute()
    return routeId === "todo" ? <TodoPage /> : <AuxPanelTodoTab />
  }

  render(
    <NextIntlClientProvider locale="zh-CN" messages={messages}>
      <WorkbenchRouteProvider>
        <TodoSurface />
      </WorkbenchRouteProvider>
    </NextIntlClientProvider>
  )

  const title = await screen.findByRole("button", { name: "Second" })
  const toggle = screen.getByRole("checkbox", { name: "Second task" })
  await user.click(toggle)
  expect(await screen.findByText("1/1")).toBeVisible()
  expect(toggle).toBeChecked()
  expect(todoUpdateGoal).toHaveBeenCalledWith(second.id, {
    subgoalsMd: updated.subgoalsMd,
  })
  expect(list).toHaveBeenCalledTimes(1)
  expect(
    screen
      .getAllByRole("button", { name: /^(First|Second|Urgent)$/ })
      .map((button) => button.textContent)
  ).toEqual(["Second", "Urgent", "First"])

  list.mockResolvedValue([first, updated, urgent])
  await user.click(title)
  expect(await screen.findByDisplayValue("Second task")).toBeVisible()
})

it("protects dirty source from goal selection and a refresh that removes the open goal", async () => {
  const user = userEvent.setup()
  const list = vi.mocked(todoListGoals).mockResolvedValue([first, second])
  mount()
  await screen.findByDisplayValue("First task")
  await user.click(screen.getByRole("button", { name: messages.Todo.markdown }))
  const source = screen.getByRole("textbox", { name: "Markdown source" })
  fireEvent.change(source, { target: { value: "keep my draft" } })
  await act(async () =>
    announceTodoChanged({ goal: first, source: "todo-page" })
  )
  expect(list).toHaveBeenCalledTimes(1)
  await user.click(
    screen.getByRole("button", { name: messages.Todo.closeDetail })
  )
  fireEvent.keyDown(document.body, { key: "Escape" })
  expect(source).toHaveValue("keep my draft")
  await user.click(screen.getByText("Second"))
  await act(async () => requestSelectTodoGoal(second.id))
  expect(source).toHaveValue("keep my draft")
  list.mockResolvedValue([second])
  await act(async () => announceTodoChanged())
  expect(screen.getByRole("textbox", { name: "Markdown source" })).toHaveValue(
    "keep my draft"
  )
  await user.click(screen.getByRole("button", { name: "还原" }))
  expect(await screen.findByDisplayValue("Second task")).toBeVisible()
})

const turn: TodoConversationTurnEventItem = {
  id: "turn",
  conversationId: 7,
  conversationTitle: "Planning meeting",
  turnKey: "t1",
  goalId: first.id,
  goalTitle: first.title,
  relation: "continue",
  source: "agent",
  summary: "Added review checklist",
  ops: [
    {
      op: "add_subgoals",
      goalId: first.id,
      goalTitle: first.title,
      detail: "S1",
    },
  ],
  skippedLocked: [first.id + ":title"],
  createdAt: "2026-11-30T12:00:00Z",
  revertedAt: null,
}

it("moves cards with drag and accessible controls, updates locally and respects typing", async () => {
  const user = userEvent.setup()
  const { container } = mount()
  await screen.findByDisplayValue("First task")
  const group = screen.getByRole("combobox", { name: messages.Todo.groupBy })
  await user.selectOptions(group, "none")
  const search = screen.getByRole("textbox", { name: messages.Todo.search })
  await user.type(search, "b")
  expect(container.querySelector("[data-goal-card]")).toBeNull()
  await user.clear(search)
  search.blur()
  fireEvent.keyDown(document.body, { key: "b" })
  expect(group).toHaveValue("status")
  const card = container.querySelector<HTMLElement>('[data-goal-card="First"]')!
  expect(card).toBeInTheDocument()
  const transfer = new Map<string, string>()
  const dataTransfer = {
    types: ["application/x-codeg-goal"],
    setData: (k: string, v: string) => transfer.set(k, v),
    getData: (k: string) => transfer.get(k),
  }
  vi.mocked(todoUpdateGoal).mockResolvedValue({ ...first, status: "done" })
  fireEvent.dragStart(card, { dataTransfer })
  const done = container.querySelector('[data-goal-column="done"]')!
  fireEvent.dragOver(done, { dataTransfer })
  fireEvent.drop(done, { dataTransfer })
  await waitFor(() =>
    expect(done.querySelector('[data-goal-card="First"]')).toBeInTheDocument()
  )
  expect(todoUpdateGoal).toHaveBeenCalledWith(first.id, { status: "done" })
  vi.mocked(todoUpdateGoal).mockResolvedValue({ ...first, status: "paused" })
  await user.click(
    within(done.querySelector<HTMLElement>("[data-goal-card]")!).getByRole(
      "button",
      {
        name: messages.Todo.moveColumn.replace(
          "{column}",
          messages.Todo.paused
        ),
      }
    )
  )
  expect(todoUpdateGoal).toHaveBeenLastCalledWith(first.id, {
    status: "paused",
  })
  expect(todoListGoals).toHaveBeenCalledTimes(1)
  await user.click(screen.getByRole("button", { name: messages.Todo.list }))
  expect(container.querySelector('[data-goal-row="First"]')).toBeInTheDocument()
})

it("reviews a real turn, restores pending on rebind and refreshes on undo", async () => {
  const user = userEvent.setup()
  vi.mocked(todoListTurnEvents).mockImplementation(async (q) =>
    q?.goalId ? [] : [turn]
  )
  mount()
  await screen.findByDisplayValue("First task")
  const nav = await screen.findByRole("button", {
    name: new RegExp(messages.Todo.triage),
  })
  await user.click(nav)
  expect(nav).toHaveTextContent("1")
  expect(screen.getByText("Planning meeting")).toBeVisible()
  await user.click(screen.getByRole("button", { name: messages.Todo.approve }))
  expect(nav).not.toHaveTextContent("1")
  expect(
    screen.queryByRole("button", { name: messages.Todo.approve })
  ).toBeNull()
  const rebound = { ...turn, goalId: second.id, goalTitle: second.title }
  vi.mocked(todoListTurnEvents).mockResolvedValue([rebound])
  await user.selectOptions(
    screen.getByRole("combobox", { name: messages.Todo.sessionChooseGoal }),
    second.id
  )
  await user.click(
    screen.getByRole("button", { name: messages.Todo.sessionRebindGoal })
  )
  expect(todoRebindConversationTurnEvent).toHaveBeenCalledWith({
    eventId: turn.id,
    targetGoalId: second.id,
  })
  expect(
    await screen.findByRole("button", { name: messages.Todo.approve })
  ).toBeVisible()
  vi.mocked(todoListTurnEvents).mockResolvedValue([
    { ...rebound, revertedAt: "2026-11-30T12:30:00Z" },
  ])
  await user.click(
    screen.getByRole("button", { name: messages.Todo.sessionUndoTurn })
  )
  expect(await screen.findByText(messages.Todo.sessionReverted)).toBeVisible()
  expect(todoUndoConversationTurnEvent).toHaveBeenCalledWith({
    eventId: turn.id,
  })
  expect(todoListGoals).toHaveBeenCalledTimes(3)
  expect(nav).not.toHaveTextContent("1")
})

it("keeps a turn pending and reports an undo conflict in Triage", async () => {
  const failure = vi.spyOn(toast, "error").mockImplementation(() => "")
  vi.mocked(todoListTurnEvents).mockResolvedValue([turn])
  vi.mocked(todoUndoConversationTurnEvent).mockRejectedValueOnce({
    code: "undo_conflict",
    message: "The goal changed",
    data: {
      conflicts: [
        {
          goalId: first.id,
          reason: "version_mismatch",
          expectedRev: 2,
          currentRev: 3,
        },
      ],
    },
  })
  try {
    const user = userEvent.setup()
    mount()
    const nav = await screen.findByRole("button", {
      name: new RegExp(messages.Todo.triage),
    })
    await user.click(nav)
    await user.click(
      await screen.findByRole("button", { name: messages.Todo.sessionUndoTurn })
    )
    await waitFor(() =>
      expect(failure).toHaveBeenCalledWith(messages.Todo.sessionUndoConflict)
    )
    expect(nav).toHaveTextContent("1")
    expect(screen.queryByText(messages.Todo.sessionReverted)).toBeNull()
  } finally {
    failure.mockRestore()
  }
})

it("takes Ctrl+K before global search, jumps to a goal and releases the shortcut on unmount", async () => {
  const user = userEvent.setup()
  const { unmount } = mount()
  await screen.findByDisplayValue("First task")
  const globalSearch = vi.fn()
  window.addEventListener("keydown", globalSearch)
  try {
    const event = new KeyboardEvent("keydown", {
      key: "k",
      ctrlKey: true,
      bubbles: true,
      cancelable: true,
    })
    act(() => {
      document.body.dispatchEvent(event)
    })
    expect(event.defaultPrevented).toBe(true)
    expect(globalSearch).not.toHaveBeenCalled()
    const dialog = screen.getByRole("dialog", { name: messages.Todo.commands })
    await user.type(within(dialog).getByRole("combobox"), "Second")
    await user.keyboard("{Enter}")
    expect(await screen.findByDisplayValue("Second task")).toBeVisible()
    unmount()
    globalSearch.mockClear()
    fireEvent.keyDown(document.body, { key: "k", metaKey: true })
    expect(globalSearch).toHaveBeenCalledOnce()
  } finally {
    window.removeEventListener("keydown", globalSearch)
  }
})

it("blocks Ctrl+K from opening either command dialog while shortcuts help is open", async () => {
  mount()
  await screen.findByDisplayValue("First task")
  fireEvent.keyDown(document.body, { key: "?" })
  const help = screen.getByRole("dialog", { name: messages.Todo.shortcuts })
  const globalWindow = vi.fn()
  const globalDocument = vi.fn()
  window.addEventListener("keydown", globalWindow)
  document.addEventListener("keydown", globalDocument)
  try {
    expect(fireEvent.keyDown(help, { key: "k", ctrlKey: true })).toBe(false)
    expect(
      screen.queryByRole("dialog", { name: messages.Todo.commands })
    ).toBeNull()
    expect(globalWindow).not.toHaveBeenCalled()
    expect(globalDocument).not.toHaveBeenCalled()
    expect(help).toBeVisible()
  } finally {
    window.removeEventListener("keydown", globalWindow)
    document.removeEventListener("keydown", globalDocument)
  }
})

it("locks affected fields without dropping existing locks and reads the selected goal timeline", async () => {
  const user = userEvent.setup()
  vi.mocked(todoListGoals).mockResolvedValue([
    { ...first, lockedFields: ["description_md"] },
    second,
  ])
  vi.mocked(todoListTurnEvents).mockResolvedValue([turn])
  vi.mocked(todoUpdateGoal).mockResolvedValue({
    ...first,
    lockedFields: ["description_md", "subgoals_md"],
  })
  mount()
  await screen.findByText(turn.summary)
  expect(todoListTurnEvents).toHaveBeenCalledWith({
    goalId: first.id,
    limit: 20,
  })
  await user.click(
    screen.getByRole("button", { name: new RegExp(messages.Todo.triage) })
  )
  await user.click(
    screen.getByRole("button", { name: messages.Todo.lockAffected })
  )
  expect(todoUpdateGoal).toHaveBeenCalledWith(first.id, {
    lockedFields: ["description_md", "subgoals_md"],
  })
  expect(
    screen.queryByRole("button", { name: messages.Todo.approve })
  ).toBeNull()
})

it("navigates visible rows by keyboard and leaves popovers and dialogs in control", async () => {
  const user = userEvent.setup()
  const { container } = mount()
  await screen.findByDisplayValue("First task")
  await user.keyboard("j")
  const secondTitle = container.querySelector(
    '[data-goal-row="Second"] [data-goal-open]'
  )
  expect(secondTitle).toHaveFocus()
  await user.keyboard("{Enter}")
  expect(await screen.findByDisplayValue("Second task")).toBeVisible()
  await user.keyboard("{Escape}")
  expect(screen.queryByDisplayValue("Second task")).toBeNull()
  await user.click(screen.getByRole("button", { name: messages.Todo.display }))
  const compact = screen.getByRole("checkbox", { name: messages.Todo.compact })
  await user.click(compact)
  expect(JSON.parse(localStorage.getItem("codeg:todo:display")!)).toMatchObject(
    { compact: false }
  )
  fireEvent.keyDown(document.body, { key: "b" })
  expect(container.querySelector("[data-goal-card]")).toBeNull()
  await user.keyboard("{Escape}")
  await user.keyboard("?")
  expect(
    screen.getByRole("dialog", { name: messages.Todo.shortcuts })
  ).toBeVisible()
  fireEvent.keyDown(document.body, { key: "b" })
  expect(container.querySelector("[data-goal-card]")).toBeNull()
})

it("creates directly in the chosen board column", async () => {
  const user = userEvent.setup()
  const { container } = mount()
  await screen.findByDisplayValue("First task")
  await user.click(screen.getByRole("button", { name: messages.Todo.board }))
  const column = container.querySelector<HTMLElement>(
    '[data-goal-column="paused"]'
  )!
  await user.click(
    within(column).getByRole("button", {
      name: new RegExp(messages.Todo.newGoal),
    })
  )
  const dialog = screen.getByRole("dialog", { name: messages.Todo.newGoal })
  await user.type(
    within(dialog).getByRole("textbox", {
      name: messages.Tasks.titleLabel,
    }),
    "New goal"
  )
  vi.mocked(todoCreateGoal).mockResolvedValue({
    ...first,
    id: "new",
    title: "New goal",
    status: "paused",
  })
  await user.click(
    within(dialog).getByRole("button", {
      name: messages.Todo.create,
    })
  )
  expect(todoCreateGoal).toHaveBeenCalledWith(
    expect.objectContaining({ title: "New goal", status: "paused" })
  )
})

it("handles a manual backend change and its conversation relay without reloading the entire list", async () => {
  mount()
  await screen.findByDisplayValue("First task")
  vi.mocked(todoGetGoal).mockResolvedValue({
    ...first,
    title: "Updated elsewhere",
    rev: 2,
  })
  const receive = subscribe.mock.calls[0][1]
  await act(async () => {
    receive({
      conversationId: 7,
      activeGoalId: first.id,
      eventId: null,
      reason: "manual_goal_change",
    })
    receive({
      conversationId: 8,
      activeGoalId: first.id,
      eventId: null,
      reason: "manual_goal_change",
    })
    announceTodoChanged({ source: "conversation-sync" })
  })
  expect(await screen.findByDisplayValue("Updated elsewhere")).toBeVisible()
  expect(todoGetGoal).toHaveBeenCalledTimes(1)
  expect(todoGetGoal).toHaveBeenCalledWith(first.id)
  expect(todoListGoals).toHaveBeenCalledTimes(1)
})

it("coalesces manual goal changes across ticks and keeps the latest revision", async () => {
  mount()
  await screen.findByDisplayValue("First task")
  const latest = { ...first, rev: 2, title: "Latest title" }
  act(() => announceTodoChanged({ goal: latest }))
  vi.mocked(todoGetGoal).mockResolvedValue({ ...first, rev: 1 })
  const receive = subscribe.mock.calls[0][1]
  const change: TodoConversationSyncEventPayload = {
    conversationId: 7,
    activeGoalId: first.id,
    eventId: null,
    reason: "manual_goal_change",
  }

  vi.useFakeTimers()
  try {
    await act(async () => {
      receive(change)
      setTimeout(() => receive({ ...change, conversationId: 8 }), 10)
      await vi.advanceTimersByTimeAsync(60)
    })
    expect(todoGetGoal).toHaveBeenCalledTimes(1)
    expect(todoGetGoal).toHaveBeenCalledWith(first.id)
    expect(screen.getByDisplayValue(latest.title)).toBeVisible()
  } finally {
    vi.useRealTimers()
  }
})

it("keeps a pending manual goal read after a local save", async () => {
  mount()
  await screen.findByDisplayValue(first.title)
  const local = { ...first, rev: 2, title: "Local save" }
  const remote = { ...first, rev: 3, title: "Backend update" }
  vi.mocked(todoGetGoal).mockResolvedValueOnce(remote)
  const receive = subscribe.mock.calls[0][1]

  vi.useFakeTimers()
  try {
    await act(async () => {
      receive({
        conversationId: 7,
        activeGoalId: first.id,
        eventId: null,
        reason: "manual_goal_change",
      })
      await vi.advanceTimersByTimeAsync(25)
      announceTodoChanged({ source: "aux-panel", goal: local })
    })
    expect(screen.getByDisplayValue(local.title)).toBeVisible()
    expect(todoGetGoal).not.toHaveBeenCalled()

    await act(async () => {
      await vi.advanceTimersByTimeAsync(25)
    })
    expect(todoGetGoal).toHaveBeenCalledTimes(1)
    expect(todoGetGoal).toHaveBeenCalledWith(first.id)
    expect(screen.getByDisplayValue(remote.title)).toBeVisible()
  } finally {
    vi.useRealTimers()
  }
})

it("preserves a local change across an older list read while still accepting its events", async () => {
  const user = userEvent.setup()
  mount()
  await screen.findByDisplayValue("First task")
  let finishGoals!: (goals: TodoGoalDetail[]) => void
  let finishEvents!: (events: TodoConversationTurnEventItem[]) => void
  vi.mocked(todoListGoals).mockReturnValueOnce(
    new Promise((resolve) => {
      finishGoals = resolve
    })
  )
  vi.mocked(todoListTurnEvents).mockReturnValueOnce(
    new Promise((resolve) => {
      finishEvents = resolve
    })
  )
  act(() => announceTodoChanged())
  const saved = { ...first, subgoalsMd: "- [x] First task", rev: 2 }
  vi.mocked(todoUpdateGoal).mockResolvedValue(saved)
  await user.click(
    screen.getByRole("checkbox", { name: "Complete First task" })
  )
  await act(async () => {
    finishGoals([first, { ...second, title: "Also updated" }])
    finishEvents([turn])
  })
  expect(
    screen.getByRole("checkbox", { name: "Complete First task" })
  ).toBeChecked()
  expect(screen.getByText("Also updated")).toBeVisible()
  expect(
    screen.getByRole("button", { name: new RegExp(messages.Todo.triage) })
  ).toHaveTextContent("1")
})

it("renders the lower revision with a higher write version after undo", async () => {
  const user = userEvent.setup()
  vi.mocked(todoListGoals).mockResolvedValue([
    {
      ...first,
      rev: 2,
      writeVersion: 4,
      title: "Edited",
      subgoalsMd: "- [ ] Superseded",
    },
  ])
  vi.mocked(todoListTurnEvents).mockResolvedValue([turn])
  mount()
  await screen.findByDisplayValue("Edited")
  expect(screen.getByDisplayValue("Superseded")).toBeVisible()
  const undo = await screen.findByRole("button", {
    name: messages.Todo.sessionUndoTurn,
  })
  vi.mocked(todoListGoals).mockResolvedValue([
    { ...first, rev: 1, writeVersion: 5 },
  ])
  await user.click(undo)
  expect(await screen.findByDisplayValue(first.title)).toBeVisible()
  expect(screen.getByDisplayValue("First task")).toBeVisible()
  vi.mocked(todoUpdateGoal).mockResolvedValue({
    ...first,
    rev: 2,
    writeVersion: 6,
    subgoalsMd: "- [x] First task",
  })
  await user.click(
    screen.getByRole("checkbox", { name: "Complete First task" })
  )
  expect(todoUpdateGoal).toHaveBeenLastCalledWith(first.id, {
    subgoalsMd: "- [x] First task",
    expectedVersion: 5,
  })
})

it.each([
  ["continue", "title", ["title"], []],
  ["complete", "", ["status"], []],
  ["continue", "", ["title", "description_md", "status"], []],
  ["continue", "status", ["status"], turn.skippedLocked],
] as const)(
  "locks update_goal fields for %s with detail %s",
  async (relation, detail, fields, skippedLocked) => {
    const user = userEvent.setup()
    vi.mocked(todoListGoals).mockResolvedValue([
      { ...first, lockedFields: [] },
      second,
    ])
    vi.mocked(todoListTurnEvents).mockResolvedValue([
      {
        ...turn,
        relation,
        skippedLocked: [...skippedLocked],
        ops: [{ ...turn.ops[0], op: "update_goal", detail }],
      },
    ])
    vi.mocked(todoUpdateGoal).mockResolvedValue(first)
    mount()
    await user.click(
      await screen.findByRole("button", {
        name: new RegExp(messages.Todo.triage),
      })
    )
    await user.click(
      screen.getByRole("button", { name: messages.Todo.lockAffected })
    )
    expect(todoUpdateGoal).toHaveBeenCalledWith(first.id, {
      lockedFields: fields,
    })
  }
)

it("disables field locking for rebind and switch_goal", async () => {
  const user = userEvent.setup()
  vi.mocked(todoListTurnEvents).mockResolvedValue(
    ["rebind", "switch_goal"].map((op) => ({
      ...turn,
      id: op,
      ops: [{ ...turn.ops[0], op, detail: "" }],
    }))
  )
  mount()
  await user.click(
    await screen.findByRole("button", {
      name: new RegExp(messages.Todo.triage),
    })
  )
  const buttons = screen.getAllByRole("button", {
    name: messages.Todo.lockAffected,
  })
  expect(buttons).toHaveLength(2)
  for (const button of buttons) expect(button).toBeDisabled()
})

it.each(["dialog", "alertdialog"])(
  "consumes Ctrl/Cmd+K and leaves Escape to an open %s",
  async (role) => {
    mount()
    const title = await screen.findByDisplayValue("First task")
    const overlay = document.createElement("div")
    overlay.setAttribute("role", role)
    const input = overlay.appendChild(document.createElement("input"))
    document.body.appendChild(overlay)
    try {
      input.focus()
      expect(fireEvent.keyDown(input, { key: "k", ctrlKey: true })).toBe(false)
      expect(
        screen.queryByRole("dialog", { name: messages.Todo.commands })
      ).toBeNull()
      input.blur()
      fireEvent.keyDown(document.body, { key: "Escape" })
      expect(title).toBeVisible()
      overlay.dataset.state = "closed"
      input.focus()
      expect(fireEvent.keyDown(input, { key: "k", metaKey: true })).toBe(false)
    } finally {
      overlay.remove()
    }
  }
)

it("keeps list shortcuts out of the goal detail", async () => {
  mount()
  const task = await screen.findByDisplayValue("First task")
  const heading = screen.getByRole("heading", { name: messages.Todo.subgoals })
  heading.tabIndex = -1
  heading.focus()
  for (const key of [" ", "Enter", "ArrowDown"]) {
    expect(fireEvent.keyDown(heading, { key })).toBe(true)
    expect(heading).toHaveFocus()
    expect(task).toBeVisible()
  }
})

it("loads older pending events and keeps them visible after an undo refresh", async () => {
  const user = userEvent.setup()
  const firstPage = Array.from({ length: 50 }, (_, i) => ({
    ...turn,
    id: String(100 - i).padStart(3, "0"),
  }))
  const earlier = {
    ...turn,
    createdAt: "2026-11-30T11:00:00Z",
    summary: "Earlier pending turn",
  }
  const list = vi.mocked(todoListTurnEvents)
  list.mockImplementation(async (q) =>
    q?.goalId ? [] : q?.beforeId ? [earlier] : firstPage
  )
  mount()
  await user.click(
    await screen.findByRole("button", {
      name: new RegExp(messages.Todo.triage),
    })
  )
  await user.click(
    screen.getByRole("button", { name: messages.Todo.sessionShowAllEvents })
  )
  expect(todoListTurnEvents).toHaveBeenCalledWith({
    limit: 50,
    beforeCreatedAt: turn.createdAt,
    beforeId: "051",
  })
  const earlierSummary = await screen.findByText(earlier.summary)
  expect(earlierSummary).toBeVisible()
  expect(screen.getAllByRole("article")).toHaveLength(51)
  expect(
    screen.queryByRole("button", { name: messages.Todo.sessionShowAllEvents })
  ).toBeNull()

  const reverted = { ...earlier, revertedAt: "2026-11-30T12:30:00Z" }
  list.mockImplementation(async (q) =>
    [...firstPage, reverted].slice(0, q?.limit)
  )
  await user.click(
    within(earlierSummary.closest("article")!).getByRole("button", {
      name: messages.Todo.sessionUndoTurn,
    })
  )
  expect(await screen.findByText(messages.Todo.sessionReverted)).toBeVisible()
  expect(list).toHaveBeenLastCalledWith({ limit: 51 })
  expect(screen.getByText(earlier.summary)).toBeVisible()
  expect(screen.getAllByRole("article")).toHaveLength(51)
})

function turnHistory(count: number): TodoConversationTurnEventItem[] {
  return Array.from({ length: count }, (_, index) => {
    const id = String(count - index).padStart(4, "0")
    return {
      ...turn,
      id,
      turnKey: id,
      summary: `Turn ${id}`,
      goalId: null,
      goalTitle: null,
      ops: [],
      skippedLocked: [],
      revertedAt: "2026-11-30T13:00:00Z",
    }
  })
}

function historyPage(
  history: TodoConversationTurnEventItem[],
  query?: TodoTurnEventListQuery
) {
  if (query?.goalId) return []
  const { beforeCreatedAt, beforeId, limit = 50 } = query ?? {}
  const cursor = history.findIndex(
    (item) => item.createdAt === beforeCreatedAt && item.id === beforeId
  )
  if (beforeId && cursor < 0) throw new Error(`Unexpected cursor ${beforeId}`)
  return history.slice(cursor + 1, cursor + 1 + Math.min(limit, 200))
}

const triageRead = vi.mocked(todoListTurnEvents)
const moreHistory = () => screen.getByText(messages.Todo.sessionShowAllEvents)
const triageRows = () =>
  [...document.querySelectorAll("article > p")].map((row) => row.textContent)

async function openTriage(history: TodoConversationTurnEventItem[], pages = 1) {
  triageRead.mockImplementation(async (query) => historyPage(history, query))
  mount()
  await screen.findByDisplayValue("First task")
  fireEvent.click(screen.getByText(messages.Todo.triage))
  for (let page = 1; page < pages; page++) {
    await act(async () => fireEvent.click(moreHistory()))
  }
  triageRead.mockClear()
}

function receiveTurnChange(eventId: string) {
  subscribe.mock.calls[0][1]({
    conversationId: turn.conversationId,
    activeGoalId: first.id,
    eventId,
    reason: null,
  })
}

function deferredHistoryPage() {
  let resolve!: (items: TodoConversationTurnEventItem[]) => void
  let reject!: (error: Error) => void
  const promise = new Promise<TodoConversationTurnEventItem[]>((done, fail) => {
    resolve = done
    reject = fail
  })
  return { promise, resolve, reject }
}

it("merges new activity by id above 250 loaded turns and keeps the older cursor", async () => {
  const history = turnHistory(275)
  await openTriage(history, 5)
  expect(triageRows()).toHaveLength(250)

  const newTurn = {
    ...history[0],
    id: "0276",
    turnKey: "0276",
    summary: "New Triage activity",
    createdAt: "2026-11-30T12:00:00.000001Z",
    revertedAt: null,
  }
  history.unshift(newTurn)
  await act(async () => receiveTurnChange(newTurn.id))
  expect(triageRows()).toEqual(
    history.slice(0, 251).map(({ summary }) => summary)
  )
  expect(triageRead).toHaveBeenCalledExactlyOnceWith({ limit: 50 })

  await act(async () => receiveTurnChange(newTurn.id))
  expect(triageRows()).toHaveLength(251)
  await act(async () => fireEvent.click(moreHistory()))
  expect(triageRead).toHaveBeenLastCalledWith({
    beforeCreatedAt: turn.createdAt,
    beforeId: "0026",
    limit: 50,
  })
  expect(triageRows()).toEqual(history.map(({ summary }) => summary))
  expect(screen.queryByText(messages.Todo.sessionShowAllEvents)).toBeNull()

  history.unshift({
    ...newTurn,
    id: "0277",
    turnKey: "0277",
    summary: "Newest Triage activity",
  })
  await act(async () => receiveTurnChange("0277"))
  expect(triageRows()).toHaveLength(277)
  expect(screen.queryByText(messages.Todo.sessionShowAllEvents)).toBeNull()
})

it.each(["manual refresh", "reconnect", "older event notification"])(
  "refreshes the entire loaded window on %s in requests of at most 200",
  async (trigger) => {
    const history = turnHistory(265)
    await openTriage(history, 5)
    history[230] = { ...history[230], summary: "Updated deep in history" }
    await act(async () => {
      if (trigger === "manual refresh") announceTodoChanged()
      else if (trigger === "reconnect") onTransportReconnect.mock.calls[0][0]()
      else receiveTurnChange(history[230].id)
    })

    expect(triageRows()).toEqual(
      history.slice(0, 250).map(({ summary }) => summary)
    )
    expect(triageRead.mock.calls.some(([query]) => query?.beforeId)).toBe(true)
    expect(
      triageRead.mock.calls.every(([query]) => (query?.limit ?? 50) <= 200)
    ).toBe(true)
    expect(moreHistory()).toBeEnabled()
  }
)

it("refreshes an older notified turn when new activity arrives during its read", async () => {
  const history = turnHistory(125)
  await openTriage(history, 2)
  const slow = deferredHistoryPage()
  history[75] = { ...history[75], summary: "Updated older turn" }
  triageRead.mockReturnValueOnce(slow.promise)
  act(() => receiveTurnChange(history[75].id))

  const newest = {
    ...history[0],
    id: "0126",
    turnKey: "0126",
    summary: "Newest turn",
    revertedAt: null,
  }
  history.unshift(newest)
  await act(async () => receiveTurnChange(newest.id))
  expect(triageRows()).toEqual(
    history.slice(0, 101).map(({ summary }) => summary)
  )

  await act(async () => slow.resolve(history.slice(1, 51)))
  expect(triageRows()[0]).toBe(newest.summary)
  expect(triageRows()).toContain("Updated older turn")
})

it.each(["undo", "rebind"])(
  "refreshes a deep record after %s from its Triage card",
  async (action) => {
    const history = turnHistory(265)
    const original = {
      ...history[230],
      goalId: first.id,
      goalTitle: first.title,
      revertedAt: null,
    }
    history[230] = original
    await openTriage(history, 5)
    const article = screen.getByText(original.summary).closest("article")!
    const row = within(article)
    if (action === "undo") {
      history[230] = { ...original, revertedAt: "2026-11-30T13:00:00Z" }
      await act(async () =>
        fireEvent.click(row.getByText(messages.Todo.sessionUndoTurn))
      )
    } else {
      history[230] = { ...original, goalId: second.id, goalTitle: second.title }
      fireEvent.change(row.getByRole("combobox"), {
        target: { value: second.id },
      })
      await act(async () =>
        fireEvent.click(row.getByText(messages.Todo.sessionRebindGoal))
      )
    }

    expect(triageRows()).toHaveLength(250)
    if (action === "undo") {
      expect(todoUndoConversationTurnEvent).toHaveBeenCalledWith({
        eventId: original.id,
      })
      const updatedRow = screen.getByText(original.summary).closest("article")!
      expect(
        within(updatedRow).getByText(messages.Todo.sessionReverted)
      ).toBeVisible()
    } else {
      expect(todoRebindConversationTurnEvent).toHaveBeenCalledWith({
        eventId: original.id,
        targetGoalId: second.id,
      })
      expect(row.getByRole("button", { name: second.title })).toBeVisible()
    }
    expect(screen.getByText(history[249].summary)).toBeVisible()
  }
)

it.each(["refresh", "load more"])(
  "uses the refreshed cursor when %s starts first",
  async (firstRequest) => {
    const history = turnHistory(75)
    await openTriage(history)
    const refreshed = deferredHistoryPage()
    const older = deferredHistoryPage()
    let nextPageReads = 0
    triageRead.mockImplementation((query) => {
      if (!query?.beforeId) return refreshed.promise
      if (++nextPageReads === 1 && firstRequest === "load more")
        return older.promise
      return Promise.resolve(historyPage(history, query))
    })
    history[0] = { ...history[0], summary: "Refreshed first turn" }

    if (firstRequest === "load more") {
      fireEvent.click(moreHistory())
      act(() => announceTodoChanged())
      expect(moreHistory()).toBeDisabled()
      await act(async () => older.resolve(history.slice(50)))
    } else {
      act(() => announceTodoChanged())
      expect(moreHistory()).toBeEnabled()
      fireEvent.click(moreHistory())
      expect(nextPageReads).toBe(0)
    }

    expect(triageRows()).toHaveLength(50)
    await act(async () => refreshed.resolve(history.slice(0, 50)))
    expect(nextPageReads).toBe(firstRequest === "load more" ? 2 : 1)
    expect(triageRows()).toEqual(history.map(({ summary }) => summary))
    expect(screen.queryByText(messages.Todo.sessionShowAllEvents)).toBeNull()
  }
)

it("keeps the previous window when a later refresh page fails", async () => {
  const history = turnHistory(265)
  await openTriage(history, 5)
  const previous = triageRows()
  const failed = deferredHistoryPage()
  history[0] = { ...history[0], summary: "New snapshot head" }
  triageRead.mockImplementation((query) =>
    query?.beforeId
      ? failed.promise
      : Promise.resolve(historyPage(history, query))
  )
  await act(async () => announceTodoChanged())
  expect(triageRead.mock.calls.some(([query]) => query?.beforeId)).toBe(true)
  await act(async () => failed.reject(new Error("Page unavailable")))
  expect(triageRows()).toEqual(previous)
  expect(moreHistory()).toBeEnabled()
})

it("keeps the older cursor available for retry after a failed load more", async () => {
  const history = turnHistory(75)
  await openTriage(history)
  const failed = deferredHistoryPage()
  triageRead.mockReturnValueOnce(failed.promise)
  fireEvent.click(moreHistory())
  await act(async () => failed.reject(new Error("Page unavailable")))
  expect(triageRows()).toEqual(
    history.slice(0, 50).map(({ summary }) => summary)
  )
  expect(moreHistory()).toBeEnabled()

  await act(async () => fireEvent.click(moreHistory()))
  expect(triageRead.mock.calls[1]).toEqual(triageRead.mock.calls[0])
  expect(triageRows()).toHaveLength(75)
})
