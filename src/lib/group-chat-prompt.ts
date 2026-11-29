import type {
  AdaptedContentPart,
  AdaptedMessage,
  AdaptedToolCallPart,
} from "@/lib/adapters/ai-elements-adapter"
import { parseCodegMcpToolCall } from "@/lib/codeg-mcp-tool"
import {
  delegateCallTaskId,
  isAffirmedResume,
  isCodeModeDelegationCall,
  parseDelegationMeta,
  parseInput,
  parseToolOutput,
  resolveDelegationStatus,
  type DelegationCardStatus,
} from "@/lib/delegation-card"
import {
  buildDelegationTaskRows,
  parseStatusReport,
  taskEnding,
} from "@/lib/delegation-status"
import { toFolderRelativePath } from "@/lib/file-path-display"
import { parseLocalFileTarget } from "@/lib/link-classify"
import { joinFsPath } from "@/lib/path-utils"
import {
  isUnsettledToolCall,
  toolStatusUnsettled,
} from "@/lib/tool-call-lifecycle"
import { normalizeToolName } from "@/lib/tool-call-normalization"
import type { AgentType, GroupChatRoom, GroupMemberSpec } from "@/lib/types"

export const UNSUPPORTED_GROUP_LEAD_AGENTS = new Set<string>([
  "open_claw",
  "pi",
  "cline",
])

export function isSupportedGroupLeadAgent(agentType: AgentType): boolean {
  return !UNSUPPORTED_GROUP_LEAD_AGENTS.has(agentType)
}

export const SINGLE_WRITER_LOCK_AGENTS = new Set<string>(["codex"])

export function resolveEffectiveSinglePolicy(
  room: Pick<GroupChatRoom, "singleExecPolicy" | "lead">
): "sub_acp" | "in_session" {
  if (room.singleExecPolicy !== "hybrid") return room.singleExecPolicy
  return SINGLE_WRITER_LOCK_AGENTS.has(room.lead.agentType)
    ? "in_session"
    : "sub_acp"
}

function memberPrompt(
  member: GroupMemberSpec,
  includeRoleCard: boolean
): string {
  const strengths = member.strengths.join("、") || "未填写"
  const profile = `- ${member.name}（${member.id}） · ${member.role} · ${member.agentType} · 专长 ${strengths}`
  const roleCard = includeRoleCard && member.promptMd?.trim()
  return roleCard ? `${profile}\n  角色卡\n${roleCard}` : profile
}

