import { describe, expect, it } from "vitest"
import { isRegularTodoCandidate } from "./todo-eligibility"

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
