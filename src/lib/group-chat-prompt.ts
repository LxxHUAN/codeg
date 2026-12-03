import type {
  AdaptedContentPart,
  AdaptedMessage,
  AdaptedToolCallPart,
} from "@/lib/adapters/ai-elements-adapter"
import { parseCodegMcpToolCall } from "@/lib/codeg-mcp-tool"
import { getAgentLabel } from "@/lib/custom-agents"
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
import { canStartMentionAt } from "@/lib/mention-prefix"
import { joinFsPath } from "@/lib/path-utils"
import { tokenizeReferenceLinks } from "@/lib/reference-link"
import {
  isUnsettledToolCall,
  toolStatusUnsettled,
} from "@/lib/tool-call-lifecycle"
import { normalizeToolName } from "@/lib/tool-call-normalization"
import type {
  AgentType,
  GroupChatMode,
  GroupChatRoom,
  GroupMemberSpec,
} from "@/lib/types"

export const UNSUPPORTED_GROUP_LEAD_AGENTS = new Set<string>([
  "open_claw",
  "pi",
  "cline",
])

export function isSupportedGroupLeadAgent(agentType: AgentType): boolean {
  return !UNSUPPORTED_GROUP_LEAD_AGENTS.has(agentType)
}

export const SINGLE_WRITER_LOCK_AGENTS = new Set<string>(["codex"])

export function resolveEffectiveSinglePolicy(room: {
  singleExecPolicy: GroupChatRoom["singleExecPolicy"]
  lead: Pick<GroupMemberSpec, "agentType">
}): "sub_acp" | "in_session" {
  if (!isSupportedGroupLeadAgent(room.lead.agentType)) return "in_session"
  if (room.singleExecPolicy !== "hybrid") return room.singleExecPolicy
  return SINGLE_WRITER_LOCK_AGENTS.has(room.lead.agentType)
    ? "in_session"
    : "sub_acp"
}

type MemberProfile = { strengths: string[]; persona: string }

const leadProfile: MemberProfile = {
  strengths: ["任务拆解", "分工统筹", "证据验收"],
  persona:
    "沉稳客观的房间主持人，先明确目标与分工，按需调度成员，回收证据并汇总最终结论与未决项。",
}

const genericProfile: MemberProfile = {
  strengths: ["独立分析", "资料核验", "结果复核"],
  persona: "务实的协作者，按分工独立核验材料，提交可复查的结论和未决问题。",
}

const agentProfiles = new Map<AgentType, MemberProfile>([
  [
    "codex",
    {
      strengths: ["代码实现", "故障定位", "回归验证"],
      persona:
        "注重可复现结果的工程师，沿调用链排查问题，用代码和测试交付证据。",
    },
  ],
  [
    "claude_code",
    {
      strengths: ["架构评审", "复杂代码分析", "边界梳理"],
      persona:
        "善于梳理复杂上下文的架构评审者，优先找出契约、边界条件和维护风险。",
    },
  ],
  [
    "gemini",
    {
      strengths: ["长文档梳理", "跨来源比对", "方案比较"],
      persona:
        "重视来源和覆盖范围的研究员，核对长文档与多方材料，指出一致处和分歧。",
    },
  ],
  [
    "antigravity",
    {
      strengths: ["交互验证", "前端排查", "场景复核"],
      persona:
        "关注实际操作路径的验证者，按场景核对界面状态、交互结果和异常分支。",
    },
  ],
  [
    "open_code",
    {
      strengths: ["仓库导航", "实现对照", "可维护性评审"],
      persona:
        "重视项目惯例的代码审查者，定位既有实现并核对改动的兼容性与维护成本。",
    },
  ],
])

export function getDefaultMemberProfile(
  agentType: AgentType,
  isLead: boolean
): MemberProfile {
  const profile = isLead
    ? leadProfile
    : (agentProfiles.get(agentType) ?? genericProfile)
  return { ...profile, strengths: [...profile.strengths] }
}

export function createDefaultMemberSpec(
  agentType: AgentType,
  isLead: boolean
): GroupMemberSpec {
  const name = getAgentLabel(agentType)
  return {
    id: agentType,
    name,
    agentType,
    role: name,
    color: "neutral",
    short: name.slice(0, 1),
    ...getDefaultMemberProfile(agentType, isLead),
  }
}

