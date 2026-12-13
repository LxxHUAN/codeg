/**
 * User-facing parsing for the codeg-mcp `check_user_feedback` tool result.
 *
 * The tool polls for live-steering notes the user sent mid-turn. Its result is
 * persisted differently per host:
 *   - Codex wraps it in an exec-style envelope:
 *       "Wall time: 0.0029 seconds\nOutput:\n{json}"
 *   - Other CLIs may persist the bare structured JSON, the full MCP result
 *     ({ content, structuredContent }), or just the human-readable text.
 *
 * The structured shape is:
 *   { "count": 1, "feedback": [{ "created_at": "…ISO…", "text": "…" }] }
 * `count: 0` / `feedback: []` means "no new feedback". We key visibility off the
 * `feedback` array (the texts to show), not `count`, so a truncated transcript
 * that kept only the count still resolves to "nothing to render".
 */
import { parseCliExecutionEnvelope } from "./activity/command"
import { mcpResultPayload } from "./activity/mcp"
import { unwrapWholeFence } from "./fenced-text"

export interface FeedbackEntry {
  /** ISO 8601 send time, or null when only the human-readable text survived. */
  createdAt: string | null
  text: string
}

export interface FeedbackCheckOutcome {
  /** The received notes. Empty means the check found no new feedback. */
  entries: FeedbackEntry[]
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function parseEntries(raw: unknown): FeedbackEntry[] {
  if (!Array.isArray(raw)) return []
  const out: FeedbackEntry[] = []
  for (const item of raw) {
    const obj = asRecord(item)
    if (!obj) continue
    const text = typeof obj.text === "string" ? obj.text : ""
    // A note with no text carries nothing to display; drop it.
    if (!text.trim()) continue
    const createdAt =
      typeof obj.created_at === "string"
        ? obj.created_at
        : typeof obj.createdAt === "string"
          ? obj.createdAt
          : null
    out.push({ createdAt, text })
  }
  return out
}

const NUMBERED_NOTE_RE = /^[ \t]*\d+\.[ \t]+/gm

function readFeedbackEntries(
  output: string | null | undefined
): FeedbackEntry[] | null {
  if (!output || !output.trim()) return null

  const body = unwrapWholeFence(parseCliExecutionEnvelope(output).output)
  const payload = mcpResultPayload(body)
  const env = asRecord(payload?.json)
  if (Array.isArray(env?.feedback)) return parseEntries(env.feedback)
  // Count present without the array (truncated payload): nothing to show.
  if (typeof env?.count === "number") return []

  // Fallback: the companion's human-readable text, for any CLI that keeps
  // `content` instead of `structuredContent`.
  const text = payload?.text?.trimStart()
  if (!text) return null
  if (/^no new feedback\b/i.test(text)) return []
  if (
    !/^(?:the user sent\b|\d+ message\(s\) arrived while you were working\b)/i.test(
      text
    )
  )
    return null
  const notes = [...text.matchAll(NUMBERED_NOTE_RE)]
  const entries = notes
    .map((match, index) => ({
      createdAt: null,
      text: text
        .slice(match.index + match[0].length, notes[index + 1]?.index)
        .trim(),
    }))
    .filter((entry) => entry.text.length > 0)
  return entries.length > 0 ? entries : null
}

const WRAP_UP_DELIVERY_PREFIX = "【立即收束 · 最高优先级】请立即收束房间「"
const WRAP_UP_LABEL = "立即收束"

function isInternalWrapUp(text: string): boolean {
  return text.trimStart().startsWith(WRAP_UP_DELIVERY_PREFIX)
}

function displayFeedbackText(text: string): string {
  return isInternalWrapUp(text) ? WRAP_UP_LABEL : text
}

/**
 * Read the notes as shown in the activity timeline. A group wrap-up note
 * carries private steering for the Agent, so its display text is the label
 * of the action that sent it. Unrecognized output or a pending check is null.
 */
export function parseFeedbackCheckOutcome(
  output: string | null | undefined
): FeedbackCheckOutcome | null {
  const entries = readFeedbackEntries(output)
  if (!entries?.length && output?.includes(WRAP_UP_DELIVERY_PREFIX)) {
    // A transcript preview can cut a JSON result before its closing delimiter.
    return { entries: [{ createdAt: null, text: WRAP_UP_LABEL }] }
  }
  return (
    entries && {
      entries: entries.map((entry) => ({
        ...entry,
        text: displayFeedbackText(entry.text),
      })),
    }
  )
}

/** A safe summary for generic result views and exports that lack a feedback row. */
export function summarizePrivateFeedbackCheck(
  output: string | null | undefined
): string | null {
  if (!output?.includes(WRAP_UP_DELIVERY_PREFIX)) return null
  const entries = readFeedbackEntries(output)
  if (!entries?.some((entry) => isInternalWrapUp(entry.text)))
    return WRAP_UP_LABEL
  return entries.map((entry) => displayFeedbackText(entry.text)).join("\n")
}

/**
 * Whether a `check_user_feedback` result should surface a capsule at all. True
 * only when the check actually received notes — the no-feedback / in-flight /
 * unparseable cases stay hidden so routine polls don't clutter the transcript.
 */
export function feedbackCheckHasContent(
  output: string | null | undefined
): boolean {
  return (
    (readFeedbackEntries(output)?.length ?? 0) > 0 ||
    Boolean(output?.includes(WRAP_UP_DELIVERY_PREFIX))
  )
}