export function buildGroupChatOrchestrationPrompt(
  room: GroupChatRoom,
  userQuery: string,
  options: { isFirstTurn?: boolean; mentionMemberIds?: string[] } = {}
): string {
  const isTeam = room.mode === "team"
  const inSession =
    isTeam && resolveEffectiveSinglePolicy(room) === "in_session"
  const roster = [room.lead, ...room.members]
  const mentioned = [...new Set(options.mentionMemberIds)].flatMap((id) => {
    const member = roster.find((entry) => entry.id === id)
    return member ? [`@${member.name}（${member.id}）`] : []
  })
  const wikiFile = (path: string) => joinFsPath(room.collabDir, path)
  const execution = inSession
    ? [
        "- 按 WorkBuddy SOP 在主会话内分阶段扮演各角色。依次拆解任务、执行或独立评审、回收结果并收束，使用角色卡规定的职责。",
        "- 每个角色段落使用三级标题 ### [Round #N | Role: <member_id>]。标题下先用 1~2 句给出核心结论，再列证据、细节和产物路径。",
        "- 同轮角色先分别形成判断，再集中比较。每轮结束更新协作 Wiki。",
      ]
    : [
        "- 根据角色职责调用 delegate_to_agent。把 [Round #N | Role: <member_id>] 固定放在 task 首行，以实际轮次和成员 ID 替换占位符。",
        isTeam
          ? `- 每次派发的 agent_type 使用 ${room.lead.agentType}，并在 task 中附上对应专家的角色卡。`
          : "- 每次派发的 agent_type 使用该成员清单中的 agentType。",
        "- 要求子 Agent 先用 1~2 句给出核心结论，再列证据、细节和产物路径。用 get_delegation_status 的 task_ids 回收派发结果。",
      ]

  return [
    `# ${isTeam ? "单 Agent 专家团" : "多 Agent 群聊"} · ${room.title}`,
    "",
    "## 你的身份",
    "你是本房间的主理人，负责分工、回收结果、维护协作 Wiki 和汇总答复。",
    memberPrompt(room.lead, isTeam),
    "",
    "## 成员清单",
    ...room.members.map((member) => memberPrompt(member, isTeam)),
    ...(mentioned.length
      ? [`本次请求明确提到 ${mentioned.join("、")}，优先安排这些成员。`]
      : []),
    "",
    "## 协作 Wiki",
    `绝对路径 ${room.collabDir}`,
    `- task.md · ${wikiFile("task.md")}`,
    `- index.md · ${wikiFile("index.md")}`,
    `- artifacts/ · ${wikiFile("artifacts/")}`,
    `- outputs/ · ${wikiFile("outputs/")}`,
    options.isFirstTurn === false
      ? "先读取 task.md 和 index.md，沿用已有交接记录，从下一个未使用的轮次编号继续。"
      : "先读取 task.md 和 index.md，从第 1 轮开始。",
    "",
    "## 协作规则",
    "- 同轮并发成员默认盲评隔离。各成员独立工作，回收前禁止分享同轮其他成员的任务结果。",
    "- 跨轮接力仅传 task.md、index.md 和上游已完成的 outputs/ 或 artifacts/ 文件路径。下游按需读取，禁止拼接或重复复述全文。",
    ...execution,
    "- 每轮回收后，由主理人统一更新 index.md，并为每位有产出的成员落盘 artifacts/r{N}-{member_id}.md。",
    "- HTML、契约和报告等独立实体产物写入 outputs/。仓库源码在原处修改，仅在 index.md 登记路径指针，禁止拷贝源码。",
    `- 本次请求的软预算上限为 ${room.maxRounds} 轮。达成目标、用完轮次预算或收到用户「立即收束」反馈时，停止新派发和新阶段，基于已回收的证据输出结论、产物路径和未完成事项。`,
    "",
    "## 用户请求",
    userQuery,
  ].join("\n")
}

export function buildConvergeNowFeedback(room: GroupChatRoom): string {
  return [
    `【立即收束 · 最高优先级】请立即收束房间「${room.title}」的当前任务。`,
    "停止新派发和新角色阶段。使用当前已经完成的结果，停止等待仍在运行的成员。",
    `更新 ${joinFsPath(room.collabDir, "index.md")}，输出最终结论、已获得的产物路径和仍未完成的事项。`,
  ].join("\n")
}

interface RoundRoleHeader {
  round: number
  roleId: string | null
}

export function parseRoundRoleHeader(taskText: string): RoundRoleHeader | null {
  const match = taskText
    .trimStart()
    .match(
      /^(?:###[ \t]+)?\[Round[ \t]+#(\d+)(?:[ \t]*\|[ \t]*Role:[ \t]*([^\]\r\n]+?))?[ \t]*\]/
    )
  if (!match) return null
  const round = Number(match[1])
  const roleId = match[2]?.trim() ?? null
  if (!Number.isSafeInteger(round) || round < 1 || roleId === "") return null
  return { round, roleId }
}

export interface GroupChatContribution {
  /** The delegation tool id, or the message id and heading position. */
  id: string
  source: "delegation" | "in_session"
  roleId: string | null
  agentType: AgentType | null
  status: DelegationCardStatus
  taskId: string | null
  task: string | null
  resultText: string | null
  errorCode: string | null
  childConversationId: number | null
  childConnectionId: string | null
  durationMs: number | null
  /** Wiki-relative path hints from the transcript. */
  artifactPaths: string[]
  outputPaths: string[]
}

export interface GroupChatRoundProjection {
  round: number
  /** Dispatch and presentation order within the round. */
  contributions: GroupChatContribution[]
}

type WikiPaths = Pick<GroupChatContribution, "artifactPaths" | "outputPaths">

/** Code spans, quoted paths and angle-bracket link targets can contain spaces.
 * Bare paths are tokens, e.g. `outputs/summary.md` in a sentence or a link. */
const PATH_TOKENS =
  /`([^`\r\n]+)`|<([^<>\r\n]+)>|"([^"\r\n]+)"|'([^'\r\n]+)'|[^\s`<>"'()[\]{}*,;!?，。；、！？：]+/g
