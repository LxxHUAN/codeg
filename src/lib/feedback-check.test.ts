import { describe, expect, it } from "vitest"

import {
  feedbackCheckHasContent,
  parseFeedbackCheckOutcome,
  summarizePrivateFeedbackCheck,
} from "./feedback-check"

// Real strings captured from a Codex session transcript (the persisted
// `function_call_output` for `check_user_feedback`).
const CODEX_WITH_FEEDBACK =
  'Wall time: 0.0029 seconds\nOutput:\n{"count":1,"feedback":[{"created_at":"2026-06-09T07:47:12.920050Z","text":"还有package"}]}'
const CODEX_NO_FEEDBACK =
  'Wall time: 0.0017 seconds\nOutput:\n{"count":0,"feedback":[]}'

const WRAP_UP_DELIVERY = [
  "【立即收束 · 最高优先级】请立即收束房间「测试」的当前任务。",
  "停止新派发和新角色阶段。使用当前已经完成的结果，停止等待仍在运行的成员。",
  "更新 D:\\work\\wiki\\index.md，输出最终结论、已获得的产物路径和仍未完成的事项。",
].join("\n")
const NUMBERED_FEEDBACK =
  "The user sent 2 message(s) while you were working. Treat this as high-priority steering.\n" +
  `1. ${WRAP_UP_DELIVERY}\n2. Keep CSV working\nCheck column order\n`