function roundBudget(maxRounds: number): string {
  return `- 本次请求的软预算上限为 ${maxRounds} 轮。达成目标、用完轮次预算或收到用户「立即收束」反馈时，停止新派发和新阶段，基于已回收的证据输出结论、产物路径和未完成事项。`
}

export function getDefaultGroupChatCollabRules(
  mode: GroupChatMode,
  effectiveSinglePolicy: ReturnType<typeof resolveEffectiveSinglePolicy>,
  maxRounds: number
): string {
  const execution =
    mode === "group"
      ? "- 按实际 Agent 的职责安排独立子任务，回收后集中比较结论。"
      : effectiveSinglePolicy === "in_session"
        ? "- 按 WorkBuddy SOP 在主会话内分阶段扮演各角色。依次拆解任务、执行或独立评审、回收结果并收束，使用角色卡规定的职责。同轮角色先分别形成判断，再集中比较。每轮结束更新协作 Wiki。"
        : "- 使用主理人的 Agent 分别派发专家子任务，附上每位专家的角色卡，回收后集中比较结论。"
  return [
    "- 同轮并发成员默认盲评隔离。各成员独立工作，回收前禁止分享同轮其他成员的任务结果。",
    "- 跨轮接力仅传 task.md、index.md 和上游已完成的 outputs/ 或 artifacts/ 文件路径。下游按需读取，禁止拼接或重复复述全文。",
    execution,
    "- 每轮回收后，由主理人统一更新 index.md，并为每位有产出的成员落盘 artifacts/r{N}-{member_id}.md。",
    "- HTML、契约和报告等独立实体产物写入 outputs/。仓库源码在原处修改，仅在 index.md 登记路径指针，禁止拷贝源码。",
    roundBudget(maxRounds),
  ].join("\n")
}

function memberPrompt(
  member: GroupMemberSpec,
  includeRoleCard: boolean
): string {
  const strengths = member.strengths.join("、") || "未填写"
  const persona = member.persona?.trim() || "未填写"
  const profile = `- ${member.name}（${member.id}） · ${member.role} · ${member.agentType} · 专长 ${strengths} · 人设 ${persona}`
  const roleCard = includeRoleCard && member.promptMd?.trim()
  return roleCard ? `${profile}\n  角色卡\n${roleCard}` : profile
}

const BARE_MENTION_END =
  /^(?:$|\s|[，。！？、；：）】》」』]|[,.!?;:)\]}](?:\s|$))/u

