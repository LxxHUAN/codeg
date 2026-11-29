import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"
import messages from "@/i18n/messages/en.json"
import type { TodoConversationContext } from "@/lib/types"
import {
  ConversationTodoBar,
  ConversationTodoToggle,
} from "./conversation-todo-bar"

vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ setRoute: vi.fn() }),
}))
vi.mock("@/lib/api", () => ({
  todoListGoals: async () => [{ id: "other", title: "Other goal" }],
}))

const context: TodoConversationContext = {
  conversationId: 1,
  eligible: true,
  trackingEnabled: true,
  activeGoalId: "goal",
  linkedGoals: [
    {
      id: "goal",
      title: "Build feature",
      descriptionMd: "",
      subgoalsMd: "- [x] One\n- [ ] Two",
      status: "active",
      folderId: null,
      origin: "agent",
      lockedFields: [],
      rev: 1,
      linkedConversationIds: [1],
    },
  ],
  recentEvents: [
    {
      id: "event",
      conversationId: 1,
      turnKey: "turn",
      goalId: "goal",
      goalTitle: "Build feature",
      relation: "progress",
      source: "agent",
      summary: "Updated one item",
      ops: [
        {
          op: "update",
          goalId: "goal",
          goalTitle: "Build feature",
          detail: "Completed one",
        },
      ],
      skippedLocked: ["title"],
      revertedAt: null,
      createdAt: "2026-11-28T00:00:00Z",
    },
  ],
}

function withIntl(node: React.ReactNode) {
  return render(
    <NextIntlClientProvider locale="en" messages={messages}>
      {node}
    </NextIntlClientProvider>
  )
}

describe("conversation TODO controls", () => {
  it("keeps goal linking reachable in an empty eligible conversation with tracking off", async () => {
    const onLinkGoal = vi.fn()
    withIntl(
      <ConversationTodoBar
        context={{
          ...context,
          trackingEnabled: false,
          activeGoalId: null,
          linkedGoals: [],
          recentEvents: [],
        }}
        onSetActiveGoal={vi.fn()}
        onLinkGoal={onLinkGoal}
        onUnlinkGoal={vi.fn()}
        onUndoEvent={vi.fn()}
        onRebindEvent={vi.fn()}
      />
    )
    expect(screen.getByText("No linked goal")).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: "Manage goals" }))
    const select = await screen.findByRole("combobox", {
      name: "Link existing goal",
    })
    await screen.findByRole("option", { name: "Other goal" })
    fireEvent.change(select, { target: { value: "other" } })
    expect(onLinkGoal).toHaveBeenCalledWith("other")
  })

  it.each(["fallback", "agent_auto"])(
    "labels %s as Agent and localizes fallback relation",
    (origin) => {
      withIntl(
        <ConversationTodoBar
          context={{
            ...context,
            linkedGoals: [{ ...context.linkedGoals[0], origin }],
            recentEvents: [
              { ...context.recentEvents[0], relation: "fallback_create" },
            ],
          }}
          onSetActiveGoal={vi.fn()}
          onLinkGoal={vi.fn()}
          onUnlinkGoal={vi.fn()}
          onUndoEvent={vi.fn()}
          onRebindEvent={vi.fn()}
        />
      )
      expect(screen.getByText("Agent")).toBeTruthy()
      fireEvent.click(screen.getByRole("button", { name: "Recent sync (1)" }))
      expect(screen.getByText("Auto created goal")).toBeTruthy()
      expect(screen.queryByText("fallback_create")).toBeNull()
    }
  )

  it("toggles tracking before send", () => {
    const onToggle = vi.fn()
    withIntl(<ConversationTodoToggle enabled onToggle={onToggle} />)
    const button = screen.getByRole("button", { name: "Track goal" })
    expect(button.getAttribute("aria-pressed")).toBe("true")
    expect(button.classList.contains("shrink-0")).toBe(true)
    expect(button.classList.contains("whitespace-nowrap")).toBe(true)
    fireEvent.click(button)
    expect(onToggle).toHaveBeenCalledWith(false)
  })

  it("shows goal, locked fields, undo, and rebind", async () => {
    const onUndoEvent = vi.fn()
    const onRebindEvent = vi.fn()
    withIntl(
      <ConversationTodoBar
        context={context}
        onSetActiveGoal={vi.fn()}
        onLinkGoal={vi.fn()}
        onUnlinkGoal={vi.fn()}
        onUndoEvent={onUndoEvent}
        onRebindEvent={onRebindEvent}
      />
    )
    expect(screen.getByText("Build feature")).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: "Recent sync (1)" }))
    expect(screen.getByText("Protected fields skipped: title")).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: "Undo this turn" }))
    expect(onUndoEvent).toHaveBeenCalledWith("event")
    const select = await screen.findByRole("combobox", {
      name: "Rebind to goal",
    })
    fireEvent.change(select, { target: { value: "other" } })
    expect(onRebindEvent).toHaveBeenCalledWith("event", "other")
  })

  it("shows no active goal when an inactive link exists", () => {
    withIntl(
      <ConversationTodoBar
        context={{ ...context, activeGoalId: null }}
        onSetActiveGoal={vi.fn()}
        onLinkGoal={vi.fn()}
        onUnlinkGoal={vi.fn()}
        onUndoEvent={vi.fn()}
        onRebindEvent={vi.fn()}
      />
    )
    expect(screen.getByText("No active goal")).toBeTruthy()
    expect(screen.queryByText("0 / 2")).toBeNull()
  })

  it("expands recent events beyond five", () => {
    const recentEvents = Array.from({ length: 7 }, (_, index) => ({
      ...context.recentEvents[0],
      id: `event-${index}`,
      summary: `Event ${index}`,
    }))
    withIntl(
      <ConversationTodoBar
        context={{ ...context, recentEvents }}
        onSetActiveGoal={vi.fn()}
        onLinkGoal={vi.fn()}
        onUnlinkGoal={vi.fn()}
        onUndoEvent={vi.fn()}
        onRebindEvent={vi.fn()}
      />
    )
    fireEvent.click(screen.getByRole("button", { name: "Recent sync (7)" }))
    expect(screen.queryByText("Event 6")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "Show all events" }))
    expect(screen.getByText("Event 6")).toBeTruthy()
  })
})
