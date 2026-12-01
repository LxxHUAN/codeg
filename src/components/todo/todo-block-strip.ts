const OPEN = "<codeg-todo>"
const BLOCK_OR_TAG =
  /<codeg-todo\s*\/>|<codeg-todo(?:\s[^>]*)?>[\s\S]*?<\/codeg-todo>|<codeg-todo(?:\s[^>]*)?>[\s\S]*$|<codeg-tod[^>]*$|<\/codeg-todo>/gi

export function stripCodegTodoBlocks(
  text: string,
  isStreaming = false,
  { preserveWhitespace = false } = {}
): {
  cleanText: string
  hadTodoBlock: boolean
  hasPendingTag: boolean
  removedRanges?: ReadonlyArray<readonly [number, number]>
} {
  let hadTodoBlock = false
  let hasPendingTag = false
  const ranges: Array<[number, number]> = []
  for (const match of text.matchAll(BLOCK_OR_TAG)) {
    if (match.index === undefined) continue
    ranges.push([match.index, match.index + match[0].length])
    hadTodoBlock = true
    if (
      isStreaming &&
      match[0].toLowerCase().startsWith("<codeg-tod") &&
      !match[0].toLowerCase().includes("</codeg-todo>") &&
      !/\/>$/.test(match[0])
    ) {
      hasPendingTag = true
    }
  }

  const tailStart = ranges.length ? ranges[ranges.length - 1][1] : 0
  const lowerTail = text.slice(tailStart).toLowerCase()
  for (let length = OPEN.length - 1; length > 0; length--) {
    if (lowerTail.endsWith(OPEN.slice(0, length))) {
      if (isStreaming || length >= "<codeg-to".length) {
        ranges.push([text.length - length, text.length])
        hasPendingTag = isStreaming
      }
      break
    }
  }

  let cleanText = text
  if (preserveWhitespace) {
    let offset = 0
    cleanText = ""
    for (const [start, end] of ranges) {
      cleanText += text.slice(offset, start)
      offset = end
    }
    return {
      cleanText: cleanText + text.slice(offset),
      hadTodoBlock,
      hasPendingTag,
      removedRanges: ranges,
    }
  }
  for (const [start, end] of ranges.reverse()) {
    const left = cleanText.slice(0, start)
    const right = cleanText.slice(end)
    if (!right) {
      cleanText = hadTodoBlock ? left.trimEnd() : left
      continue
    }
    if (!left) {
      cleanText = /^[ \t]*\r?\n/.test(right)
        ? right.replace(/^(?:[ \t]*\r?\n)+/, "")
        : right.replace(/^[ \t]+/, "")
      continue
    }
    const leftNewlines = left.match(/\n+$/)?.[0].length ?? 0
    const rightNewlines = right.match(/^\n+/)?.[0].length ?? 0
    if (leftNewlines && rightNewlines) {
      const seam = "\n".repeat(Math.max(leftNewlines, rightNewlines))
      cleanText =
        left.slice(0, -leftNewlines) + seam + right.slice(rightNewlines)
    } else {
      cleanText = left + right
    }
  }
  return { cleanText, hadTodoBlock, hasPendingTag }
}
