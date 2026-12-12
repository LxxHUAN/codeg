import type { TodoGoalDetail, TodoSubgoalIdentity } from "@/lib/types"

export type SubgoalBlock =
  | {
      kind: "task"
      level: number
      text: string
      checked: boolean
      description: string
    }
  | { kind: "heading" | "plain" | "blank"; raw: string }

export function parseSubgoalsMd(
  md: string,
  sourceLines?: number[]
): SubgoalBlock[] {
  if (!md) return []
  const lines = md.replace(/\r\n/g, "\n").split("\n")
  const blocks: SubgoalBlock[] = []
  for (let i = 0; i < lines.length; i++) {
    sourceLines?.push(i)
    const line = lines[i]
    const task = /^( {0,8})- \[([ xX])\] (.*)$/.exec(line)
    if (task && task[1].length % 2 === 0) {
      const level = task[1].length / 2
      const descriptions: string[] = []
      while (i + 1 < lines.length) {
        const desc = /^( *)> ?(.*)$/.exec(lines[i + 1])
        if (!desc || desc[1].length !== (level + 1) * 2) break
        descriptions.push(desc[2])
        i++
      }
      blocks.push({
        kind: "task",
        level,
        text: task[3],
        checked: task[2].toLowerCase() === "x",
        description: descriptions.join("\n"),
      })
    } else if (/^### /.test(line)) blocks.push({ kind: "heading", raw: line })
    else blocks.push({ kind: line === "" ? "blank" : "plain", raw: line })
  }
  return blocks
}

export function serializeSubgoalsMd(blocks: SubgoalBlock[]): string {
  return blocks
    .map((block) => {
      if (block.kind !== "task") return block.raw
      const level = Math.max(0, Math.min(4, block.level))
      const line = `${"  ".repeat(level)}- [${block.checked ? "x" : " "}] ${block.text}`
      return block.description
        ? `${line}\n${block.description
            .split("\n")
            .map((d) => `${"  ".repeat(level + 1)}> ${d}`)
            .join("\n")}`
        : line
    })
    .join("\n")
}

export function resolveTodoSubgoalBlocks(
  blocks: SubgoalBlock[],
  identities: TodoSubgoalIdentity[]
): Map<number, string> {
  const tasks = blocks.flatMap((block, index) =>
    block.kind === "task" ? [index] : []
  )
  const byBlock = new Map<number, string>()
  if (tasks.length !== identities.length) return byBlock
  for (const { ordinal, id } of identities) {
    const index = tasks[ordinal]
    if (index == null || byBlock.has(index)) return new Map()
    byBlock.set(index, id)
  }
  return byBlock
}

export function countSubgoalProgress(md: string) {
  return countSubgoalBlocksProgress(parseSubgoalsMd(md))
}

export function countSubgoalBlocksProgress(blocks: SubgoalBlock[]) {
  const tasks = blocks.filter((b) => b.kind === "task")
  const done = tasks.filter((b) => b.checked).length
  return {
    done,
    total: tasks.length,
    pct: tasks.length ? Math.round((done * 100) / tasks.length) : 0,
  }
}

export function computeSubgoalBlockKeys(blocks: SubgoalBlock[]): string[] {
  const counts = new Map<string, number>()
  const parents: string[] = []
  let heading = ""
  return blocks.map((block) => {
    if (block.kind === "task")
      parents.length = Math.min(parents.length, block.level)
    else if (block.kind !== "blank") parents.length = 0
    const parent =
      block.kind === "task" ? (parents[parents.length - 1] ?? heading) : ""
    const name = block.kind === "task" ? block.text : block.raw
    const path =
      parent +
      "/" +
      JSON.stringify([
        block.kind,
        block.kind === "task" ? block.level : 0,
        name,
      ])
    const occurrence = counts.get(path) ?? 0
    counts.set(path, occurrence + 1)
    const key = path + ":" + occurrence
    if (block.kind === "task") parents[block.level] = key
    if (block.kind === "heading") heading = key
    return key
  })
}

function subtreeEnd(blocks: SubgoalBlock[], idx: number): number {
  const parent = blocks[idx]
  if (!parent || parent.kind !== "task") return idx
  let end = idx + 1
  while (end < blocks.length) {
    const block = blocks[end]
    if (
      block.kind === "heading" ||
      block.kind === "plain" ||
      (block.kind === "task" && block.level <= parent.level)
    )
      break
    end++
  }
  return end
}

export function getDescendantStats(blocks: SubgoalBlock[], idx: number) {
  const descendants = blocks
    .slice(idx + 1, subtreeEnd(blocks, idx))
    .filter((b) => b.kind === "task")
  return {
    total: descendants.length,
    done: descendants.filter((b) => b.checked).length,
  }
}

export function insertChildSubgoal(
  blocks: SubgoalBlock[],
  parentIdx: number,
  text: string
): SubgoalBlock[] {
  const parent = blocks[parentIdx]
  if (!parent || parent.kind !== "task") return blocks
  const end = subtreeEnd(blocks, parentIdx)
  let at = end
  while (at > parentIdx + 1 && blocks[at - 1].kind === "blank") at--
  const next = blocks.slice()
  next.splice(at, 0, {
    kind: "task",
    level: Math.min(parent.level + 1, 4),
    text,
    checked: false,
    description: "",
  })
  return next
}

export function collectSubgoalSubtree(
  blocks: SubgoalBlock[],
  idx: number
): SubgoalBlock[] {
  const end = subtreeEnd(blocks, idx)
  return blocks
    .slice(idx, end)
    .filter((b, i, all) => b.kind !== "blank" || i < all.length - 1)
}

export interface DispatchPromptOptions {
  scope: "incomplete" | "all" | "subtree"
  subgoalIndex?: number
  attachmentIds?: string[]
}

export function stripTodoPromptComments(text: string): string {
  return text.replace(/<!--[\s\S]*?(?:-->|$)/g, (comment) =>
    (comment.match(/\r?\n/g) ?? []).join("")
  )
}

export function collectLegacyDispatchSubtree(markdown: string, index: number) {
  const clean = stripTodoPromptComments(markdown)
  const visibleLines: number[] = []
  const blocks = parseSubgoalsMd(clean, visibleLines)
  if (clean === markdown) return collectSubgoalSubtree(blocks, index)
  const originalLines: number[] = []
  const original = parseSubgoalsMd(markdown, originalLines)
  if (original[index]?.kind !== "task") return []
  const selection = visibleLines.indexOf(originalLines[index])
  return blocks[selection]?.kind === "task"
    ? collectSubgoalSubtree(blocks, selection)
    : []
}

export function buildDispatchPrompt(
  goal: Pick<
    TodoGoalDetail,
    "title" | "descriptionMd" | "subgoalsMd" | "attachments"
  >,
  options: DispatchPromptOptions
): string {
  const blocks = parseSubgoalsMd(stripTodoPromptComments(goal.subgoalsMd))
  const selected =
    options.scope === "subtree" && options.subgoalIndex != null
      ? collectLegacyDispatchSubtree(goal.subgoalsMd, options.subgoalIndex)
      : options.scope === "incomplete"
        ? blocks.filter((b) => b.kind !== "task" || !b.checked)
        : blocks
  if (options.scope === "subtree" && selected.length === 0) return ""
  const attachmentIds =
    options.attachmentIds ??
    goal.attachments.filter((a) => a.includeInDispatch).map((a) => a.id)
  const files = goal.attachments.filter((a) => attachmentIds.includes(a.id))
  const parts = [`# ${stripTodoPromptComments(goal.title)}`]
  const description = stripTodoPromptComments(goal.descriptionMd).trim()
  if (description) parts.push(`## 目标描述\n${description}`)
  if (selected.length)
    parts.push(`## 小目标\n${serializeSubgoalsMd(selected).trim()}`)
  if (files.length)
    parts.push(
      `## 关联资料\n${files.map((a) => `- ${a.displayName}: ${a.storageMode === "copy" ? (a.storedPath ?? a.originalPath) : a.originalPath} (${a.storageMode})`).join("\n")}`
    )
  return stripTodoPromptComments(parts.join("\n\n"))
}

export function buildGoalExportFilename(title: string): string {
  const stem = title
    .trim()
    .replace(/[<>:"/\\|?*\x00-\x1f]+/g, "-")
    .replace(/\s+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^[.\- ]+|[.\- ]+$/g, "")
    .slice(0, 80)
  return `${stem || "todo"}.md`
}
