import { describe, expect, it } from "vitest"
import { vi } from "vitest"
import type {
  AdaptedMessage,
  AdaptedToolCallPart,
} from "@/lib/adapters/ai-elements-adapter"
import type { AgentType, GroupChatRoom, GroupMemberSpec } from "@/lib/types"
import * as toolNames from "@/lib/tool-call-normalization"
import {
  buildConvergeNowFeedback,
  buildGroupChatInternalContext,
  createDefaultMemberSpec,
  createRoundProjectionCache,
  extractRoundProjections,
  getDefaultGroupChatCollabRules,
  getDefaultMemberProfile,
  isSupportedGroupLeadAgent,
  parseRoundRoleHeader,
  resolveEffectiveSinglePolicy,
  resolveGroupChatMentions,
} from "./group-chat-prompt"

const lead: GroupMemberSpec = {
  id: "lead",
  name: "Coordinator",
  role: "Facilitator",
  agentType: "codex",
  strengths: ["Planning"],
  promptMd: "Resolve disagreements using evidence.",
  color: "#333333",
  short: "CO",
}

const author: GroupMemberSpec = {
  id: "author",
  name: "Author",
  role: "Architect",
  agentType: "claude_code",
  strengths: ["Design", "Types"],
  promptMd: "Propose the smallest coherent contract.",
  color: "#666666",
  short: "AU",
}

const reviewer: GroupMemberSpec = {
  id: "reviewer",
  name: "Reviewer",
  role: "Independent review",
  agentType: "opencode",
  strengths: ["Testing"],
  promptMd: "Check every claim against the evidence.",
  color: "#999999",
  short: "RE",
}

const room: GroupChatRoom = {
  id: "release",
  title: "Release review",
  mode: "group",
  bindingRev: "0",
  lead,
  members: [author, reviewer],
  collabDir: String.raw`D:\Team Workspace\.codeg\collab\release`,
  maxRounds: 4,
  singleExecPolicy: "hybrid",
  createdAt: "2026-11-29T00:00:00Z",
  updatedAt: "2026-11-29T00:00:00Z",
}

function message(
  id: string,
  ...content: AdaptedMessage["content"]
): AdaptedMessage {
  return { id, role: "assistant", content, timestamp: room.createdAt }
}

function tool(
  toolCallId: string,
  toolName: string,
  overrides: Partial<AdaptedToolCallPart> = {}
): AdaptedToolCallPart {
  return {
    type: "tool-call",
    toolCallId,
    toolName,
    input: null,
    state: "output-available",
    ...overrides,
  }
}

function delegate(
  id: string,
  task: string,
  overrides: Partial<AdaptedToolCallPart> = {}
): AdaptedToolCallPart {
  return tool(id, "mcp__codeg-mcp__delegate_to_agent", {
    input: JSON.stringify({ params: { arguments: { task } } }),
    ...overrides,
  })
}

function envelope(report: Record<string, unknown>, text?: string): string {
  return JSON.stringify({
    result: {
      structuredContent: report,
      content: [{ type: "text", text: text ?? report.text ?? report.message }],
    },
    error: null,
  })
}

describe("group chat execution policy", () => {
  it.each(["open_claw", "pi", "cline"])("excludes %s as a lead", (agent) => {
    expect(isSupportedGroupLeadAgent(agent)).toBe(false)
  })

  it.each(["claude_code", "codex", "opencode", "custom:local"])(
    "allows %s as a lead",
    (agent) => expect(isSupportedGroupLeadAgent(agent)).toBe(true)
  )

  it.each([
    ["hybrid", "codex", "in_session"],
    ["hybrid", "pi", "in_session"],
    ["hybrid", "cline", "in_session"],
    ["hybrid", "open_claw", "in_session"],
    ["hybrid", "claude_code", "sub_acp"],
    ["sub_acp", "pi", "in_session"],
    ["sub_acp", "codex", "sub_acp"],
    ["in_session", "opencode", "in_session"],
  ] as const)(
    "resolves %s for %s to %s",
    (singleExecPolicy, agentType, result) => {
      expect(
        resolveEffectiveSinglePolicy({
          singleExecPolicy,
          lead: { ...lead, agentType },
        })
      ).toBe(result)
    }
  )
})

