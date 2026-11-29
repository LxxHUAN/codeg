import { describe, expect, it, vi } from "vitest"
import { isRegularTodoCandidate } from "./todo-eligibility"

import {
  announceTodoChanged,
  loadReviewedTurnEvents,
  loadTodoFocusIds,
  normalizeTodoPriority,
  saveReviewedTurnEvents,
  saveTodoFocusIds,
  TODO_CHANGED_EVENT,
  todoPriorityRank,
  turnEventReviewSignature,
} from "./todo-shared"

describe("TODO shared state", () => {
  it("normalizes legacy and current priorities and ranks unknown values as P2", () => {
    for (const [raw, rank] of [
      ["high", 0],
      ["medium", 1],
      ["low", 2],
      ["p0", 0],
      ["p1", 1],
      ["p2", 2],
      ["p3", 3],
      ["unknown", 2],
      [undefined, 2],
    ] as const) {
      expect(todoPriorityRank(raw)).toBe(rank)
      expect(normalizeTodoPriority(raw)).toBe(`p${rank}`)
    }
  })

  it("invalidates a review after rebinding or undo", () => {
    const ev = { goalId: "old", revertedAt: null }
    const signature = turnEventReviewSignature(ev)
    expect(turnEventReviewSignature({ ...ev })).toBe(signature)
    expect(turnEventReviewSignature({ ...ev, goalId: "new" })).not.toBe(
      signature
    )
    expect(
      turnEventReviewSignature({ ...ev, revertedAt: "2026-11-29" })
    ).not.toBe(signature)
  })

  it("publishes optional change details on the existing event", () => {
    const listener = vi.fn()
    window.addEventListener(TODO_CHANGED_EVENT, listener)
    try {
      const detail = { source: "list" }
      announceTodoChanged(detail)
      announceTodoChanged()
      expect(listener.mock.calls.map(([e]) => e.detail)).toEqual([detail, null])
    } finally {
      window.removeEventListener(TODO_CHANGED_EVENT, listener)
    }
  })

  it("round trips local state and tolerates corrupt or unavailable storage", () => {
    const values = new Map<string, string>()
    vi.stubGlobal("localStorage", {
      getItem: (k: string) => values.get(k),
      setItem: (k: string, v: string) => values.set(k, v),
    })
    try {
      saveTodoFocusIds(["a"])
      saveReviewedTurnEvents({ e: "sig" })
      expect(loadTodoFocusIds()).toEqual(["a"])
      expect(loadReviewedTurnEvents()).toEqual({ e: "sig" })
      values.set("codeg:todo:focus-ids", "{")
      values.set("codeg:todo:reviewed-events", "[1]")
      expect(loadTodoFocusIds()).toEqual([])
      expect(loadReviewedTurnEvents()).toEqual({})
      vi.stubGlobal("localStorage", undefined)
      saveTodoFocusIds([])
      saveReviewedTurnEvents({})
      expect(loadTodoFocusIds()).toEqual([])
      expect(loadReviewedTurnEvents()).toEqual({})
    } finally {
      vi.unstubAllGlobals()
    }
  })
})

describe("isRegularTodoCandidate", () => {
  it.each(["ask", "check", "loop", "delegate"])(
    "excludes %s conversations",
    (kind) => {
      expect(isRegularTodoCandidate(1, { kind })).toBe(false)
    }
  )

  it("excludes personal agent conversations", () => {
    expect(
      isRegularTodoCandidate(1, { kind: "regular", source: "personal_agent" })
    ).toBe(false)
  })

  it("excludes child conversations", () => {
    expect(isRegularTodoCandidate(1, { kind: "regular", parent_id: 2 })).toBe(
      false
    )
  })

  it.each(["regular", "chat"])("allows %s conversations", (kind) => {
    expect(isRegularTodoCandidate(1, { kind })).toBe(true)
  })

  it("allows ordinary drafts and excludes special drafts", () => {
    expect(isRegularTodoCandidate(null, null)).toBe(true)
    expect(isRegularTodoCandidate(null, null, true)).toBe(false)
  })
})
