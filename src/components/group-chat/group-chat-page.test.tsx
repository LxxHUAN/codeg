import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"
import messages from "@/i18n/messages/zh-CN.json"
import type { EventEnvelope, GroupChatRoom } from "@/lib/types"
import type { ConversationTimelineTurn } from "@/stores/conversation-runtime-store"
import { GroupChatPage } from "./group-chat-page"

const mock = vi.hoisted(() => ({
  timeline: [] as ConversationTimelineTurn[],
  list: vi.fn(),
  wiki: vi.fn(),
  read: vi.fn(),
  teams: vi.fn(),
  createRoom: vi.fn(),
  deleteRoom: vi.fn(),
  sync: vi.fn(),
  update: vi.fn(),
  create: vi.fn(),
  chat: vi.fn(),
  history: vi.fn(),
  feedback: vi.fn(),
  actions: {
    connect: vi.fn(),
    sendPrompt: vi.fn(),
    cancel: vi.fn(),
    registerLiveSurfaceKeys: vi.fn(),
    registerLiveMessageSink: vi.fn(() => () => {}),
  },
  runtime: {
    refetchDetail: vi.fn(async () => {}),
    loadOlderTurnsThrough: vi.fn(),
    appendOptimisticTurn: vi.fn(),
    removeOptimisticTurn: vi.fn(),
    completeTurn: vi.fn(),
    syncTurnMetadata: vi.fn(),
  },
  connection: { status: "disconnected", connectionId: "acp-7" },
  event: vi.fn<(event: EventEnvelope) => void>() as (
    event: EventEnvelope
  ) => void,
}))
vi.mock("@/lib/api", () => ({
  groupChatListRooms: mock.list,
  groupChatListWiki: mock.wiki,
  groupChatReadWikiFile: mock.read,
  groupChatListWorkbuddyTeams: mock.teams,
  groupChatCreateRoom: mock.createRoom,
  groupChatDeleteRoom: mock.deleteRoom,
  groupChatSyncTask: mock.sync,
  groupChatUpdateRoom: mock.update,
  createConversation: mock.create,
  createChatConversation: mock.chat,
  getFolderConversation: mock.history,
  submitSessionFeedback: mock.feedback,
}))
vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpActions: () => mock.actions,
  useConnectionStore: () => ({ getConnection: () => mock.connection }),
  useAcpEvent: (cb: typeof mock.event) => {
    mock.event = cb
  },
}))
vi.mock("@/components/message/live-transcript-view", () => ({
  useConnectionStateById: () => mock.connection,
}))
vi.mock("@/components/message/message-list-view", () => ({
  MessageListView: ({ conversationId }: { conversationId: number }) => (
    <div>Transcript {conversationId}</div>
  ),
}))
vi.mock("@/components/chat/connection-blocking-prompts", () => ({
  ConnectionBlockingPrompts: () => null,
}))
vi.mock("@/components/message/sub-agent-session-dialog", () => ({
  SubAgentSessionDialog: () => null,
}))
vi.mock("@/hooks/use-conversation-detail", () => ({
  useConversationDetail: () => ({ loading: false }),
}))
vi.mock("@/stores/conversation-runtime-store", () => ({
  useConversationRuntimeStore: () => mock.timeline,
  useConversationRuntimeActions: () => mock.runtime,
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({ agents: [] }),
}))
vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: () => [],
}))
vi.mock("@/lib/browser/use-page-handoff-name", () => ({
  usePageHandoffName: () => () => "",
}))
vi.mock("@/lib/group-chat-prompt", async (importOriginal) => {
  const actual =
    await importOriginal<typeof import("@/lib/group-chat-prompt")>()
  return {
    ...actual,
    buildGroupChatOrchestrationPrompt: vi.fn(
      actual.buildGroupChatOrchestrationPrompt
    ),
  }
})
import {
  buildGroupChatOrchestrationPrompt,
  buildConvergeNowFeedback,
} from "@/lib/group-chat-prompt"