describe("group chat orchestration prompts", () => {
  it("keeps a picked ID even when the body names a different current member", () => {
    expect(
      resolveGroupChatMentions("@Reviewer inspect", room.members, ["removed"])
    ).toEqual({
      memberIds: ["removed"],
      ambiguous: false,
    })
  })

  it("treats a bare name shared with the lead as ambiguous", () => {
    expect(
      resolveGroupChatMentions(
        "@Reviewer inspect",
        room.members,
        [],
        "Reviewer"
      )
    ).toEqual({ memberIds: [], ambiguous: true })
  })

  it("matches complete names and treats file labels and longer words as plain text", () => {
    const members = [
      { ...author, name: "开发" },
      { ...reviewer, name: "开发 审查" },
    ]
    expect(
      resolveGroupChatMentions(
        "请@开发，先看文件。参见 [草稿 @开发 审查](file:///repo/draft.md)；@开发 审查员",
        members,
        []
      )
    ).toEqual({ memberIds: ["author"], ambiguous: false })
  })

  it("assigns actual agents and defines the round and Wiki protocol in group mode", () => {
    const prompt = buildGroupChatInternalContext({
      ...room,
      lead: { ...room.lead, persona: "Facilitate with evidence" },
      members: [{ ...author, persona: "Check design boundaries" }, reviewer],
    })

    for (const fragment of [
      room.title,
      room.collabDir,
      String.raw`D:\Team Workspace\.codeg\collab\release\task.md`,
      String.raw`D:\Team Workspace\.codeg\collab\release\index.md`,
      lead.name,
      author.id,
      author.name,
      author.role,
      author.agentType,
      "Design、Types",
      "人设 Facilitate with evidence",
      "人设 Check design boundaries",
      "专长与人设带入任务说明",
      reviewer.name,
      "盲评隔离",
      "跨轮接力仅传 task.md、index.md",
      "禁止拼接或重复复述全文",
      "delegate_to_agent",
      "[Round #N | Role: <member_id>] 固定放在 task 首行",
      "1~2 句给出核心结论",
      "artifacts/r{N}-{member_id}.md",
      "独立实体产物写入 outputs/",
      "仅在 index.md 登记路径指针",
      "软预算上限为 4 轮",
      "立即收束",
      "从第 1 轮开始",
    ]) {
      expect(prompt).toContain(fragment)
    }
    expect(prompt).toContain("按需决定分工与派发")
    expect(prompt).not.toContain("## 用户请求")
    expect(prompt).not.toContain(author.promptMd)
    expect(prompt).not.toContain("### [Round")
  })

  it("requires named members and accounts for an unavailable member", () => {
    const prompt = buildGroupChatInternalContext(room, {
      isFirstTurn: false,
      mentionMemberIds: ["reviewer", "absent", "author", "reviewer"],
    })
    expect(prompt).toContain("【强制点名约束】")
    expect(prompt).toContain("@Reviewer（reviewer）")
    expect(prompt).toContain("@Author（author）")
    expect(prompt.match(/@Reviewer/g)).toHaveLength(1)
    expect(prompt).toContain("@absent（成员不可用）")
    expect(prompt).toContain("必须向这些被点名成员派发任务")
    expect(prompt).toContain("必须明确向用户说明原因")
    expect(prompt).toContain("从下一个未使用的轮次编号继续")
  })

  it.each(["claude_code", "workbuddy"])(
    "injects role cards and delegates with the single lead agent %s",
    (agentType: AgentType) => {
      const prompt = buildGroupChatInternalContext({
        ...room,
        mode: "team",
        lead: { ...lead, agentType },
      })
      expect(prompt).toContain("单 Agent 专家团")
      expect(prompt).toContain(lead.promptMd)
      expect(prompt).toContain(author.promptMd)
      expect(prompt).toContain(reviewer.promptMd)
      expect(prompt).toContain(`agent_type 使用 ${agentType}`)
      expect(prompt).toContain("delegate_to_agent")
    }
  )

  it("runs Codex hybrid teams in stages in the main session", () => {
    const prompt = buildGroupChatInternalContext({ ...room, mode: "team" })
    expect(prompt).toContain("WorkBuddy SOP")
    expect(prompt).toContain("### [Round #N | Role: <member_id>]")
    expect(prompt).toContain(author.promptMd)
    expect(prompt).toContain("每轮结束更新协作 Wiki")
    expect(prompt).not.toContain("delegate_to_agent")
  })

  it("uses the shared rules and keeps the protocol when the rules are customized", () => {
    const groupRules = getDefaultGroupChatCollabRules("group", "in_session", 4)
    const teamRules = getDefaultGroupChatCollabRules("team", "in_session", 7)
    expect(buildGroupChatInternalContext(room)).toContain(groupRules)
    expect(teamRules).toContain("在主会话内分阶段")
    expect(teamRules).toContain("软预算上限为 7 轮")
    expect(getDefaultGroupChatCollabRules("team", "sub_acp", 5)).toContain(
      "角色卡"
    )
    const custom = buildGroupChatInternalContext({
      ...room,
      maxRounds: 2,
      collabRules: "先检查验收材料。",
    })
    expect(custom).toContain("先检查验收材料。")
    expect(custom).toContain("软预算上限为 2 轮")
    expect(custom).toContain(room.collabDir)
    expect(custom).toContain("[Round #N | Role: <member_id>]")
    expect(custom).toContain("delegate_to_agent")
    expect(custom).toContain("get_delegation_status")
    expect(custom).not.toContain("盲评隔离")
  })

  it("builds high-priority feedback that uses only results already returned", () => {
    const feedback = buildConvergeNowFeedback(room)
    expect(feedback).toContain("立即收束 · 最高优先级")
    expect(feedback).toContain(room.title)
    expect(feedback).toContain("停止新派发和新角色阶段")
    expect(feedback).toContain("停止等待仍在运行的成员")
    expect(feedback).toContain(`${room.collabDir}\\index.md`)
    expect(feedback).toContain("仍未完成的事项")
  })
})