describe("parseFeedbackCheckOutcome", () => {
  it("keeps multiline notes and masks group steering in the new companion format", () => {
    const output = NUMBERED_FEEDBACK.replace(
      "The user sent 2 message(s)",
      "2 message(s) arrived"
    )
    expect(
      parseFeedbackCheckOutcome(output)?.entries.map((e) => e.text)
    ).toEqual(["立即收束", "Keep CSV working\nCheck column order"])
    expect(summarizePrivateFeedbackCheck(output)).toBe(
      "立即收束\nKeep CSV working\nCheck column order"
    )
  })

  it("parses the Codex exec-wrapped envelope with feedback", () => {
    expect(parseFeedbackCheckOutcome(CODEX_WITH_FEEDBACK)).toEqual({
      entries: [
        { createdAt: "2026-06-09T07:47:12.920050Z", text: "还有package" },
      ],
    })
  })

  it("parses the Codex envelope with no feedback as empty entries", () => {
    expect(parseFeedbackCheckOutcome(CODEX_NO_FEEDBACK)).toEqual({
      entries: [],
    })
  })

  it("parses bare structured JSON (no envelope)", () => {
    const out = parseFeedbackCheckOutcome(
      '{"count":2,"feedback":[{"created_at":"2026-06-09T07:47:12Z","text":"a"},{"created_at":"2026-06-09T07:48:00Z","text":"b"}]}'
    )
    expect(out?.entries.map((e) => e.text)).toEqual(["a", "b"])
  })

  it("unwraps a full MCP result nested under structuredContent", () => {
    const out = parseFeedbackCheckOutcome(
      JSON.stringify({
        content: [{ type: "text", text: "The user sent 1 message(s)…" }],
        structuredContent: {
          count: 1,
          feedback: [{ created_at: "2026-06-09T07:47:12Z", text: "hi" }],
        },
        isError: false,
      })
    )
    expect(out).toEqual({
      entries: [{ createdAt: "2026-06-09T07:47:12Z", text: "hi" }],
    })
  })

  it("accepts the createdAt camelCase spelling", () => {
    const out = parseFeedbackCheckOutcome(
      '{"feedback":[{"createdAt":"2026-06-09T07:47:12Z","text":"x"}]}'
    )
    expect(out?.entries[0]).toEqual({
      createdAt: "2026-06-09T07:47:12Z",
      text: "x",
    })
  })

  it("drops notes with empty/whitespace text", () => {
    const out = parseFeedbackCheckOutcome(
      '{"count":2,"feedback":[{"text":"   "},{"created_at":null,"text":"real"}]}'
    )
    expect(out?.entries).toEqual([{ createdAt: null, text: "real" }])
  })

  it("falls back to the human-readable no-feedback text", () => {
    expect(
      parseFeedbackCheckOutcome(
        "No new feedback from the user. Continue with your current plan."
      )
    ).toEqual({ entries: [] })
  })

  // Since issue #861 the companion adds a `hint` to the structured payload
  // (Claude Code and Codex show the model only that JSON) and words the empty
  // text as "do not call again", escalating to "stop polling" on a quick
  // repeat. None of it may change what the capsule shows.
  const SOFT_EMPTY =
    "No new feedback from the user. Continue with your current task. Do not " +
    "call check_user_feedback again until you reach the next natural " +
    "checkpoint (after a sub-task, or before a significant decision)."
  const STOP_POLLING =
    "No new feedback from the user. You have called check_user_feedback 3 " +
    "times in a row with no feedback. Stop polling and proceed with your " +
    "task. Do not call this tool again until you reach the next natural " +
    "checkpoint."

  it("reads the hinted empty envelope as no feedback", () => {
    for (const hint of [SOFT_EMPTY, STOP_POLLING]) {
      const bare = JSON.stringify({ count: 0, feedback: [], hint })
      expect(parseFeedbackCheckOutcome(bare)).toEqual({ entries: [] })
      expect(
        parseFeedbackCheckOutcome(`Wall time: 0.0017 seconds\nOutput:\n${bare}`)
      ).toEqual({ entries: [] })
      expect(feedbackCheckHasContent(bare)).toBe(false)
    }
  })

  it("reads the new empty wording from the text fallback", () => {
    expect(parseFeedbackCheckOutcome(SOFT_EMPTY)).toEqual({ entries: [] })
    expect(parseFeedbackCheckOutcome(STOP_POLLING)).toEqual({ entries: [] })
  })

  it("keeps the notes when the envelope also carries a steering hint", () => {
    const output = JSON.stringify({
      count: 1,
      feedback: [
        { created_at: "2026-10-13T08:00:00Z", text: "use the helper" },
      ],
      hint:
        "The user sent 1 message(s) while you were working. Treat this as " +
        "high-priority steering: adjust your current approach to honor it " +
        "now, and briefly acknowledge what you changed.",
    })
    expect(parseFeedbackCheckOutcome(output)).toEqual({
      entries: [{ createdAt: "2026-10-13T08:00:00Z", text: "use the helper" }],
    })
    expect(feedbackCheckHasContent(output)).toBe(true)
  })

  it("parses the numbered list under the current wording too", () => {
    const text =
      "2 message(s) arrived while you were working — from the user, or, where marked, from the agent that delegated your task. Treat this as high-priority steering.\n1. first note\n2. [Message from the agent that delegated this task to you] second note\n"
    expect(parseFeedbackCheckOutcome(text)).toEqual({
      entries: [
        { createdAt: null, text: "first note" },
        {
          createdAt: null,
          text: "[Message from the agent that delegated this task to you] second note",
        },
      ],
    })
  })

  it("falls back to parsing the human-readable numbered list", () => {
    const text =
      "The user sent 2 message(s) while you were working. Treat this as high-priority steering.\n1. first note\n2. second note\n"
    expect(parseFeedbackCheckOutcome(text)).toEqual({
      entries: [
        { createdAt: null, text: "first note" },
        { createdAt: null, text: "second note" },
      ],
    })
  })

  it.each([
    ["numbered text", NUMBERED_FEEDBACK],
    [
      "wrapped MCP content",
      JSON.stringify({
        result: { content: [{ type: "text", text: NUMBERED_FEEDBACK }] },
        error: null,
      }),
    ],
  ])("shows the wrap-up label from %s", (_name, output) => {
    expect(parseFeedbackCheckOutcome(output)).toEqual({
      entries: [
        { createdAt: null, text: "立即收束" },
        { createdAt: null, text: "Keep CSV working\nCheck column order" },
      ],
    })
  })

  it("keeps a truncated Pull result private when its JSON cannot be parsed", () => {
    const preview = JSON.stringify({
      count: 1,
      feedback: [{ text: WRAP_UP_DELIVERY }],
    }).slice(0, -2)
    expect(parseFeedbackCheckOutcome(preview)).toEqual({
      entries: [{ createdAt: null, text: "立即收束" }],
    })
    expect(summarizePrivateFeedbackCheck(preview)).toBe("立即收束")
    expect(feedbackCheckHasContent(preview)).toBe(true)
  })

  it("returns null for in-flight (no output) and unrecognized text", () => {
    expect(parseFeedbackCheckOutcome(null)).toBeNull()
    expect(parseFeedbackCheckOutcome("")).toBeNull()
    expect(parseFeedbackCheckOutcome("   ")).toBeNull()
    expect(parseFeedbackCheckOutcome("some unrelated tool output")).toBeNull()
  })
})

describe("feedbackCheckHasContent", () => {
  it("is true only when notes were received", () => {
    expect(feedbackCheckHasContent(CODEX_WITH_FEEDBACK)).toBe(true)
    expect(feedbackCheckHasContent(CODEX_NO_FEEDBACK)).toBe(false)
    expect(feedbackCheckHasContent(null)).toBe(false)
    expect(feedbackCheckHasContent("No new feedback from the user.")).toBe(
      false
    )
  })
})
