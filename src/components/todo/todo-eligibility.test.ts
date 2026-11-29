import { describe, expect, it } from "vitest"
import { isRegularTodoCandidate } from "./todo-eligibility"

describe("regular TODO pre-send eligibility", () => {
  it("enables ordinary drafts on both surfaces", () => {
    expect(isRegularTodoCandidate(null, null)).toBe(true)
  })

  it("excludes special drafts and known internal conversations", () => {
    expect(isRegularTodoCandidate(null, null, true)).toBe(false)
    expect(isRegularTodoCandidate(1, { kind: "ask" })).toBe(false)
    expect(isRegularTodoCandidate(1, { kind: "regular", parent_id: 2 })).toBe(
      false
    )
    expect(
      isRegularTodoCandidate(1, { kind: "chat", source: "personal_agent" })
    ).toBe(false)
  })

  it("allows unlisted existing rows to be gated by backend context", () => {
    expect(isRegularTodoCandidate(1, null)).toBe(true)
  })
})
