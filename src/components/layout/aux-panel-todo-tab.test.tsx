import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import { WorkbenchRouteProvider } from "@/contexts/workbench-route-context"
import messages from "@/i18n/messages/zh-CN.json"
import { todoGetGoal, todoListGoals, todoUpdateGoal } from "@/lib/api"
import type { TodoGoalDetail } from "@/lib/types"
import { AuxPanelTodoTab } from "./aux-panel-todo-tab"

vi.mock("@/lib/api", () => ({
  todoGetGoal: vi.fn(),
  todoListGoals: vi.fn(),
  todoUpdateGoal: vi.fn(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: async () => () => {},
  onTransportReconnect: () => null,
}))

const goal = {
  id: "goal",
  title: "First",
  status: "active",
  priority: "p2",
  pinned: false,
  subgoalsMd: "- [ ] Plan",
  rev: 3,
  writeVersion: 7,
} as TodoGoalDetail
const conflict = { code: "todo_version_conflict", message: "stale goal" }
const list = vi.mocked(todoListGoals)
const read = vi.mocked(todoGetGoal)
const update = vi.mocked(todoUpdateGoal)

beforeEach(() => {
  vi.resetAllMocks()
  list.mockResolvedValue([goal])
})

function mount() {
  return render(
    <NextIntlClientProvider locale="zh-CN" messages={messages}>
      <WorkbenchRouteProvider>
        <AuxPanelTodoTab />
      </WorkbenchRouteProvider>
    </NextIntlClientProvider>
  )
}

function append(text: string) {
  fireEvent.change(
    screen.getByRole("textbox", { name: messages.Todo.addSubgoal }),
    {
      target: { value: text },
    }
  )
  fireEvent.click(screen.getByRole("button", { name: messages.Todo.add }))
}

it("queues rapid check, uncheck and append on successive confirmed versions", async () => {
  let release!: (value: TodoGoalDetail) => void
  update
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          release = resolve
        })
    )
    .mockResolvedValueOnce({ ...goal, writeVersion: 9 })
    .mockResolvedValueOnce({
      ...goal,
      writeVersion: 10,
      subgoalsMd: "- [ ] Plan\n- [ ] Finish",
    })
  mount()
  const checkbox = await screen.findByRole("checkbox", { name: "Plan" })
  fireEvent.click(checkbox)
  expect(checkbox).toBeChecked()
  fireEvent.click(checkbox)
  expect(checkbox).not.toBeChecked()
  append("Finish")
  await waitFor(() => expect(update).toHaveBeenCalledTimes(1))
  await act(async () =>
    release({ ...goal, writeVersion: 8, subgoalsMd: "- [x] Plan" })
  )
  await waitFor(() => expect(update).toHaveBeenCalledTimes(3))
  expect(update.mock.calls).toEqual([
    ["goal", { expectedVersion: 7, subgoalsMd: "- [x] Plan" }],
    ["goal", { expectedVersion: 8, subgoalsMd: "- [ ] Plan" }],
    ["goal", { expectedVersion: 9, subgoalsMd: "- [ ] Plan\n- [ ] Finish" }],
  ])
  expect(screen.getAllByRole("checkbox", { name: "Finish" })).toHaveLength(1)
})

it.each(["toggle", "append"])(
  "rereads and replays a stale %s exactly once on the new checklist",
  async (kind) => {
    const latest = {
      ...goal,
      writeVersion: 8,
      subgoalsMd: "- [ ] Remote\n- [ ] Plan",
    }
    const subgoalsMd =
      kind === "toggle"
        ? "- [ ] Remote\n- [x] Plan"
        : latest.subgoalsMd + "\n- [ ] Finish"
    read.mockResolvedValue(latest)
    update
      .mockRejectedValueOnce(conflict)
      .mockResolvedValueOnce({ ...latest, writeVersion: 9, subgoalsMd })
    mount()
    const checkbox = await screen.findByRole("checkbox", { name: "Plan" })
    if (kind === "toggle") fireEvent.click(checkbox)
    else append("Finish")
    await waitFor(() => expect(update).toHaveBeenCalledTimes(2))
    expect(read).toHaveBeenCalledExactlyOnceWith(goal.id)
    expect(update).toHaveBeenLastCalledWith(goal.id, {
      expectedVersion: 8,
      subgoalsMd,
    })
    expect(screen.getByRole("checkbox", { name: "Remote" })).toBeVisible()
  }
)

it("leaves an ambiguous toggle in the draft without replaying it", async () => {
  list.mockResolvedValue([{ ...goal, subgoalsMd: "- [ ] Plan\n- [ ] Plan" }])
  update.mockRejectedValue(conflict)
  mount()
  fireEvent.click((await screen.findAllByRole("checkbox", { name: "Plan" }))[1])
  expect(await screen.findByRole("status")).toHaveTextContent("☑ Plan")
  expect(update).toHaveBeenCalledTimes(1)
  expect(read).not.toHaveBeenCalled()
})

it("restores append text when the single replay still conflicts", async () => {
  read.mockResolvedValue({ ...goal, writeVersion: 8 })
  update.mockRejectedValue(conflict)
  mount()
  await screen.findByRole("checkbox", { name: "Plan" })
  append("Keep draft")
  expect(await screen.findByRole("status")).toHaveTextContent("Keep draft")
  expect(
    screen.getByRole("textbox", { name: messages.Todo.addSubgoal })
  ).toHaveValue("Keep draft")
  expect(update).toHaveBeenCalledTimes(2)
  expect(read).toHaveBeenCalledTimes(1)
})
