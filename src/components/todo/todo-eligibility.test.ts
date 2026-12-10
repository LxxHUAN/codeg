import { describe, expect, it } from "vitest"
import { isTodoDraftEligible } from "./todo-eligibility"

describe("regular TODO pre-send eligibility", () => {
  it("enables ordinary drafts on both surfaces", () => {
    expect(isTodoDraftEligible()).toBe(true)
  })

  it("excludes special drafts", () => {
    expect(isTodoDraftEligible(true)).toBe(false)
  })
})
