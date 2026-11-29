import { act, fireEvent, render, screen, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"
import messages from "@/i18n/messages/zh-CN.json"
import { TodoSubgoalsSection } from "./todo-subgoals-section"

const md = "- [ ] Parent\n  > Details\n  - [x] Existing child\n  - [ ] "

function setup() {
  const onSave = vi.fn()
  const user = userEvent.setup()
  render(
    <NextIntlClientProvider locale="zh-CN" messages={messages}>
      <TodoSubgoalsSection
        goalId="goal"
        md={md}
        onSave={onSave}
        onDispatch={vi.fn()}
      />
    </NextIntlClientProvider>
  )
  return { user, onSave }
}

describe("TodoSubgoalsSection", () => {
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
