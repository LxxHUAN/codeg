import { describe, expect, it } from "vitest"
import {
  buildGoalExportFilename,
  collectSubgoalSubtree,
  computeSubgoalBlockKeys,
  countSubgoalBlocksProgress,
  countSubgoalProgress,
  getDescendantStats,
  insertChildSubgoal,
  parseSubgoalsMd,
  serializeSubgoalsMd,
  resolveTodoSubgoalBlocks,
} from "./todo-markdown"

const md = `### Phase
- [ ] Parent
  > First line
  > Second line
  - [x] Child
    - [ ] Grandchild

Plain note`

describe("TODO Markdown", () => {
  it("maps saved subgoal ordinals to checklist rows and refuses incomplete identity data", () => {
    const blocks = parseSubgoalsMd(
      "### Roadmap\n- [ ] Review\n\n  - [x] Review\nA note"
    )
    const identities = [
      { id: "parent", ordinal: 0 },
      { id: "child", ordinal: 1 },
    ]
    expect([...resolveTodoSubgoalBlocks(blocks, identities)]).toEqual([
      [1, "parent"],
      [3, "child"],
    ])
    expect(resolveTodoSubgoalBlocks(blocks, identities.slice(1)).size).toBe(0)
  })

  it("round trips headings, five levels, descriptions and plain lines", () => {
    const source = `${md}\n        - [ ] Deep\n`
    expect(serializeSubgoalsMd(parseSubgoalsMd(source))).toBe(source)
    const tasks = parseSubgoalsMd(source).filter((b) => b.kind === "task")
    expect(tasks.map((b) => b.level)).toEqual([0, 1, 2, 4])
    expect(tasks[0].description).toBe("First line\nSecond line")
  })

  it("counts descendants and inserts a child after the last descendant", () => {
    const blocks = parseSubgoalsMd(md)
    const parent = blocks.findIndex((b) => b.kind === "task")
    expect(getDescendantStats(blocks, parent)).toEqual({ total: 2, done: 1 })
    const inserted = insertChildSubgoal(blocks, parent, "New child")
    expect(serializeSubgoalsMd(inserted)).toContain(
      "    - [ ] Grandchild\n  - [ ] New child\n"
    )
    expect(countSubgoalProgress(serializeSubgoalsMd(inserted))).toEqual({
      done: 1,
      total: 4,
      pct: 25,
    })
  })

  it("counts parsed tasks and preserves a later task path when splitting an earlier sibling", () => {
    const blocks = parseSubgoalsMd(
      "### Group\n- [ ] First\n- [x] Later\n  > Note\n- [ ] Later"
    )
    const keys = computeSubgoalBlockKeys(blocks)
    expect(new Set(keys).size).toBe(keys.length)
    const split = insertChildSubgoal(blocks, 1, "Later")
    expect(computeSubgoalBlockKeys(split).slice(3)).toEqual(keys.slice(2))
    expect(countSubgoalBlocksProgress(split)).toEqual({
      done: 1,
      total: 4,
      pct: 25,
    })
    expect(countSubgoalBlocksProgress([])).toEqual({
      done: 0,
      total: 0,
      pct: 0,
    })
  })

  it("collects a subtree with descriptions", () => {
    const blocks = parseSubgoalsMd(md)
    const parent = blocks.findIndex((b) => b.kind === "task")
    expect(
      collectSubgoalSubtree(blocks, parent).filter((b) => b.kind === "task")
    ).toHaveLength(3)
    const [top] = collectSubgoalSubtree(blocks, parent)
    expect(top).toMatchObject({
      kind: "task",
      description: expect.stringContaining("Second line"),
    })
  })

  it("creates a safe Markdown filename", () => {
    expect(buildGoalExportFilename("  A/B: C?  ")).toBe("A-B-C.md")
  })
})
