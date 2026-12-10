import { act, fireEvent, render, screen, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"
import messages from "@/i18n/messages/zh-CN.json"
import type { TodoSubgoalIdentity } from "@/lib/types"
import { TodoSubgoalsSection } from "./todo-subgoals-section"

const md = "- [ ] Parent\n  > Details\n  - [x] Existing child\n  - [ ] "

function setup(value = md, identities?: TodoSubgoalIdentity[]) {
  const onSave = vi.fn()
  const onDirtyChange = vi.fn()
  const user = userEvent.setup()
  const view = render(
    <NextIntlClientProvider locale="zh-CN" messages={messages}>
      <TodoSubgoalsSection
        goalId="goal"
        md={value}
        identities={identities}
        onDirtyChange={onDirtyChange}
        onSave={onSave}
        onDispatch={vi.fn()}
      />
    </NextIntlClientProvider>
  )
  return { user, onSave, onDirtyChange, ...view }
}

describe("TodoSubgoalsSection", () => {
  beforeEach(() => sessionStorage.clear())

  it("passes the existing subgoal ID when the visual title changes", () => {
    vi.useFakeTimers()
    try {
      const identities = [{ id: "original-id", ordinal: 0 }]
      const { onSave } = setup("- [ ] Original", identities)
      const input = screen.getByRole("textbox", { name: "Subgoal 1" })
      act(() => {
        input.focus()
      })
      fireEvent.change(input, { target: { value: "Renamed" } })
      act(() => {
        vi.advanceTimersByTime(650)
      })
      expect(onSave).toHaveBeenCalledWith("- [ ] Renamed", identities)
    } finally {
      vi.useRealTimers()
    }
  })

  it("keeps the same focused title input after autosave", () => {
    vi.useFakeTimers()
    try {
      const { onSave } = setup()
      const input = screen.getByRole("textbox", {
        name: "Subgoal 1",
      }) as HTMLInputElement
      act(() => {
        input.focus()
      })
      expect(document.activeElement).toBe(input)
      fireEvent.change(input, { target: { value: "Parent edited" } })
      act(() => {
        vi.advanceTimersByTime(650)
      })
      expect(onSave).toHaveBeenCalled()
      expect(document.activeElement).toBe(input)
      expect(screen.getByDisplayValue("Details")).toBeVisible()
      expect(screen.getByRole("textbox", { name: "Subgoal 1" })).toBe(input)
    } finally {
      vi.useRealTimers()
    }
  })

  it("keeps descriptions collapsed by default and open after clicking the title", async () => {
    const { user } = setup()
    expect(screen.queryByText("Details")).not.toBeInTheDocument()
    await user.click(screen.getByRole("textbox", { name: "Subgoal 1" }))
    expect(screen.getByDisplayValue("Details")).toBeVisible()
    await user.click(screen.getAllByRole("button", { name: "收起" })[1])
    expect(screen.queryByDisplayValue("Details")).not.toBeInTheDocument()
  })

  it("inserts a child after this parent's descendants and updates its badge", async () => {
    const { user, onSave } = setup()
    const parent = screen.getByRole("textbox", {
      name: "Subgoal 1",
    }).parentElement!
    expect(within(parent).getByText("1/2")).toBeInTheDocument()
    await user.click(within(parent).getByRole("button", { name: /拆分/ }))
    expect(within(parent).getByText("1/3")).toBeInTheDocument()
    expect(onSave).toHaveBeenCalledWith(
      "- [ ] Parent\n  > Details\n  - [x] Existing child\n  - [ ] \n  - [ ] "
    )
    expect(screen.getByRole("textbox", { name: "Subgoal 4" })).toHaveFocus()
  })

  it("keeps a later description mounted and expanded when splitting the first row", async () => {
    const { user } = setup("- [ ] First\n- [ ] Later\n  > Later details")
    await user.click(screen.getByDisplayValue("Later"))
    const details = screen.getByDisplayValue("Later details")
    await user.click(screen.getAllByRole("button", { name: /拆分/ })[0])
    expect(screen.getByDisplayValue("Later details")).toBe(details)
    expect(screen.getByRole("textbox", { name: "Subgoal 3" })).toHaveValue(
      "Later"
    )
  })

  it("guards dirty source across blur and mode changes until explicit restore or successful apply", async () => {
    const { user, onSave, onDirtyChange } = setup()
    const modes = messages.Todo
    const button = (name: string) => screen.getByRole("button", { name })
    await user.click(button(modes.markdown))
    const source = screen.getByRole("textbox", { name: "Markdown source" })
    fireEvent.change(source, { target: { value: "draft" } })
    await user.click(button(modes.split))
    expect(button(modes.visual)).toBeDisabled()
    expect(screen.getByRole("status")).toHaveTextContent("未保存")
    expect(onDirtyChange).toHaveBeenLastCalledWith(true)
    expect(onSave).not.toHaveBeenCalled()
    await user.click(button("还原"))
    expect(source).toHaveValue(md)
    expect(onDirtyChange).toHaveBeenLastCalledWith(false)
    fireEvent.change(source, { target: { value: "- [x] Applied" } })
    onSave.mockResolvedValueOnce(false)
    await user.click(button("应用"))
    expect(button(modes.visual)).toBeDisabled()
    expect(source).toHaveValue("- [x] Applied")
    await user.click(button("应用"))
    expect(onSave).toHaveBeenLastCalledWith("- [x] Applied")
    expect(onDirtyChange).toHaveBeenLastCalledWith(false)
    await user.click(button(modes.visual))
    expect(
      screen.getByRole("checkbox", { name: "Complete Applied" })
    ).toBeChecked()
  })

  it("restores a raw draft after route unmount until it is applied or discarded", async () => {
    const first = setup()
    await first.user.click(
      screen.getByRole("button", { name: messages.Todo.markdown })
    )
    const source = () =>
      screen.getByRole("textbox", { name: "Markdown source" })
    fireEvent.change(source(), { target: { value: "" } })
    first.unmount()
    const second = setup()
    expect(source()).toHaveValue("")
    expect(screen.getByRole("status")).toHaveTextContent(
      messages.AcpAgentSettings.multiAgent.unsavedChanges
    )
    await second.user.click(
      screen.getByRole("button", {
        name: messages.Folder.fileWorkspace.restore,
      })
    )
    expect(sessionStorage.getItem("codeg:todo:raw-draft:goal")).toBeNull()
    let saved!: () => void
    second.onSave.mockReturnValueOnce(
      new Promise<void>((resolve) => {
        saved = resolve
      })
    )
    fireEvent.change(source(), { target: { value: "new draft" } })
    await second.user.click(
      screen.getByRole("button", {
        name: messages.AppearanceSettings.customStyle.apply,
      })
    )
    expect(second.onSave).toHaveBeenCalledWith("new draft")
    second.unmount()
    await act(async () => saved())
    expect(sessionStorage.getItem("codeg:todo:raw-draft:goal")).toBeNull()
  })

  it("coalesces rapid edits and keeps the mounted inputs through intermediate echoes", async () => {
    const user = userEvent.setup()
    let resolve!: () => void
    const onSave = vi.fn<(markdown: string) => Promise<void>>(
      () =>
        new Promise<void>((done) => {
          resolve = done
        })
    )
    const section = (value: string) => (
      <NextIntlClientProvider locale="zh-CN" messages={messages}>
        <TodoSubgoalsSection
          goalId="queue"
          md={value}
          onSave={onSave}
          onDispatch={vi.fn()}
        />
      </NextIntlClientProvider>
    )
    const view = render(section("- [ ] A\n- [ ] B\n- [ ] C"))
    const title = screen.getByDisplayValue("B")
    for (const name of ["Complete A", "Complete B", "Complete C"])
      await user.click(screen.getByRole("checkbox", { name }))
    expect(onSave).toHaveBeenCalledTimes(1)
    view.rerender(section(onSave.mock.calls[0][0]))
    expect(screen.getByRole("checkbox", { name: "Complete C" })).toBeChecked()
    expect(screen.getByDisplayValue("B")).toBe(title)
    await act(async () => resolve())
    expect(onSave.mock.calls.map(([value]) => value)).toEqual([
      "- [x] A\n- [ ] B\n- [ ] C",
      "- [x] A\n- [x] B\n- [x] C",
    ])
    await act(async () => resolve())
  })

  it("shows subgoals changed by another panel", () => {
    const onSave = vi.fn()
    const renderSection = (value: string) => (
      <NextIntlClientProvider locale="zh-CN" messages={messages}>
        <TodoSubgoalsSection
          goalId="goal"
          md={value}
          onSave={onSave}
          onDispatch={vi.fn()}
        />
      </NextIntlClientProvider>
    )
    const view = render(renderSection(md))
    view.rerender(renderSection("- [ ] Updated externally"))
    expect(screen.getByRole("textbox", { name: "Subgoal 1" })).toHaveValue(
      "Updated externally"
    )
    expect(onSave).not.toHaveBeenCalled()
  })
})