const room: GroupChatRoom = {
  id: "engineering",
  title: "Engineering",
  lead: {
    id: "lead",
    role: "lead",
    name: "Lead",
    short: "L",
    agentType: "codex",
    color: "gray",
    strengths: [],
  },
  members: [
    {
      id: "review",
      role: "review",
      name: "Reviewer",
      short: "R",
      agentType: "claude_code",
      color: "gray",
      strengths: [],
    },
  ],
  folderId: 2,
  workspacePath: "D:/project",
  mode: "group",
  maxRounds: 4,
  singleExecPolicy: "hybrid",
  collabDir: "D:/project/wiki",
  createdAt: "",
  updatedAt: "",
}
function mount() {
  return render(
    <NextIntlClientProvider locale="zh-CN" messages={messages} timeZone="UTC">
      <GroupChatPage />
    </NextIntlClientProvider>
  )
}
beforeEach(() => {
  vi.clearAllMocks()
  mock.timeline = []
  mock.list.mockResolvedValue([room])
  mock.wiki.mockResolvedValue([])
  mock.connection.status = "disconnected"
  mock.actions.connect.mockImplementation(async () => {
    mock.connection.status = "connected"
  })
  mock.actions.sendPrompt.mockResolvedValue(true)
  mock.create.mockResolvedValue(17)
  mock.chat.mockResolvedValue({
    conversationId: 17,
    folderId: 8,
    folder: { path: "D:/scratch" },
  })
  mock.update.mockResolvedValue({ ...room, conversationId: 17 })
  mock.history.mockResolvedValue({
    summary: { folder_id: 2, external_id: "existing", message_count: 2 },
    turns: [{}],
  })
})
describe("group chat workbench", () => {
  it("switches rooms and reads HTML from the selected Wiki with an empty sandbox", async () => {
    const other = { ...room, id: "other", title: "Design" }
    mock.list.mockResolvedValue([room, other])
    const path = "outputs/report.html"
    mock.wiki.mockImplementation(async (id) =>
      id === other.id ? [{ folder: "outputs", relativePath: path }] : []
    )
    mock.read.mockResolvedValue({
      relativePath: path,
      content: "<h1>Report</h1>",
      truncated: true,
    })
    mount()
    await screen.findByRole("heading", { name: room.title })
    fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
    fireEvent.click(await screen.findByRole("button", { name: path }))
    expect(await screen.findByText("<h1>Report</h1>")).toBeInTheDocument()
    expect(mock.read).toHaveBeenCalledWith(other.id, path)
    fireEvent.click(screen.getByRole("button", { name: "预览" }))
    expect(screen.getByTitle(path)).toHaveAttribute("sandbox", "")
    expect(screen.getByTitle(path)).toHaveAttribute(
      "srcdoc",
      expect.stringContaining("<h1>Report")
    )
    fireEvent.click(screen.getByRole("button", { name: "代码" }))
    expect(screen.queryByTitle(path)).toBeNull()
  })
  it("deletes only the confirmed room and selects the remaining room", async () => {
    mock.list.mockResolvedValue([
      room,
      { ...room, id: "other", title: "Design" },
    ])
    mount()
    fireEvent.click(
      await screen.findByRole("button", { name: "删除 Engineering" })
    )
    const dialog = within(screen.getByRole("dialog"))
    expect(mock.deleteRoom).not.toHaveBeenCalled()
    fireEvent.click(dialog.getByRole("button", { name: "删除" }))
    expect(
      await screen.findByRole("heading", { name: "Design" })
    ).toBeInTheDocument()
    expect(mock.deleteRoom).toHaveBeenCalledWith(room.id)
  })
  it("switches automatically to the WorkBuddy team and selects the created room", async () => {
    mock.teams.mockResolvedValue([
      {
        id: "fullstack",
        name: "全栈工程研发专家团",
        lead: room.lead,
        members: room.members,
      },
    ])
    mock.createRoom.mockResolvedValue({
      ...room,
      id: "new",
      title: "Design review",
      mode: "team",
    })
    mount()
    await screen.findByRole("heading", { name: room.title })
    fireEvent.click(screen.getByRole("button", { name: "新建房间" }))
    const dialog = within(screen.getByRole("dialog"))
    expect(dialog.getByText("多 Agent 群聊模式")).toBeInTheDocument()
    fireEvent.click(dialog.getByRole("checkbox", { name: /Claude/i }))
    expect(
      await dialog.findByRole("option", { name: "全栈工程研发专家团" })
    ).toBeInTheDocument()
    expect(dialog.getByText(/避免并发写锁/)).toBeInTheDocument()
    fireEvent.change(dialog.getByRole("textbox"), {
      target: { value: "Design review" },
    })
    fireEvent.click(
      dialog.getByRole("button", { name: messages.Folder.common.create })
    )
    expect(
      await screen.findByRole("heading", { name: "Design review" })
    ).toBeInTheDocument()
    expect(mock.createRoom).toHaveBeenCalledWith(
      expect.objectContaining({
        mode: "team",
        workbuddyTeamId: "fullstack",
        maxRounds: 4,
        members: [{ ...room.members[0], agentType: "codex" }],
      })
    )
  })
  it.each([true, false])(
    "binds, syncs, and sends a first turn (workspace %s)",
    async (bound) => {
      const current = bound
        ? room
        : { ...room, folderId: null, workspacePath: null }
      mock.list.mockResolvedValue([current])
      mock.update.mockResolvedValue({ ...current, conversationId: 17 })
      mount()
      fireEvent.click(await screen.findByRole("button", { name: "@Reviewer" }))
      const input = screen.getByRole("textbox")
      fireEvent.change(input, { target: { value: "@Reviewer check" } })
      fireEvent.click(screen.getByRole("button", { name: "发送" }))
      await waitFor(() =>
        expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
      )
      expect(bound ? mock.create : mock.chat).toHaveBeenCalledTimes(1)
      expect(mock.update).toHaveBeenCalledWith(room.id, { conversationId: 17 })
      expect(mock.actions.connect).toHaveBeenCalledWith(
        "group-chat:engineering",
        "codex",
        bound ? "D:/project" : "D:/scratch",
        undefined,
        17
      )
      expect(mock.sync).toHaveBeenCalledWith({
        roomId: room.id,
        userQuery: "@Reviewer check",
      })
      expect(buildGroupChatOrchestrationPrompt).toHaveBeenCalledWith(
        current,
        "@Reviewer check",
        { isFirstTurn: true, mentionMemberIds: ["review"] }
      )
      expect(mock.actions.sendPrompt.mock.calls[0][1][0].text).toContain(
        "## 协作规则"
      )
      expect(mock.sync.mock.invocationCallOrder[0]).toBeLessThan(
        mock.actions.sendPrompt.mock.invocationCallOrder[0]
      )
      expect(screen.getByText("Transcript 17")).toBeInTheDocument()
      fireEvent.change(input, { target: { value: "continue" } })
      fireEvent.click(screen.getByRole("button", { name: "发送" }))
      await waitFor(() =>
        expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
      )
      expect(mock.update).toHaveBeenCalledTimes(1)
      expect(buildGroupChatOrchestrationPrompt).toHaveBeenLastCalledWith(
        expect.anything(),
        "continue",
        { isFirstTurn: false, mentionMemberIds: [] }
      )
    }
  )
  it("projects real SOP headings and opens their output from the round strip", async () => {
    mock.list.mockResolvedValue([{ ...room, mode: "team", conversationId: 17 }])
    mock.timeline = [
      {
        key: "turn",
        phase: "persisted",
        turn: {
          id: "turn",
          role: "assistant",
          timestamp: "2026-11-29T00:00:00Z",
          blocks: [
            {
              type: "text",
              text: "### [Round #2 | Role: review]\nReview complete. `outputs/report.md`",
            },
          ],
        },
      },
    ]
    mock.read.mockResolvedValue({
      relativePath: "outputs/report.md",
      content: "Final report",
      truncated: false,
    })
    mount()
    fireEvent.click(
      await screen.findByRole("button", {
        name: /idle Reviewer|completed Reviewer/,
      })
    )
    expect(screen.getByText(/Review complete/)).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: /主理人 · Lead/ }))
    expect(screen.getByText("Transcript 17")).toBeInTheDocument()
    fireEvent.click(screen.getByText(/^轮次 ·/))
    fireEvent.click(screen.getByText("outputs/report.md"))
    expect(await screen.findByText("Final report")).toBeInTheDocument()
  })
  it("keeps the draft and retries the original binding after a write failure", async () => {
    mock.update.mockRejectedValueOnce(new Error("binding failed"))
    mount()
    const input = await screen.findByRole("textbox")
    fireEvent.change(input, { target: { value: "review" } })
    fireEvent.click(screen.getByRole("button", { name: "发送" }))
    expect(await screen.findByRole("alert")).toHaveTextContent("binding failed")
    expect(input).toHaveValue("review")
    expect(mock.sync).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole("button", { name: "发送" }))
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    expect(mock.create).toHaveBeenCalledTimes(1)
    expect(mock.update).toHaveBeenCalledTimes(2)
  })
  it("resumes the stored session and keeps feedback pending until consumed and the turn completes", async () => {
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    mock.actions.connect.mockImplementation(async () => {
      mock.connection.status = "prompting"
    })
    mock.feedback.mockResolvedValue({ id: "note", status: "pending" })
    mount()
    fireEvent.click(await screen.findByRole("button", { name: "立即收束" }))
    expect(mock.actions.connect).toHaveBeenCalledWith(
      "group-chat:engineering",
      "codex",
      room.workspacePath,
      "existing",
      17
    )
    expect(mock.feedback).toHaveBeenCalledWith(
      "acp-7",
      buildConvergeNowFeedback(room)
    )
    expect(await screen.findByText(/待主 Agent 读取/)).toBeInTheDocument()
    expect(screen.queryByText("已收束")).toBeNull()
    act(() =>
      mock.event({
        type: "feedback_consumed",
        ids: ["note"],
        seq: 1,
        connection_id: "acp-7",
        delivered_at: "now",
      })
    )
    expect(screen.getByRole("status")).toHaveTextContent(
      messages.LiveFeedback.delivered
    )
    const before = mock.wiki.mock.calls.length
    act(() =>
      mock.event({
        type: "turn_complete",
        session_id: "existing",
        stop_reason: "end_turn",
        seq: 2,
        connection_id: "acp-7",
      })
    )
    expect(screen.getByRole("status")).toHaveTextContent("已收束")
    expect(mock.wiki.mock.calls.length).toBe(before + 1)
  })
})
