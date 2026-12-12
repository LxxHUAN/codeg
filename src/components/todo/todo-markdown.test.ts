import { describe, expect, it } from "vitest"
import type { TodoGoalDetail } from "@/lib/types"
import {
  buildDispatchPrompt,
  buildGoalExportFilename,
  collectSubgoalSubtree,
  computeSubgoalBlockKeys,
  countSubgoalBlocksProgress,
  countSubgoalProgress,
  getDescendantStats,
  insertChildSubgoal,
  parseSubgoalsMd,
  serializeSubgoalsMd,
  stripTodoPromptComments,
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
  it("retains line boundaries while removing hidden dispatch comments", () => {
    expect(
      stripTodoPromptComments(
        "A<!-- secret\r\nmetadata -->B<!-- unfinished\nsecret"
      )
    ).toBe("A\r\nB\n")
    const goal = {
      title: "Release <!-- internal -->",
      descriptionMd: "Review\n<!-- metadata -->",
      subgoalsMd: "<!-- internal\n- [ ] Hidden item\n-->\n- [ ] Visible item",
      attachments: [],
    }
    const dispatch = buildDispatchPrompt(goal, { scope: "all" })
    expect(dispatch).toContain("Visible item")
    expect(dispatch).not.toMatch(/internal|metadata|Hidden item/)
    const subtree = buildDispatchPrompt(goal, {
      scope: "subtree",
      subgoalIndex: 1,
    })
    expect(subtree).not.toMatch(/Hidden item|Visible item/)
    const visible = buildDispatchPrompt(goal, {
      scope: "subtree",
      subgoalIndex: 3,
    })
    expect(visible).toContain("Visible item")
    expect(visible).not.toContain("Hidden item")
  })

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

  it("collects a subtree with descriptions and assembles dispatch context", () => {
    const goal = {
      title: "Ship panel",
      descriptionMd: "Why it matters",
      subgoalsMd: md,
      attachments: [
        {
          id: "a",
          displayName: "Spec",
          originalPath: "C:/spec.md",
          storedPath: null,
          storageMode: "ref",
          includeInDispatch: true,
        },
      ],
    } as TodoGoalDetail
    const blocks = parseSubgoalsMd(md)
    const parent = blocks.findIndex((b) => b.kind === "task")
    expect(
      collectSubgoalSubtree(blocks, parent).filter((b) => b.kind === "task")
    ).toHaveLength(3)
    const prompt = buildDispatchPrompt(goal, {
      scope: "subtree",
      subgoalIndex: parent,
      attachmentIds: ["a"],
    })
    expect(prompt).toContain("Why it matters")
    expect(prompt).toContain("Second line")
    expect(prompt).toContain("Grandchild")
    expect(prompt).toContain("C:/spec.md")
    expect(prompt).not.toContain("Plain note")
  })

  it("creates a safe Markdown filename", () => {
    expect(buildGoalExportFilename("  A/B: C?  ")).toBe("A-B-C.md")
  })
})