const WIKI_DIR_SEGMENT = /(?:artifacts|outputs)[\\/]/
const WIKI_FILE = /^(artifacts|outputs)[\\/]/

function addWikiPaths(
  paths: WikiPaths,
  collabDir: string,
  ...texts: (string | null)[]
) {
  for (const text of texts) {
    if (!text || !WIKI_DIR_SEGMENT.test(text)) continue
    for (const [
      token,
      code,
      angle,
      doubleQuoted,
      singleQuoted,
    ] of text.matchAll(PATH_TOKENS)) {
      const candidate =
        code ??
        angle ??
        doubleQuoted ??
        singleQuoted ??
        token.replace(/\.+$/, "")
      if (!WIKI_DIR_SEGMENT.test(candidate)) continue
      const fileTarget = parseLocalFileTarget(
        WIKI_FILE.test(candidate) ? `./${candidate}` : candidate
      )
      const path = toFolderRelativePath(
        fileTarget?.path ?? candidate,
        collabDir
      ).replace(/^(?:\.\/)+/, "")
      if (!WIKI_FILE.test(path)) continue
      const segments = path.split("/")
      if (segments.some((segment) => !segment || /^\.+$/.test(segment)))
        continue
      const list =
        segments[0] === "artifacts" ? paths.artifactPaths : paths.outputPaths
      if (!list.includes(path)) list.push(path)
    }
  }
}

function* transcriptParts(
  parts: readonly AdaptedContentPart[]
): Iterable<AdaptedContentPart> {
  for (const part of parts) {
    if (part.type === "goal-run") yield* transcriptParts(part.items)
    else if (part.type === "delegation-status-group") yield* part.polls
    else yield part
  }
}