describe("group member defaults", () => {
  it("gives the host a facilitation profile independent of the runtime", () => {
    expect(createDefaultMemberSpec("claude_code", true)).toMatchObject({
      id: "claude_code",
      strengths: ["任务拆解", "分工统筹", "证据验收"],
      persona: expect.stringContaining("房间主持人"),
    })
  })

  it("sets distinct profiles for common runtimes and supplies a fallback", () => {
    const profiles = [
      "codex",
      "claude_code",
      "gemini",
      "antigravity",
      "open_code",
      "custom:agent",
    ].map((agent) => getDefaultMemberProfile(agent, false))
    expect(new Set(profiles.map((profile) => profile.persona)).size).toBe(6)
    expect(profiles.every(({ strengths }) => strengths.length > 0)).toBe(true)
    profiles[0].strengths.push("changed")
    expect(getDefaultMemberProfile("codex", false).strengths).not.toContain(
      "changed"
    )
  })
})

describe("parseRoundRoleHeader", () => {
  it.each([
    ["[Round #1 | Role: author]\nDesign", 1, "author"],
    ["  ### [Round #9 | Role: 设计-2 ]\r\nReply", 9, "设计-2"],
    ["[Round #12] Integrate", 12, null],
  ] as const)("reads %s", (text, round, roleId) => {
    expect(parseRoundRoleHeader(text)).toEqual({ round, roleId })
  })

  it.each([
    "",
    "Example [Round #1 | Role: author]",
    "[Round #0 | Role: author]",
    "[Round #9007199254740993]",
    "[Round #1 | Role:   ]",
    "[Round #1 | Role: author\n]",
    "[Round #1 | Role: author",
  ])("rejects %j", (text) => expect(parseRoundRoleHeader(text)).toBeNull())
})