export function resolveGroupChatMentions(
  text: string,
  members: readonly GroupMemberSpec[],
  selectedMemberIds: string[],
  leadName?: string
): { memberIds: string[]; ambiguous: boolean } {
  // A picked chip already consumed its trigger. Even if its ID has since been
  // removed, admission is by ID and must never substitute a name from the text.
  if (selectedMemberIds.length > 0)
    return { memberIds: selectedMemberIds, ambiguous: false }
  if (!text.includes("@")) return { memberIds: [], ambiguous: false }

  const membersByName = new Map<string, string[]>()
  for (const { name, id } of members) {
    if (!name) continue
    const ids = membersByName.get(name)
    if (ids) ids.push(id)
    else membersByName.set(name, [id])
  }
  const names = [...membersByName.keys()]
    .sort((a, b) => b.length - a.length)
    .map((name) => name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"))
  if (names.length === 0) return { memberIds: [], ambiguous: false }

  const mentions = new RegExp("@(" + names.join("|") + ")", "gu")
  const memberIds = new Set<string>()
  let ambiguous = false
  let offset = 0
  for (const token of tokenizeReferenceLinks(text)) {
    if (token.type === "link") {
      offset += token.raw.length
      continue
    }
    for (const match of token.value.matchAll(mentions)) {
      const start = offset + match.index
      if (
        !canStartMentionAt(text, start) ||
        !BARE_MENTION_END.test(text.slice(start + match[0].length))
      )
        continue
      const ids = membersByName.get(match[1])
      if (ids?.length === 1 && match[1] !== leadName) memberIds.add(ids[0])
      else ambiguous = true
    }
    offset += token.value.length
  }
  return { memberIds: [...memberIds], ambiguous }
}

export function buildGroupChatInternalContext(
  room: GroupChatRoom,
  options: { isFirstTurn?: boolean; mentionMemberIds?: readonly string[] } = {}
): string {
  const isTeam = room.mode === "team"
  const effectivePolicy = resolveEffectiveSinglePolicy(room)
  const inSession = isTeam && effectivePolicy === "in_session"
  const roster = [room.lead, ...room.members]
  const mentioned = [...new Set(options.mentionMemberIds)].map((id) => {
    const member = roster.find((entry) => entry.id === id)
    return member ? `@${member.name}（${id}）` : `@${id}（成员不可用）`
  })
  const mentionRule = mentioned.length
    ? `【强制点名约束】用户本次明确 @ 了 ${mentioned.join("、")}。主理人必须向这些被点名成员派发任务并回收其结论，在最终答复中清晰呈现每位被点名成员的观点与依据；若某被点名成员不可用或执行失败，必须明确向用户说明原因。${inSession ? "每位被点名成员必须在主会话内有独立的角色执行阶段。" : ""}`
    : "用户未点名时，由主理人根据任务和各成员的专长、人设按需决定分工与派发，只安排任务所需的成员参与。"
  const wikiFile = (path: string) => joinFsPath(room.collabDir, path)
  const protocol = inSession
    ? [
        "- 每个角色段落使用三级标题 ### [Round #N | Role: <member_id>]。标题下先用 1~2 句给出核心结论，再列证据、细节和产物路径。",
        "- 在主会话内执行各角色阶段，按其专长、人设与角色卡开展工作。",
      ]
    : [
        "- 根据角色职责调用 delegate_to_agent。把 [Round #N | Role: <member_id>] 固定放在 task 首行，以实际轮次和成员 ID 替换占位符。",
        isTeam
          ? `- 每次派发的 agent_type 使用 ${room.lead.agentType}，并在 task 中附上对应专家的角色卡。`
          : "- 每次派发的 agent_type 使用该成员清单中的 agentType。",
        "- 主理人派发子任务时，必须把该成员配置的专长与人设带入任务说明。",
        "- 要求子 Agent 先用 1~2 句给出核心结论，再列证据、细节和产物路径。用 get_delegation_status 的 task_ids 回收派发结果。",
      ]
  const customRules = room.collabRules?.trim()

  return [
    `# ${isTeam ? "单 Agent 专家团" : "多 Agent 群聊"} · ${room.title}`,
    "",
    "## 你的身份",
    "你是本房间的主理人，负责分工、回收结果、维护协作 Wiki 和汇总答复。",
    memberPrompt(room.lead, isTeam),
    "",
    "## 成员清单",
    ...room.members.map((member) => memberPrompt(member, isTeam)),
    "",
    "## 响应规则",
    mentionRule,
    "定向点名以此处列出的成员 ID 为准，正文中的其他 @ 字样按普通文本理解。",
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
    "## 编排协议",
    "点名约束、Wiki 路径及以下编排格式始终生效。",
    ...protocol,
    ...(customRules ? [roundBudget(room.maxRounds)] : []),
    "",
    "## 协作规则",
    customRules ||
      getDefaultGroupChatCollabRules(
        room.mode,
        effectivePolicy,
        room.maxRounds
      ),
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

type DetachedResult = Extract<AdaptedContentPart, { type: "tool-result" }>
type ProjectionRoom = Pick<
  GroupChatRoom,
  "id" | "mode" | "lead" | "members" | "collabDir"
>

function projectionParts(message: AdaptedMessage): AdaptedContentPart[] {
  return message.role === "assistant" || message.role === "tool"
    ? [...transcriptParts(message.content)]
    : []
}

/** A fold over the transcript. Each operation can be rewound so that a live
 * replacement never mutates a snapshot already handed to React. */
function createRoundProjection(room: ProjectionRoom) {
  const rounds = new Map<number, GroupChatContribution[]>()
  const byTask = new Map<
    string,
    {
      round: number
      index: number
      entry: GroupChatContribution
      settled: boolean
    }
  >()
  const roster = new Map(
    [room.lead, ...room.members].map((member) => [member.id, member])
  )
  const undo: (() => void)[] = []
  const dirty = new Set<number>()
  const publishedRounds = new Map<number, GroupChatRoundProjection>()
  let published: GroupChatRoundProjection[] = []

  const append = (round: number, entry: GroupChatContribution) => {
    let contributions = rounds.get(round)
    if (!contributions) {
      contributions = []
      rounds.set(round, contributions)
    }
    const index = contributions.length
    contributions.push(entry)
    dirty.add(round)
    undo.push(() => {
      contributions.pop()
      if (!contributions.length) rounds.delete(round)
      dirty.add(round)
    })
    return index
  }

  function setTask(
    id: string,
    task: NonNullable<ReturnType<typeof byTask.get>>
  ) {
    const previous = byTask.get(id)
    undo.push(() => {
      if (previous) byTask.set(id, previous)
      else byTask.delete(id)
    })
    byTask.set(id, task)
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
    const index = append(header.round, entry)
    const settled =
      terminalMeta ||
      (!acknowledged && outcome?.kind === "outcome") ||
      (ended !== null && report.status !== "unknown")
    if (taskId) setTask(taskId, { round: header.round, index, entry, settled })
  }

  const applyPoll = (
    part: AdaptedToolCallPart,
    tool: "get_delegation_status" | "cancel_delegation"
  ) => {
    for (const row of buildDelegationTaskRows([part])) {
      if (!row.taskId) continue
      const task = byTask.get(row.taskId)
      if (!task) continue
      const { round, index, entry: previous } = task
      const entry = {
        ...previous,
        artifactPaths: [...previous.artifactPaths],
        outputPaths: [...previous.outputPaths],
      }
      const { report } = row
      entry.childConversationId ??= report.childConversationId
      entry.durationMs = report.durationMs ?? entry.durationMs
      addWikiPaths(entry, room.collabDir, ...row.results)

      const settled = applyPollOutcome(entry, task.settled, row, part, tool)
      const contributions = rounds.get(round)!
      contributions[index] = entry
      dirty.add(round)
      undo.push(() => {
        contributions[index] = previous
        dirty.add(round)
      })
      setTask(row.taskId, { round, index, entry, settled })
    }
  }

  function apply(
    { id, role }: AdaptedMessage,
    parts: readonly AdaptedContentPart[],
    detachedResult: (id: string) => DetachedResult | undefined
  ) {
    const texts: string[] = []
    for (const item of parts) {
      if (item.type === "text") texts.push(item.text)
      if (item.type !== "tool-call") continue
      const result = detachedResult(item.toolCallId)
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

    if (role !== "assistant" || room.mode !== "team") return
    const text = texts.join("\n")
    if (!text.includes("[Round")) return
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

  return {
    apply,
    mark: () => undo.length,
    rewind(mark: number) {
      while (undo.length > mark) undo.pop()!()
    },
    read() {
      if (!dirty.size) return published
      for (const round of dirty) {
        const contributions = rounds.get(round)
        if (contributions) {
          publishedRounds.set(round, {
            round,
            contributions: [...contributions],
          })
        } else {
          publishedRounds.delete(round)
        }
      }
      dirty.clear()
      published = [...publishedRounds.values()].sort(
        (a, b) => a.round - b.round
      )
      return published
    },
  }
}

function applyPollOutcome(
  entry: GroupChatContribution,
  settled: boolean,
  { report, badge }: ReturnType<typeof buildDelegationTaskRows>[number],
  part: AdaptedToolCallPart,
  tool: "get_delegation_status" | "cancel_delegation"
): boolean {
  const ended = taskEnding(report)
  // A restored terminal result can be newer than polls in its transcript.
  // A status snapshot or a lookup after eviction cannot reopen that run.
  if (settled && (!ended || report.status === "unknown")) return settled
  if (report.status === "running") {
    entry.status = report.blockedOn ? "waiting" : "running"
  } else if (ended) {
    entry.status = ended.status
    entry.errorCode = ended.errorCode ?? null
    settled = report.status !== "unknown"
  } else if (
    report.text &&
    badge.status === "ok" &&
    !isUnsettledToolCall(part)
  ) {
    // Content-only polls may lack a structured status. A tool transport
    // error alone gives no outcome for the child.
    let errorCode: "unknown" | "canceled" | null = null
    if (report.text.startsWith("Unknown task id —")) errorCode = "unknown"
    if (report.text.startsWith("canceled: ")) errorCode = "canceled"
    if (tool === "cancel_delegation" && !errorCode) return settled
    entry.status = errorCode ? "err" : "ok"
    entry.errorCode = errorCode
    settled = errorCode !== "unknown"
  } else {
    return settled
  }
  if (report.text && report.status !== "unknown") entry.resultText = report.text
  return settled
}

/** Project a room transcript oldest first. Polls and confirmed resumes attach
 * by broker task id, across message boundaries and batched status groups. */
export function extractRoundProjections(
  messages: readonly AdaptedMessage[],
  room: GroupChatRoom
): GroupChatRoundProjection[] {
  const turns = messages.map(projectionParts)
  const results = new Map<string, DetachedResult>()
  for (const parts of turns) {
    for (const part of parts) {
      if (part.type === "tool-result") results.set(part.toolCallId, part)
    }
  }
  const projection = createRoundProjection(room)
  for (const [index, message] of messages.entries()) {
    projection.apply(message, turns[index], (id) => results.get(id))
  }
  return projection.read()
}

interface CachedRoundTurn {
  message: AdaptedMessage
  parts: AdaptedContentPart[]
  mark: number
}

function sameDetachedResult(
  a: DetachedResult | undefined,
  b: DetachedResult | undefined
) {
  return (
    a?.output === b?.output &&
    a?.state === b?.state &&
    a?.errorText === b?.errorText
  )
}

/** Keep the projected prefix and replay from the first changed message.
 * An unpaired result can arrive after its tool call. Winner changes in that
 * index rewind as far as the first call that uses it, including later polls
 * and resumes, so the resulting chronology matches a full replay. */
export function createRoundProjectionCache() {
  const history: CachedRoundTurn[] = []
  const results = new Map<string, DetachedResult[]>()
  const firstUnpairedCall = new Map<string, number>()
  let room: ProjectionRoom | undefined
  let projection: ReturnType<typeof createRoundProjection>
  const detachedResult = (id: string) => {
    const stack = results.get(id)
    return stack?.[stack.length - 1]
  }

  return {
    project(messages: readonly AdaptedMessage[], nextRoom: ProjectionRoom) {
      if (
        room?.id !== nextRoom.id ||
        room.mode !== nextRoom.mode ||
        room.lead !== nextRoom.lead ||
        room.members !== nextRoom.members ||
        room.collabDir !== nextRoom.collabDir
      ) {
        room = nextRoom
        projection = createRoundProjection(nextRoom)
        history.length = 0
        results.clear()
        firstUnpairedCall.clear()
      }
      let first = 0
      while (
        first < history.length &&
        history[first].message === messages[first]
      ) {
        first++
      }
      const mark = history[first]?.mark ?? projection.mark()
      const previousResults = new Map<string, DetachedResult | undefined>()
      const remember = (id: string) => {
        if (!previousResults.has(id))
          previousResults.set(id, detachedResult(id))
      }
      for (let i = history.length - 1; i >= first; i--) {
        for (const part of history[i].parts) {
          if (part.type === "tool-result") {
            const id = part.toolCallId
            remember(id)
            const stack = results.get(id)!
            stack.pop()
            if (!stack.length) results.delete(id)
          } else if (
            part.type === "tool-call" &&
            firstUnpairedCall.get(part.toolCallId) === i
          ) {
            firstUnpairedCall.delete(part.toolCallId)
          }
        }
      }
      history.length = first
      for (let i = first; i < messages.length; i++) {
        const message = messages[i]
        const parts = projectionParts(message)
        for (const part of parts) {
          if (part.type === "tool-result") {
            const id = part.toolCallId
            remember(id)
            const stack = results.get(id)
            if (stack) stack.push(part)
            else results.set(id, [part])
          } else if (
            part.type === "tool-call" &&
            part.output == null &&
            !firstUnpairedCall.has(part.toolCallId)
          ) {
            firstUnpairedCall.set(part.toolCallId, i)
          }
        }
        history.push({ message, parts, mark: 0 })
      }

      let replay = first
      for (const [id, before] of previousResults) {
        const call = firstUnpairedCall.get(id)
        if (
          call !== undefined &&
          !sameDetachedResult(before, detachedResult(id))
        ) {
          replay = Math.min(replay, call)
        }
      }
      projection.rewind(replay === first ? mark : history[replay].mark)
      for (let i = replay; i < history.length; i++) {
        const turn = history[i]
        turn.mark = projection.mark()
        projection.apply(turn.message, turn.parts, detachedResult)
      }
      return projection.read()
    },
  }
}