function* roleSections(text: string) {
  let section: {
    index: number
    header: RoundRoleHeader
    lines: string[]
  } | null = null
  let fence: string | undefined
  for (const [index, line] of text.split(/\r?\n/).entries()) {
    const delimiter = line.match(/^ {0,3}(`{3,}|~{3,})(.*)$/)
    if (delimiter) {
      if (!fence) fence = delimiter[1]
      else if (delimiter[1].startsWith(fence) && !delimiter[2].trim()) {
        fence = undefined
      }
    }
    const header =
      !fence && /^ {0,3}###[ \t]+\[Round[ \t]/.test(line)
        ? parseRoundRoleHeader(line)
        : null
    if (header) {
      if (section) yield section
      section = { header, index, lines: [] }
    } else {
      section?.lines.push(line)
    }
  }
  if (section) yield section
}

// Content-only ACP hosts drop structuredContent, retaining the broker's
// running acknowledgement sentence as the result text.
const DELEGATION_ACK = /^Delegation (?:successful|resumed)\. task_id=[\w-]+/

/** Project a room transcript oldest first. Polls and confirmed resumes attach
 * by broker task id, across message boundaries and batched status groups. */
export function extractRoundProjections(
  messages: readonly AdaptedMessage[],
  room: GroupChatRoom
): GroupChatRoundProjection[] {
  const rounds = new Map<number, GroupChatRoundProjection>()
  const byTask = new Map<
    string,
    { round: number; entry: GroupChatContribution; settled: boolean }
  >()
  const roster = new Map(
    [room.lead, ...room.members].map((member) => [member.id, member])
  )
  const turns = messages
    .filter(({ role }) => role === "assistant" || role === "tool")
    .map(({ id, role, content }) => ({
      id,
      role,
      parts: [...transcriptParts(content)],
    }))
  // Most result blocks are already paired by the message adapter. A result
  // stored in another message can still be joined by its original tool id.
  const detachedResults = new Map<
    string,
    Extract<AdaptedContentPart, { type: "tool-result" }>
  >()
  for (const { parts } of turns) {
    for (const part of parts) {
      if (part.type === "tool-result") {
        detachedResults.set(part.toolCallId, part)
      }
    }
  }
  const append = (round: number, entry: GroupChatContribution) => {
    let projection = rounds.get(round)
    if (!projection) {
      projection = { round, contributions: [] }
      rounds.set(round, projection)
    }
    projection.contributions.push(entry)
  }

  const recordDelegation = (
    part: AdaptedToolCallPart,
    resumedTaskId: string | null = null
  ) => {
    const prior = resumedTaskId ? byTask.get(resumedTaskId) : undefined
    if (resumedTaskId && !prior) return

    const input = prior ? null : parseInput(part.input)
    const meta = parseDelegationMeta(part.meta)
    const task = input?.task ?? meta?.task ?? prior?.entry.task ?? null
    const header = prior
      ? { round: prior.round, roleId: prior.entry.roleId }
      : (parseRoundRoleHeader(task ?? "") ??
        parseRoundRoleHeader(meta?.task ?? ""))
    if (!header) return

    const report = parseStatusReport(part.output, part.errorText)
    const outcome =
      parseToolOutput(part.errorText, true) ?? parseToolOutput(part.output)
    const taskId = resumedTaskId ?? delegateCallTaskId(part) ?? report.taskId
    let agentType =
      outcome?.agentType ??
      meta?.agentType ??
      (input?.assistantId == null && input?.botUid == null
        ? input?.agentType
        : null) ??
      prior?.entry.agentType ??
      null
    let roleId = header.roleId
    if (roleId === null && agentType !== null) {
      const matching = [...roster.values()].filter(
        (member) => member.agentType === agentType
      )
      if (matching.length === 1) roleId = matching[0].id
    }
    agentType ??=
      room.mode === "team"
        ? room.lead.agentType
        : roleId === null
          ? null
          : (roster.get(roleId)?.agentType ?? null)

    const acknowledged =
      report.status === "running" ||
      outcome?.kind === "ack" ||
      (report.status === null &&
        outcome?.kind === "outcome" &&
        outcome.errorCode === undefined &&
        !outcome.isError &&
        DELEGATION_ACK.test(outcome.text))

    const terminalMeta = meta !== null && meta.status !== "running"
    const ended = taskEnding(report)
    const state = toolStatusUnsettled(part.toolStatus)
      ? "input-available"
      : part.state
    const entry: GroupChatContribution = {
      id: part.toolCallId,
      source: "delegation",
      roleId,
      agentType,
      taskId,
      task,
      resultText: acknowledged
        ? null
        : ((ended ? report.text : null) ??
          (outcome?.kind === "outcome" ? outcome.text : null)),
      status: resolveDelegationStatus({
        binding: undefined,
        parsedMeta: meta?.status === "running" && ended ? null : meta,
        toolOutput: acknowledged
          ? { kind: "ack", childConversationId: report.childConversationId }
          : outcome,
        state,
        errorText: part.errorText,
        childAwaitingUser: !terminalMeta && report.blockedOn !== null,
        ended,
      }),
      errorCode:
        meta?.errorCode ?? outcome?.errorCode ?? ended?.errorCode ?? null,
      childConversationId:
        meta?.childConversationId ??
        outcome?.childConversationId ??
        report.childConversationId ??
        prior?.entry.childConversationId ??
        null,
      childConnectionId: meta?.childConnectionId ?? null,
      durationMs:
        meta?.durationMs ??
        report.durationMs ??
        part.agentStats?.total_duration_ms ??
        null,
      artifactPaths: [],
      outputPaths: [],
    }
    addWikiPaths(
      entry,
      room.collabDir,
      task,
      meta?.task ?? null,
      entry.resultText,
      report.text
    )
    append(header.round, entry)
    const settled =
      terminalMeta ||
      (!acknowledged && outcome?.kind === "outcome") ||
      (ended !== null && report.status !== "unknown")
    if (taskId) byTask.set(taskId, { round: header.round, entry, settled })
  }

  const applyPoll = (
    part: AdaptedToolCallPart,
    tool: "get_delegation_status" | "cancel_delegation"
  ) => {
    for (const row of buildDelegationTaskRows([part])) {
      const task = row.taskId ? byTask.get(row.taskId) : undefined
      if (!task) continue
      const { entry } = task
      const { report } = row
      entry.childConversationId ??= report.childConversationId
      entry.durationMs = report.durationMs ?? entry.durationMs
      addWikiPaths(entry, room.collabDir, ...row.results)

      const ended = taskEnding(report)
      // A restored terminal result can be newer than polls in its transcript.
      // A status snapshot or a lookup after eviction cannot reopen that run.
      if (task.settled && (!ended || report.status === "unknown")) continue
      if (report.status === "running") {
        entry.status = report.blockedOn ? "waiting" : "running"
      } else if (ended) {
        entry.status = ended.status
        entry.errorCode = ended.errorCode ?? null
        task.settled = report.status !== "unknown"
      } else if (
        report.text &&
        row.badge.status === "ok" &&
        !isUnsettledToolCall(part)
      ) {
        // A content-only poll may drop the structured terminal status.
        // A tool transport error alone gives no outcome for the child.
        let errorCode: "unknown" | "canceled" | null = null
        if (report.text.startsWith("Unknown task id —")) errorCode = "unknown"
        if (report.text.startsWith("canceled: ")) errorCode = "canceled"
        if (tool === "cancel_delegation" && !errorCode) continue
        entry.status = errorCode ? "err" : "ok"
        entry.errorCode = errorCode
        task.settled = errorCode !== "unknown"
      } else {
        continue
      }
      if (report.text && report.status !== "unknown") {
        entry.resultText = report.text
      }
    }
  }

  for (const { id, role, parts } of turns) {
    const texts: string[] = []
    for (const item of parts) {
      if (item.type === "text") texts.push(item.text)
      if (item.type !== "tool-call") continue
      const result = detachedResults.get(item.toolCallId)
      const part: AdaptedToolCallPart =
        item.output == null && result
          ? {
              ...item,
              output: result.output,
              state: result.state,
              errorText: result.errorText,
              toolStatus: null,
            }
          : item
      const name = normalizeToolName(part.toolName).toLowerCase()
      if (name === "get_delegation_status" || name === "cancel_delegation") {
        applyPoll(part, name)
      } else if (name === "resume_delegation") {
        const { detail: taskId } = parseCodegMcpToolCall({
          tool: name,
          ...part,
        })
        if (taskId && isAffirmedResume(part.output, part.errorText)) {
          recordDelegation(part, taskId)
        }
      } else if (
        name === "delegate_to_agent" ||
        isCodeModeDelegationCall(name, part.input) ||
        parseDelegationMeta(part.meta) !== null
      ) {
        recordDelegation(part)
      }
    }

    if (role !== "assistant" || room.mode !== "team") continue
    const text = texts.join("\n")
    if (!text.includes("[Round")) continue
    // Also read sections in rooms that have changed execution policy since
    // their earlier turns. The heading is the evidence for an in-session role.
    for (const { header, index, lines } of roleSections(text)) {
      const resultText = lines.join("\n").trim() || null
      const entry: GroupChatContribution = {
        id: `${id}:role:${index}`,
        source: "in_session",
        roleId: header.roleId,
        agentType: room.lead.agentType,
        status: resultText ? "ok" : "running",
        taskId: null,
        task: null,
        resultText,
        errorCode: null,
        childConversationId: null,
        childConnectionId: null,
        durationMs: null,
        artifactPaths: [],
        outputPaths: [],
      }
      addWikiPaths(entry, room.collabDir, resultText)
      append(header.round, entry)
    }
  }

  return [...rounds.values()].sort((a, b) => a.round - b.round)
}