describe("incremental round projections", () => {
  it("matches full replay while reusing a long history across streamed text", () => {
    const team = { ...room, mode: "team" as const }
    const history = Array.from({ length: 240 }, (_, i) =>
      message(
        `m${i}`,
        delegate(`call-${i}`, `[Round #${i + 1} | Role: author]`, {
          output: envelope({ status: "running", task_id: `task-${i}` }),
        })
      )
    )
    const tail = Array.from({ length: 40 }, (_, i) =>
      message("live", {
        type: "text",
        text: `### [Round #241 | Role: author]\n${"a".repeat(i + 1)}`,
      })
    )
    const visit = vi.spyOn(toolNames, "normalizeToolName")
    try {
      const reference = tail.map((turn) =>
        extractRoundProjections([...history, turn], team)
      )
      const fullVisits = visit.mock.calls.length
      visit.mockClear()
      const cache = createRoundProjectionCache()
      const initial = cache.project(history, team)
      const incremental = tail.map((turn) =>
        cache.project([...history, turn], team)
      )
      expect(incremental).toEqual(reference)
      expect(incremental.every((rounds) => rounds[0] === initial[0])).toBe(true)
      expect(fullVisits).toBe(9600)
      expect(visit).toHaveBeenCalledTimes(240)
    } finally {
      visit.mockRestore()
    }
  })

  it("replays earlier calls and later polls when a detached result appears, is replaced, or disappears", () => {
    const launch = message(
      "launch",
      delegate("d", "[Round #2 | Role: author]", {
        state: "input-available",
        toolStatus: "pending",
      })
    )
    const poll = message(
      "polls",
      tool("p", "get_delegation_status", {
        output: envelope({
          tasks: [
            { task_id: "task-a", status: "completed", text: "outputs/a.md" },
            { task_id: "task-b", status: "failed", text: "outputs/b.md" },
          ],
        }),
      })
    )
    const resume = message(
      "resume",
      tool("r", "resume_delegation", {
        input: JSON.stringify({ task_id: "task-a" }),
        output: "Delegation resumed. task_id=task-a.",
      })
    )
    function detached(id: string, taskId: string): AdaptedMessage {
      return {
        ...message(id, {
          type: "tool-result",
          toolCallId: "d",
          state: "output-available",
          output: envelope({ status: "running", task_id: taskId }),
        }),
        role: "tool",
      }
    }
    const resultA = detached("result-a", "task-a")
    const resultB = detached("result-b", "task-b")
    const cache = createRoundProjectionCache()
    const versions = [
      [launch, poll, resume],
      [launch, poll, resume, resultA],
      [launch, poll, resume, resultA, resultB],
      [launch, poll, resume, resultA],
      [launch, resume],
      [resultB, launch, poll],
      [resultA, launch, poll, resume],
    ]
    const snapshots = versions.map((turns) => cache.project(turns, room))
    expect(snapshots).toEqual(
      versions.map((turns) => extractRoundProjections(turns, room))
    )
    expect(snapshots[1][0].contributions).toMatchObject([
      { taskId: "task-a", status: "ok", outputPaths: ["outputs/a.md"] },
      { taskId: "task-a", status: "running" },
    ])
    expect(snapshots[2][0].contributions).toMatchObject([
      { taskId: "task-b", status: "err", outputPaths: ["outputs/b.md"] },
    ])
  })
})

describe("extractRoundProjections", () => {
  it("recovers the Cursor task and child from meta and updates it from later wrapped batch polls", () => {
    const launch = delegate("a", "", {
      toolName: "MCP: tool",
      input: "{}",
      state: "input-available",
      meta: {
        "codeg.delegation": {
          status: "running",
          task_id: "task-a",
          task_preview:
            "[Round #2 | Role: author]\nUse `artifacts/r1-reviewer.md`",
          child_conversation_id: 35,
          child_connection_id: "child-a",
        },
      },
    })
    const other = delegate(
      "r",
      "[Round #1 | Role: reviewer]\nIndependently review",
      {
        output: envelope({
          task_id: "task-r",
          status: "running",
          child_conversation_id: 34,
        }),
      }
    )
    const polls = [
      tool("p1", "get_delegation_status", {
        output: envelope({
          task_id: "task-a",
          status: "running",
          message: "Running.\nLatest sub-agent reply: `outputs/early.json`",
        }),
      }),
      tool("p2", "codeg-mcp/get_delegation_status", {
        input: JSON.stringify({ task_ids: ["task-a", "task-r"] }),
        output: envelope({
          tasks: [
            {
              task_id: "task-r",
              status: "failed",
              error_code: "timeout",
              duration_ms: 3900,
              message: "Diagnostics in outputs/diagnostic.json.",
            },
            {
              task_id: "task-a",
              status: "completed",
              duration_ms: 2400,
              text: `Saved [contract](<${room.collabDir}/outputs/Draft Contract.html>) and outputs/early.json.`,
            },
          ],
        }),
      }),
      tool("p3", "get_delegation_status", {
        state: "input-available",
        input: JSON.stringify({ args: { task_id: "task-a" } }),
      }),
    ]
    const [first, second] = extractRoundProjections(
      [
        message("launches", launch, other),
        message("checks", { type: "delegation-status-group", polls }),
      ],
      room
    )

    expect(first.round).toBe(1)
    expect(first.contributions).toMatchObject([
      {
        roleId: "reviewer",
        agentType: "opencode",
        taskId: "task-r",
        childConversationId: 34,
        status: "err",
        errorCode: "timeout",
        durationMs: 3900,
        artifactPaths: [],
        outputPaths: ["outputs/diagnostic.json"],
      },
    ])
    expect(second.round).toBe(2)
    expect(second.contributions).toMatchObject([
      {
        roleId: "author",
        agentType: "claude_code",
        taskId: "task-a",
        childConversationId: 35,
        childConnectionId: "child-a",
        status: "ok",
        durationMs: 2400,
        artifactPaths: ["artifacts/r1-reviewer.md"],
        outputPaths: ["outputs/early.json", "outputs/Draft Contract.html"],
      },
    ])
  })

  it("keeps poll-only child IDs and waiting status when only the poll carries identity", () => {
    const launch = delegate("a", "[Round #1 | Role: author]\nDesign", {
      output: "Delegation successful. task_id=task-a.",
    })
    expect(
      extractRoundProjections([message("turn", launch)], room)[0].contributions
    ).toMatchObject([{ status: "running" }])
    const blocked = tool("block", "get_delegation_status", {
      output: envelope({
        tasks: [
          {
            task_id: "task-a",
            status: "running",
            blocked_on: { kind: "question" },
            child_conversation_id: 52,
            message: "Running.\nAwaiting your decision: Which option?",
          },
          {
            task_id: "other",
            status: "completed",
            child_conversation_id: 99,
            text: "outputs/unrelated.md",
          },
        ],
      }),
    })
    expect(
      extractRoundProjections([message("turn", launch, blocked)], room)[0]
        .contributions
    ).toMatchObject([
      {
        taskId: "task-a",
        childConversationId: 52,
        status: "waiting",
        outputPaths: [],
      },
    ])
  })

  it("joins detached results and retains a terminal result across later poll errors", () => {
    const launch = delegate("d", "[Round #2 | Role: author]", {
      state: "input-available",
      toolStatus: "pending",
    })
    const detached: AdaptedMessage = {
      ...message("result", {
        type: "tool-result",
        toolCallId: "d",
        state: "output-available",
        output: envelope({
          status: "running",
          task_id: "task-a",
          child_conversation_id: 31,
        }),
      }),
      role: "tool",
    }
    const poll = tool("p", "get_delegation_status", {
      input: JSON.stringify({ args: { task_id: "task-a" } }),
      output: "The draft is ready at outputs/draft.md.",
    })
    const error = tool("again", "get_delegation_status", {
      input: poll.input,
      state: "output-error",
      errorText: "mcp server disconnected",
    })
    expect(
      extractRoundProjections(
        [message("launch", launch), detached, message("polls", poll, error)],
        room
      )[0].contributions
    ).toMatchObject([
      {
        taskId: "task-a",
        status: "ok",
        childConversationId: 31,
        durationMs: null,
        resultText: poll.output,
        outputPaths: ["outputs/draft.md"],
      },
    ])
  })

  it("reads Code Mode delegations and status batches carried in MCP JSON content", () => {
    const launch = tool("code", "bash", {
      input: JSON.stringify({
        code: 'return await tools["codeg-mcp"].delegate_to_agent({ agent_type: "claude_code", task: "[Round #7 | Role: author]" })',
      }),
      output: envelope({ status: "running", task_id: "script-task" }),
    })
    const poll = tool("p", "get_delegation_status", {
      output: JSON.stringify({
        content: [
          {
            type: "json",
            json: {
              tasks: [
                {
                  status: "completed",
                  task_id: "script-task",
                  child_conversation_id: 45,
                  duration_ms: 16,
                  text: "outputs/model.md",
                },
              ],
            },
          },
        ],
      }),
    })
    expect(
      extractRoundProjections([message("turn", launch, poll)], room)
    ).toMatchObject([
      {
        round: 7,
        contributions: [
          {
            status: "ok",
            roleId: "author",
            childConversationId: 45,
            durationMs: 16,
            outputPaths: ["outputs/model.md"],
          },
        ],
      },
    ])
  })

  it("reads embedded synchronous results and directly observed file hints", () => {
    const result = delegate("a", "[Round #5 | Role: author]\nDesign", {
      output: JSON.stringify({
        content: [
          {
            type: "text",
            text: JSON.stringify({
              task_id: "finished",
              status: "completed",
              child_conversation_id: 12,
              duration_ms: 980,
              text:
                "Files at `outputs\\Design Notes.md`, artifacts/r5-author.md, " +
                "outputs/kit/index.html. Outside this Wiki: ../outputs/other.md, " +
                "https://example.net/outputs/remote.md, outputs/../../unsafe.md.",
            }),
          },
        ],
      }),
    })
    expect(
      extractRoundProjections([message("turn", result)], room)[0].contributions
    ).toMatchObject([
      {
        taskId: "finished",
        childConversationId: 12,
        status: "ok",
        durationMs: 980,
        artifactPaths: ["artifacts/r5-author.md"],
        outputPaths: ["outputs/Design Notes.md", "outputs/kit/index.html"],
      },
    ])
  })

  it("preserves terminal meta and elapsed time from a restored conversation", () => {
    const completed = delegate("a", "[Round #1 | Role: author]", {
      meta: {
        "codeg.delegation": {
          status: "completed",
          child_conversation_id: 12,
          duration_ms: 800,
          task_id: "finished",
        },
      },
      output: envelope({ task_id: "finished", status: "running" }),
    })
    const earlierSnapshot = tool("p", "get_delegation_status", {
      output: envelope({
        task_id: "finished",
        status: "running",
        message: "Running.",
      }),
    })
    expect(
      extractRoundProjections(
        [message("turn", completed, earlierSnapshot)],
        room
      )[0].contributions
    ).toMatchObject([
      { status: "ok", durationMs: 800, childConversationId: 12 },
    ])
  })

  it("keeps cancellation and confirmed resume as separate runs of the same role", () => {
    const launch = delegate("d", "[Round #2 | Role: author]", {
      output: envelope({
        task_id: "task-a",
        status: "running",
        child_conversation_id: 35,
      }),
    })
    const cancel = tool("c", "cancel_delegation", {
      output: envelope({
        task_id: "task-a",
        status: "canceled",
        duration_ms: 100,
      }),
    })
    const resume = tool("r", "mcp__codeg-mcp__resume_delegation", {
      input: JSON.stringify({
        args: { task_id: "task-a", reason: "Continue" },
      }),
      output: "Delegation resumed. task_id=task-a (unchanged).",
    })
    const refused = tool("refused", "resume_delegation", {
      input: resume.input,
      output: envelope({
        task_id: "task-a",
        status: "running",
        error_code: "not_resumable",
        child_conversation_id: 35,
      }),
    })
    const poll = tool("p", "get_delegation_status", {
      output: envelope({
        task_id: "task-a",
        status: "completed",
        duration_ms: 710,
        text: "Ready: outputs/review.md.",
      }),
    })
    expect(
      extractRoundProjections(
        [message("turn", launch, cancel, resume, refused, poll)],
        room
      )
    ).toMatchObject([
      {
        round: 2,
        contributions: [
          {
            id: "d",
            status: "err",
            errorCode: "canceled",
            durationMs: 100,
            outputPaths: [],
          },
          {
            id: "r",
            status: "ok",
            roleId: "author",
            childConversationId: 35,
            durationMs: 710,
            outputPaths: ["outputs/review.md"],
          },
        ],
      },
    ])
  })

  it("keeps parallel starts and ignores unrelated tools and unlabeled delegation", () => {
    const starts = message(
      "turn",
      tool("read", "read", { input: "[Round #3 | Role: author]" }),
      delegate("unlabeled", "Unrelated delegation"),
      delegate("a", "[Round #3 | Role: author]", { state: "input-available" }),
      delegate("r", "[Round #3 | Role: reviewer]", {
        state: "input-streaming",
      }),
      delegate("unknown", "[Round #3]", { state: "input-streaming" })
    )
    expect(extractRoundProjections([starts], room)).toMatchObject([
      {
        round: 3,
        contributions: [
          { id: "a", roleId: "author", status: "starting" },
          { id: "r", roleId: "reviewer", status: "starting" },
          { id: "unknown", roleId: null, status: "starting" },
        ],
      },
    ])
    expect(extractRoundProjections([], room)).toEqual([])
  })

  it("projects public headings in expert teams and skips user text and fenced examples", () => {
    const reply = message("answer", {
      type: "text",
      text: [
        "~~~markdown",
        "### [Round #50 | Role: author]",
        "~~~",
        "### [Round #1 | Role: author]",
        "Draft: `outputs/Spec.md`",
        "### [Round #1 | Role: reviewer]",
        "Evidence: `artifacts/r1-reviewer.md`",
        "### [Round #2 | Role: author]",
      ].join("\n"),
    })
    const quotedUserMessage: AdaptedMessage = {
      ...reply,
      id: "user",
      role: "user",
      content: [{ type: "text", text: "### [Round #100 | Role: author]" }],
    }
    expect(
      extractRoundProjections([quotedUserMessage, reply], {
        ...room,
        mode: "team",
      })
    ).toMatchObject([
      {
        round: 1,
        contributions: [
          {
            source: "in_session",
            roleId: "author",
            status: "ok",
            childConversationId: null,
            agentType: "codex",
            outputPaths: ["outputs/Spec.md"],
          },
          {
            source: "in_session",
            roleId: "reviewer",
            status: "ok",
            artifactPaths: ["artifacts/r1-reviewer.md"],
          },
        ],
      },
      {
        round: 2,
        contributions: [
          { source: "in_session", roleId: "author", status: "running" },
        ],
      },
    ])
    expect(extractRoundProjections([reply], room)).toEqual([])
  })
})
