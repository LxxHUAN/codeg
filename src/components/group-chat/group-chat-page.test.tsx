import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { useEffect, useSyncExternalStore } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import type {
  AcpActionsValue,
  ConnectErrorInfo,
  ConnectPendingInfo,
  ConnectionState,
  LiveMessage,
  LiveMessageSink,
} from "@/contexts/acp-connections-context"
import messages from "@/i18n/messages/zh-CN.json"
import { clearMessageInputDraft } from "@/lib/message-input-draft"
import type {
  DbConversationDetail,
  EventEnvelope,
  GroupChatRoom,
  GroupChatRunSnapshot,
  GroupChatSendReceipt,
  MessageTurn,
} from "@/lib/types"
import {
  getTimelineTurns,
  releaseRuntimeSession,
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { GroupChatPage } from "./group-chat-page"

const mock = vi.hoisted(() => ({
  list: vi.fn(),
  wiki: vi.fn(),
  read: vi.fn(),
  teams: vi.fn(),
  createRoom: vi.fn(),
  deleteRoom: vi.fn(),
  sync: vi.fn(),
  bind: vi.fn(),
  existingBinding: vi.fn(),
  getFolder: vi.fn(),
  receipt: vi.fn(),
  receiptStatus: "received" as GroupChatSendReceipt["status"],
  renderOptimistic: false,
  snapshot: vi.fn(),
  delegation: vi.fn(),
  update: vi.fn(),
  rebind: vi.fn(),
  getRoomRun: vi.fn(),
  collect: vi.fn(),
  stopRound: vi.fn(),
  runListeners: new Set<(event: { roomId: string }) => void>(),
  roomsChanged: new Set<() => void>(),
  transportReady: new Set<() => void>(),
  searchFiles: vi.fn<typeof import("@/lib/api").searchWorkspaceFiles>(),
  fetchFolders: vi.fn(),
  create: vi.fn(),
  chat: vi.fn(),
  history: vi.fn(),
  feedback: vi.fn(),
  settings: vi.fn(),
  actions: {
    connect: vi.fn<AcpActionsValue["connect"]>(),
    sendPrompt: vi.fn<AcpActionsValue["sendPrompt"]>(),
    disconnect: vi.fn<AcpActionsValue["disconnect"]>(),
    cancel: vi.fn(),
    registerLiveSurfaceKeys: vi.fn(),
    registerLiveMessageSink:
      vi.fn<AcpActionsValue["registerLiveMessageSink"]>(),
    registerSessionFailureActions:
      vi.fn<AcpActionsValue["registerSessionFailureActions"]>(),
    dismissSessionFailures: vi.fn(),
    clearAcpLoadError: vi.fn<AcpActionsValue["clearAcpLoadError"]>(),
    getReconnectInfo: vi.fn<AcpActionsValue["getReconnectInfo"]>(),
    reconnect: vi.fn<AcpActionsValue["reconnect"]>(),
  },
  connections: new Map<string, ConnectionState>(),
  connectErrors: new Map<string, ConnectErrorInfo>(),
  connectPending: new Map<string, ConnectPendingInfo>(),
  listeners: new Map<string, Set<() => void>>(),
  sinks: new Map<string, LiveMessageSink>(),
  eventHandlers: new Set<(event: EventEnvelope) => void>(),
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
  groupChatRebindFolder: mock.rebind,
  groupChatGetRoomRun: mock.getRoomRun,
  groupChatCollect: mock.collect,
  groupChatStopRound: mock.stopRound,
  searchWorkspaceFiles: mock.searchFiles,
  ensureGroupChatBinding: mock.bind,
  getExistingGroupChatBinding: mock.existingBinding,
  getFolder: mock.getFolder,
  getGroupChatSendReceipt: mock.receipt,
  acpGetSessionSnapshot: mock.snapshot,
  getDelegationSettings: mock.delegation,
  createConversation: mock.create,
  createChatConversation: mock.chat,
  getFolderConversation: mock.history,
  getFolderConversationTurns: vi.fn(),
  submitSessionFeedback: mock.feedback,
  openSettingsWindow: mock.settings,
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: async (
    event: string,
    handler: (event: { roomId: string } | null) => void
  ) => {
    if (event === "group-chat://run-changed") {
      mock.runListeners.add(handler)
      return () => mock.runListeners.delete(handler)
    }
    const listener = () => handler(null)
    if (event === "group-chat://rooms-changed") mock.roomsChanged.add(listener)
    return () => mock.roomsChanged.delete(listener)
  },
  onTransportReady: (handler: () => void) => {
    mock.transportReady.add(handler)
    return () => mock.transportReady.delete(handler)
  },
}))
vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpActions: () => mock.actions,
  useConnectionStore: () => connectionStore,
  useAcpEvent: (cb: (event: EventEnvelope) => void) => {
    useEffect(() => {
      mock.eventHandlers.add(cb)
      return () => {
        mock.eventHandlers.delete(cb)
      }
    }, [cb])
  },
}))
vi.mock("@/components/message/live-transcript-view", () => ({
  useConnectionStateById: (key: string | null) =>
    useSyncExternalStore(
      (cb) => (key ? connectionStore.subscribeKey(key, cb) : () => {}),
      () => (key ? connectionStore.getConnection(key) : undefined)
    ),
}))
vi.mock("@/components/message/message-list-view", () => ({
  MessageListView: ({ conversationId }: { conversationId: number }) => {
    const optimistic = useConversationRuntimeStore(
      (state) => state.byConversationId.get(conversationId)?.optimisticTurns
    )
    return (
      <div>
        Transcript {conversationId}
        {mock.renderOptimistic &&
          optimistic?.map((turn) => (
            <p key={turn.id}>
              {turn.blocks.flatMap((block) =>
                block.type === "text" ? [block.text] : []
              )}
            </p>
          ))}
      </div>
    )
  },
}))
vi.mock("@/components/chat/connection-blocking-prompts", () => ({
  ConnectionBlockingPrompts: () => null,
}))
vi.mock("@/components/message/sub-agent-session-dialog", () => ({
  SubAgentSessionDialog: () => null,
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({ agents: [] }),
}))
vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: Object.assign(() => [], {
    getState: () => ({ fetchFolders: mock.fetchFolders }),
  }),
}))
vi.mock("@/lib/browser/use-page-handoff-name", () => ({
  usePageHandoffName: () => () => "",
}))
vi.mock("@/lib/group-chat-prompt", async (importOriginal) => {
  const actual =
    await importOriginal<typeof import("@/lib/group-chat-prompt")>()
  return {
    ...actual,
    buildGroupChatInternalContext: vi.fn(actual.buildGroupChatInternalContext),
  }
})
import { buildGroupChatInternalContext } from "@/lib/group-chat-prompt"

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
  bindingRev: "0",
  workspacePath: "D:/project",
  mode: "group",
  maxRounds: 4,
  singleExecPolicy: "hybrid",
  collabDir: "D:/project/wiki",
  createdAt: "",
  updatedAt: "",
}
const otherRoom = { ...room, id: "other", title: "Design" }
const roomKey = "group-chat:engineering"
const activeRun: GroupChatRunSnapshot = {
  runId: "engineering-first",
  generation: "9007199254740992",
  stateRev: "9007199254740992",
  state: "active",
  remainingCount: 2,
}

function deferredRun() {
  let resolve!: (run: GroupChatRunSnapshot) => void
  const promise = new Promise<GroupChatRunSnapshot>((done) => {
    resolve = done
  })
  return { promise, resolve }
}

function emitRunChange(roomId: string) {
  for (const listener of mock.runListeners) listener({ roomId })
}

const connectionStoreMethods = {
  getConnection: (key: string) => mock.connections.get(key),
  getConnectPending: (key: string) => mock.connectPending.get(key),
  getConnectError: (key: string) => mock.connectErrors.get(key),
  subscribeKey: (key: string, cb: () => void) => {
    const listeners = mock.listeners.get(key) ?? new Set()
    listeners.add(cb)
    mock.listeners.set(key, listeners)
    return () => {
      listeners.delete(cb)
    }
  },
}
let connectionStore = { ...connectionStoreMethods }

function setConnectPending(pending: boolean) {
  if (pending) {
    mock.connectPending.set(roomKey, {
      agentType: room.lead.agentType,
      workingDir: room.workspacePath ?? null,
    })
  } else {
    mock.connectPending.delete(roomKey)
  }
  for (const cb of mock.listeners.get(roomKey) ?? []) cb()
}

function setConnection(change: Partial<ConnectionState> | null, key = roomKey) {
  const previous = mock.connections.get(key)
  if (change) {
    const next = {
      status: "connected",
      selectorsReady: true,
      connectionId: key === roomKey ? "acp-7" : "acp-other",
      workingDir: room.workspacePath,
      agentType: room.lead.agentType,
      sessionId: "existing",
      liveMessage: null,
      loadError: null,
      error: null,
      errorLevel: "error",
      sessionFailures: [],
      asyncTasks: [],
      delegatedChildren: [],
      ...previous,
      ...change,
    } as ConnectionState
    mock.connections.set(key, next)
    if (next.liveMessage && next.liveMessage !== previous?.liveMessage)
      mock.sinks.get(key)?.(next.liveMessage, next.status === "prompting")
  } else {
    mock.connections.delete(key)
  }
  for (const cb of mock.listeners.get(key) ?? []) cb()
}

function emit(event: EventEnvelope) {
  for (const cb of mock.eventHandlers) cb(event)
}

async function endTurn(stopReason = "end_turn", seq = 2, startIfNeeded = true) {
  await act(async () => {
    if (startIfNeeded && runtimeSession()?.syncState === "awaiting_persist")
      setConnection({ status: "prompting" })
    setConnection({ status: "connected" })
    emit({
      type: "turn_complete",
      connection_id: mock.connections.get(roomKey)!.connectionId,
      session_id: "existing",
      stop_reason: stopReason,
      seq,
    })
  })
}

function binding(forRoom = room) {
  return {
    room: { ...forRoom, conversationId: 17 },
    conversationId: 17,
    folderId: forRoom.folderId ?? 8,
    workingDir: forRoom.workspacePath ?? "D:/scratch",
    firstTurn: true,
    sessionId: null,
  }
}

function history(
  id: number,
  turns: DbConversationDetail["turns"] = []
): DbConversationDetail {
  return {
    summary: {
      id,
      folder_id: 2,
      title: room.title,
      title_locked: false,
      agent_type: "codex",
      status: "completed",
      kind: "regular",
      model: null,
      git_branch: null,
      external_id: "existing",
      message_count: turns.length,
      child_count: 0,
      created_at: "",
      updated_at: "",
      pinned_at: null,
    },
    turns,
  }
}

function getInput() {
  return screen.getByRole<HTMLTextAreaElement>("textbox", { name: "群聊" })
}

function parsedText(
  id: string,
  role: "user" | "assistant",
  text: string
): MessageTurn {
  return {
    id,
    role,
    timestamp: new Date().toISOString(),
    blocks: [{ type: "text", text }],
  }
}

function submit(text: string) {
  const input = getInput()
  fireEvent.change(input, { target: { value: text } })
  fireEvent.click(screen.getByRole("button", { name: "发送" }))
  return input
}

function runtimeSession(id = 17) {
  return useConversationRuntimeStore.getState().byConversationId.get(id)
}

function expectSettled(id = 17) {
  expect(runtimeSession(id)?.syncState).not.toBe("awaiting_persist")
  expect(runtimeSession(id)?.optimisticTurns ?? []).toEqual([])
}

function latestFailureHandler() {
  return mock.actions.registerSessionFailureActions.mock.lastCall?.[1]
}

function latestConnectCall(key: string) {
  return [...mock.actions.connect.mock.calls]
    .reverse()
    .find(([id]) => id === key)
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
  connectionStore = { ...connectionStoreMethods }
  mock.connections.clear()
  mock.connectErrors.clear()
  mock.connectPending.clear()
  mock.list.mockResolvedValue([room])
  mock.wiki.mockResolvedValue([])
  mock.actions.connect.mockImplementation(
    async (key, agentType, cwd, sessionId) => {
      setConnection(
        {
          status: "connected",
          selectorsReady: true,
          agentType,
          workingDir: cwd,
          sessionId: sessionId ?? "existing",
          error: null,
          loadError: null,
        },
        key
      )
    }
  )
  mock.actions.getReconnectInfo.mockImplementation((key) => {
    const call = latestConnectCall(key)
    return call
      ? {
          agentType: call[1],
          workingDir: call[2] ?? null,
          sessionId: call[3] ?? null,
        }
      : null
  })
  mock.actions.reconnect.mockImplementation(async (key) => {
    const call = latestConnectCall(key)
    if (!call) return false
    const sessionId = mock.connections.get(key)?.sessionId ?? call[3]
    setConnection(null, key)
    await mock.actions.connect(call[0], call[1], call[2], sessionId, call[4])
    return true
  })
  mock.actions.clearAcpLoadError.mockImplementation((key) => {
    setConnection({ loadError: null }, key)
  })
  mock.actions.registerLiveMessageSink.mockImplementation((key, sink) => {
    mock.sinks.set(key, sink)
    return () => {
      mock.sinks.delete(key)
    }
  })
  mock.actions.registerSessionFailureActions.mockReturnValue(() => {})
  mock.actions.sendPrompt.mockResolvedValue(true)
  mock.actions.disconnect.mockResolvedValue(true)
  mock.settings.mockResolvedValue(undefined)
  mock.sync.mockResolvedValue(undefined)
  mock.bind.mockResolvedValue(binding())
  mock.existingBinding.mockResolvedValue(binding())
  mock.getFolder.mockImplementation(async (id: number) => ({
    path: id === room.folderId ? "D:/project" : "D:/scratch",
  }))
  mock.receiptStatus = "received"
  mock.renderOptimistic = false
  mock.receipt.mockImplementation(async (_: string, token: string) => {
    const options = mock.actions.sendPrompt.mock.calls.find(
      ([, , options]) => options?.clientMessageId === token
    )?.[2]
    return options
      ? {
          conversationId: options.conversationId,
          connectionId: options.expectedConnectionId,
          status: mock.receiptStatus,
        }
      : null
  })
  mock.snapshot.mockResolvedValue({
    feedback: [],
    feedback_tool_available: true,
    native_steering_available: false,
  })
  mock.delegation.mockResolvedValue({ enabled: true })
  mock.create.mockResolvedValue(17)
  mock.chat.mockResolvedValue({
    conversationId: 17,
    folderId: 8,
    folder: { path: "D:/scratch" },
  })
  mock.update.mockResolvedValue({ ...room, conversationId: 17 })
  mock.rebind.mockReset()
  mock.getRoomRun.mockReset().mockResolvedValue(null)
  mock.collect.mockReset()
  mock.stopRound.mockReset()
  mock.searchFiles.mockReset().mockResolvedValue([])
  mock.history.mockImplementation(async (id: number) => history(id))
})

afterEach(() => {
  cleanup()
  resetConversationRuntimeStore()
  clearMessageInputDraft(roomKey)
  clearMessageInputDraft("group-chat:other")
  mock.listeners.clear()
  mock.sinks.clear()
  mock.eventHandlers.clear()
  mock.runListeners.clear()
  mock.roomsChanged.clear()
  mock.transportReady.clear()
})
describe("group chat workbench", () => {
  it.each(["stale", "projected"])("syncs room binding (%s)", async (state) => {
    const bound = {
      ...room,
      conversationId: 17,
      bindingRev: "9007199254740993",
    }
    const rebound = {
      ...bound,
      folderId: 27,
      workspacePath: "D:/new-project",
      bindingRev: "9007199254740994",
      wikiWorkspacePath: bound.workspacePath,
    }
    const previousTurns = [
      parsedText("old-user", "user", "Previous request"),
      parsedText("old-reply", "assistant", "Previous reply"),
    ]
    let resolveRoomList!: (rooms: GroupChatRoom[]) => void
    const roomListRefresh = new Promise<GroupChatRoom[]>((resolve) => {
      resolveRoomList = resolve
    })
    mock.list
      .mockResolvedValueOnce([bound])
      .mockReturnValueOnce(roomListRefresh)
    mock.existingBinding.mockResolvedValue(binding(bound))
    mock.history.mockResolvedValue(history(17, previousTurns))
    mock.rebind.mockImplementationOnce(async () => {
      const detail = history(17, previousTurns)
      detail.summary.folder_id = 27
      mock.history.mockResolvedValue(detail)
      mock.existingBinding.mockResolvedValue({
        ...binding(rebound),
        firstTurn: false,
        sessionId: "existing",
      })
      return {
        operationId: "op-1",
        bindingRev: "9007199254740994",
        stateRev: "1",
        status: "committed",
        room: rebound,
      }
    })
    mock.actions.disconnect.mockImplementationOnce(async (key) => {
      setConnection(null, key)
      return true
    })
    mount()
    await waitFor(() => expect(getTimelineTurns(17)).toHaveLength(2))
    await userEvent.click(await screen.findByRole("tab", { name: "协作规范" }))
    fireEvent.click(
      within(screen.getByRole("tabpanel")).getByRole("button", {
        name: "项目文件夹",
      })
    )
    const dialog = within(screen.getByRole("dialog", { name: "项目文件夹" }))
    expect(
      dialog.getByRole("button", { name: "保存项目文件夹" })
    ).toBeDisabled()
    fireEvent.change(dialog.getByLabelText("项目文件夹路径"), {
      target: { value: "  D:/new-project  " },
    })
    fireEvent.click(dialog.getByRole("button", { name: "保存项目文件夹" }))
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
    expect(
      screen.getByText("项目切换已提交，正在完成状态同步，请稍后刷新或重试")
    ).toHaveAttribute("role", "status")
    await waitFor(() => expect(mock.list).toHaveBeenCalledTimes(2))
    await act(async () => {
      resolveRoomList([state === "projected" ? rebound : bound])
    })
    if (state === "projected") {
      expect(screen.queryByText(/正在完成状态同步/)).not.toBeInTheDocument()
    } else {
      expect(screen.getByText(/正在完成状态同步/)).toBeVisible()
    }
    expect(mock.rebind).toHaveBeenCalledWith({
      roomId: room.id,
      requestId: expect.any(String),
      expectedBindingRev: "9007199254740993",
      target: { path: "D:/new-project" },
    })
    expect(mock.actions.disconnect).toHaveBeenCalledWith(roomKey)
    expect(screen.getByTitle("D:/new-project")).toBeVisible()
    expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
      "old-user",
      "old-reply",
    ])
    submit("Next request")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledWith(
        roomKey,
        [{ type: "text", text: "Next request" }],
        expect.objectContaining({
          folderId: 27,
          conversationId: 17,
          groupChatContext: {
            roomId: room.id,
            taskContent: "Next request",
            expectedBindingRev: "9007199254740994",
          },
        })
      )
    )
    expect(mock.actions.connect).toHaveBeenLastCalledWith(
      roomKey,
      "codex",
      "D:/new-project",
      "existing",
      17
    )
  })

  const secondReviewer = {
    ...room.members[0],
    id: "second-reviewer",
    role: "security",
    agentType: "codex" as const,
  }
  const duplicateRoom = { ...room, members: [...room.members, secondReviewer] }
  const draftStorageKey = `codeg:message-input-draft:v1:${roomKey}`
  const openMentions = () =>
    fireEvent.click(screen.getByRole("button", { name: "插入 @ 引用" }))
  const selectSecondReviewer = () =>
    fireEvent.click(screen.getByRole("option", { name: /Reviewer security/ }))

  it("consumes the query on a same-name pick, deduplicates chips, and persists both fields across room switches", async () => {
    mock.list.mockResolvedValue([duplicateRoom, otherRoom])
    mount()
    const input = await screen.findByRole<HTMLTextAreaElement>("textbox")
    fireEvent.change(input, {
      target: { value: "请@Rev 保留后文", selectionStart: 5, selectionEnd: 5 },
    })
    expect(screen.getByRole("group", { name: "@群成员" })).toBeVisible()
    selectSecondReviewer()
    expect(input).toHaveValue("请 保留后文")
    expect(input.selectionStart).toBe(1)
    openMentions()
    selectSecondReviewer()
    expect(
      screen.getAllByRole("button", { name: /移除定向成员.*security/ })
    ).toHaveLength(1)
    expect(JSON.parse(localStorage.getItem(draftStorageKey)!)).toEqual({
      text: "请 保留后文",
      selectedMemberIds: [secondReviewer.id],
    })
    fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
    expect(getInput()).toHaveValue("")
    fireEvent.click(screen.getByRole("button", { name: /^Engineering/ }))
    expect(getInput()).toHaveValue("请 保留后文")
    fireEvent.click(
      screen.getByRole("button", { name: /移除定向成员.*security/ })
    )
    expect(JSON.parse(localStorage.getItem(draftStorageKey)!)).toEqual({
      text: "请 保留后文",
      selectedMemberIds: [],
    })
  })

  it("opens after an ASCII word using the @ button and the shortcut consumes the same trigger", async () => {
    mount()
    const input = await screen.findByRole("textbox")
    fireEvent.change(input, { target: { value: "word_2" } })
    openMentions()
    expect(input).toHaveValue("word_2 @")
    expect(screen.getByRole("option", { name: /Reviewer/ })).toBeVisible()
    fireEvent.change(input, { target: { value: "word_2 @Rev" } })
    fireEvent.click(screen.getByRole("button", { name: "@Reviewer" }))
    expect(input).toHaveValue("word_2 ")
    expect(
      screen.getByRole("button", { name: /移除定向成员.*Reviewer/ })
    ).toBeVisible()
  })

  it("shows member IDs only where identical names and subtitles need disambiguation", async () => {
    const reviewer = room.members[0]
    mock.list.mockResolvedValue([
      {
        ...room,
        members: [
          reviewer,
          { ...reviewer, id: "review-copy" },
          { ...reviewer, name: "Independent", id: "independent-member" },
        ],
      },
    ])
    mount()
    await screen.findByRole("textbox")
    expect(
      screen
        .getAllByRole("button", { name: "@Reviewer" })
        .map((button) => button.title)
    ).toEqual([
      "review · Claude Code · review",
      "review · Claude Code · review-copy",
    ])
    expect(
      screen.getByRole("button", { name: "@Independent" })
    ).toHaveAttribute("title", "review · Claude Code")
    openMentions()
    expect(
      screen.getByRole("option", { name: "Independent review · Claude Code" })
    ).toBeVisible()
    fireEvent.click(
      screen.getByRole("option", {
        name: "Reviewer review · Claude Code · review",
      })
    )
    openMentions()
    fireEvent.click(
      screen.getByRole("option", {
        name: "Reviewer review · Claude Code · review-copy",
      })
    )
    const chips = within(screen.getByRole("group", { name: "定向成员" }))
    expect(chips.getByText("review · Claude Code · review")).toBeVisible()
    expect(chips.getByText("review · Claude Code · review-copy")).toBeVisible()
  })

  it("blocks Enter on an empty picker and ignores IME keys and intermediate input", async () => {
    mock.list.mockResolvedValue([
      { ...room, workspacePath: null, folderId: null },
    ])
    mount()
    const input = await screen.findByRole("textbox")
    fireEvent.compositionStart(input)
    fireEvent.change(input, { target: { value: "@没有" } })
    expect(screen.queryByTestId("mention-popup")).toBeNull()
    fireEvent.keyDown(input, { key: "Enter" })
    expect(mock.actions.sendPrompt).not.toHaveBeenCalled()
    fireEvent.compositionEnd(input)
    expect(screen.getByText("无匹配项")).toBeVisible()
    expect(fireEvent.keyDown(input, { key: "Enter" })).toBe(false)
    expect(mock.actions.sendPrompt).not.toHaveBeenCalled()
    fireEvent.keyDown(input, { key: "Escape" })
    expect(screen.queryByTestId("mention-popup")).toBeNull()
    fireEvent.keyDown(input, { key: "Enter", keyCode: 229 })
    expect(mock.actions.sendPrompt).not.toHaveBeenCalled()
    expect(mock.searchFiles).not.toHaveBeenCalled()
  })

  it("never targets a name shared by two members in a legacy string draft", async () => {
    localStorage.setItem(draftStorageKey, "@Reviewer inspect")
    mock.list.mockResolvedValue([duplicateRoom])
    mock.bind.mockResolvedValue(binding(duplicateRoom))
    mock.existingBinding.mockResolvedValue(binding(duplicateRoom))
    mount()
    expect(await screen.findByRole("textbox")).toHaveValue("@Reviewer inspect")
    fireEvent.click(screen.getByRole("button", { name: "发送" }))
    expect(
      await screen.findByText("存在同名成员，请通过 @ 面板点选")
    ).toBeVisible()
    await waitFor(() => expect(mock.actions.sendPrompt).toHaveBeenCalledOnce())
    const options = mock.actions.sendPrompt.mock.lastCall?.[2]
    expect(options?.internalContext).not.toContain("强制点名约束")
    expect(options?.groupChatContext?.mentionMemberIds ?? []).toEqual([])
  })

  it("prompts for an explicit pick when the lead and a member share a bare name", async () => {
    const sameName = { ...room, lead: { ...room.lead, name: "Reviewer" } }
    mock.list.mockResolvedValue([sameName])
    mock.bind.mockResolvedValue(binding(sameName))
    mock.existingBinding.mockResolvedValue(binding(sameName))
    mount()
    await screen.findByRole("textbox")
    submit("@Reviewer inspect")
    expect(
      await screen.findByText(messages.GroupChat.mentionAmbiguous)
    ).toBeVisible()
    const options = mock.actions.sendPrompt.mock.lastCall?.[2]
    expect(options?.internalContext).not.toContain("强制点名约束")
    expect(options?.groupChatContext).not.toHaveProperty("mentionMemberIds")
  })

  it("uses the latest binding roster to recognize a newly ambiguous bare name", async () => {
    const bound = { ...room, conversationId: 17 }
    mock.list.mockResolvedValue([bound])
    mock.existingBinding.mockResolvedValue(binding(bound))
    mount()
    await screen.findByRole("textbox")
    await waitFor(() => expect(getInput()).toBeEnabled())
    mock.existingBinding.mockResolvedValue(binding(duplicateRoom))
    submit("@Reviewer inspect")
    expect(
      await screen.findByText("存在同名成员，请通过 @ 面板点选")
    ).toBeVisible()
    await waitFor(() => expect(mock.actions.sendPrompt).toHaveBeenCalledOnce())
    expect(
      mock.actions.sendPrompt.mock.lastCall?.[2]?.groupChatContext
    ).not.toHaveProperty("mentionMemberIds")
  })

  it("refreshes the roster after waiting for the connection before resolving a bare name", async () => {
    mock.actions.connect.mockImplementationOnce(async () => {
      setConnection({ status: "connecting", selectorsReady: false })
    })
    mount()
    await screen.findByRole("textbox")
    submit("@Reviewer inspect")
    await waitFor(() => expect(mock.actions.connect).toHaveBeenCalledOnce())
    expect(mock.actions.sendPrompt).not.toHaveBeenCalled()
    expect(mock.existingBinding).not.toHaveBeenCalled()
    mock.existingBinding.mockResolvedValue(binding(duplicateRoom))
    await act(async () =>
      setConnection({ status: "connected", selectorsReady: true })
    )

    expect(
      await screen.findByText(messages.GroupChat.mentionAmbiguous)
    ).toBeVisible()
    expect(mock.existingBinding).toHaveBeenCalledOnce()
    expect(mock.existingBinding).toHaveBeenCalledWith(room.id)
    expect(mock.actions.sendPrompt).toHaveBeenCalledOnce()
    expect(
      mock.actions.sendPrompt.mock.lastCall?.[2]?.groupChatContext
    ).not.toHaveProperty("mentionMemberIds")
  })

  it("blocks an invalid restored chip even when a same-name member remains", async () => {
    localStorage.setItem(
      draftStorageKey,
      JSON.stringify({
        text: "@Reviewer inspect",
        selectedMemberIds: [secondReviewer.id],
      })
    )
    mount()
    expect(await screen.findByRole("textbox")).toHaveValue("@Reviewer inspect")
    expect(
      screen.getByText("定向成员已移除，请删除对应标签或重选成员。")
    ).toBeVisible()
    fireEvent.click(screen.getByRole("button", { name: "发送" }))
    expect(mock.actions.sendPrompt).not.toHaveBeenCalled()
    expect(mock.bind).not.toHaveBeenCalled()
  })

  it("restores and marks a chip rejected against a newer room roster", async () => {
    mock.list.mockResolvedValueOnce([duplicateRoom]).mockResolvedValue([room])
    mock.bind.mockResolvedValue(binding(duplicateRoom))
    mock.actions.sendPrompt.mockRejectedValueOnce({
      code: "invalid_input",
      message: "A selected group member no longer belongs to this room",
      i18n_key: "GroupChat.mentionMembersRemoved",
    })
    mount()
    const input = await screen.findByRole("textbox")
    fireEvent.change(input, { target: { value: "Inspect @Rev" } })
    selectSecondReviewer()
    fireEvent.click(screen.getByRole("button", { name: "发送" }))
    expect(
      await screen.findByText("已移除成员（second-reviewer）")
    ).toBeVisible()
    expect(input).toHaveValue("Inspect ")
    expect(screen.getByRole("button", { name: "发送" })).toBeDisabled()
    expect(mock.receipt).not.toHaveBeenCalled()
  })

  it("dispatches a picked ID and restores both fields when admission is rejected", async () => {
    mock.list.mockResolvedValue([duplicateRoom])
    mock.bind.mockResolvedValue(binding(duplicateRoom))
    mock.actions.sendPrompt.mockResolvedValueOnce(false)
    mount()
    const input = await screen.findByRole("textbox")
    fireEvent.change(input, { target: { value: "Inspect @Rev" } })
    selectSecondReviewer()
    fireEvent.click(screen.getByRole("button", { name: "发送" }))
    await waitFor(() => expect(mock.actions.sendPrompt).toHaveBeenCalledOnce())
    const options = mock.actions.sendPrompt.mock.lastCall?.[2]
    expect(options?.groupChatContext?.mentionMemberIds).toEqual([
      secondReviewer.id,
    ])
    expect(options?.internalContext).toContain("@Reviewer（second-reviewer）")
    expect(options?.internalContext).not.toContain("@Reviewer（review）")
    await waitFor(() => expect(input).toHaveValue("Inspect "))
    expect(
      screen.getByRole("button", { name: /移除定向成员.*security/ })
    ).toBeVisible()
    fireEvent.click(
      screen.getByRole("button", { name: /移除定向成员.*security/ })
    )
    act(() => latestFailureHandler()?.("retry"))
    expect(
      await screen.findByText(
        messages.Folder.chat.sessionFailure.retryUnavailable
      )
    ).toBeVisible()
    expect(mock.actions.sendPrompt).toHaveBeenCalledOnce()
  })

  it("does not search files for a legacy room with a path but no folder binding", async () => {
    mock.list.mockResolvedValue([{ ...room, folderId: null }])
    mount()
    await screen.findByRole("textbox")
    openMentions()
    expect(screen.getByRole("option", { name: /Reviewer/ })).toBeVisible()
    expect(screen.queryByRole("tab", { name: "@文件/目录" })).toBeNull()
    await act(() => new Promise((resolve) => setTimeout(resolve, 180)))
    expect(mock.searchFiles).not.toHaveBeenCalled()
  })

  it("cancels old file requests on room switch and inserts a project directory link at the caret", async () => {
    const otherProject = { ...otherRoom, workspacePath: "D:/new-project" }
    mock.list.mockResolvedValue([room, otherProject])
    let finishOldSearch!: (
      files: Awaited<ReturnType<typeof mock.searchFiles>>
    ) => void
    mock.searchFiles
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            finishOldSearch = resolve
          })
      )
      .mockResolvedValueOnce([{ name: "docs", path: "docs", kind: "dir" }])
    mount()
    await screen.findByRole("textbox")
    expect(mock.searchFiles).not.toHaveBeenCalled()
    openMentions()
    await waitFor(() => expect(mock.searchFiles).toHaveBeenCalledOnce())
    const [oldPath, , oldOptions] = mock.searchFiles.mock.calls[0]
    expect(oldPath).toBe("D:/project")
    fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
    expect(oldOptions?.signal?.aborted).toBe(true)
    expect(screen.queryByTestId("mention-popup")).toBeNull()
    const input = getInput()
    fireEvent.change(input, {
      target: { value: "Read @doc now", selectionStart: 9, selectionEnd: 9 },
    })
    expect(screen.getByRole("tab", { name: "@文件/目录" })).toBeVisible()
    await act(async () =>
      finishOldSearch([{ name: "old.md", path: "old.md", kind: "file" }])
    )
    const file = await screen.findByRole("option", { name: /docs/ })
    expect(mock.searchFiles).toHaveBeenLastCalledWith(
      "D:/new-project",
      "doc",
      expect.anything()
    )
    expect(screen.queryByRole("option", { name: /old.md/ })).toBeNull()
    fireEvent.mouseDown(file)
    expect(input).toHaveValue("Read [docs](file:///D%3A/new-project/docs) now")
  })

  it("drops the open search on same-room rebind and queries only the new project when reopened", async () => {
    const changed = {
      ...room,
      folderId: 27,
      workspacePath: "D:/new-project",
      bindingRev: "1",
    }
    mock.rebind.mockResolvedValueOnce({
      operationId: "rebind-mention",
      status: "projected",
      room: changed,
      bindingRev: "1",
      stateRev: "1",
    })
    let resolveOldSearch!: (
      files: Awaited<ReturnType<typeof mock.searchFiles>>
    ) => void
    mock.searchFiles.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveOldSearch = resolve
        })
    )
    mount()
    await screen.findByRole("textbox")
    openMentions()
    await waitFor(() => expect(mock.searchFiles).toHaveBeenCalledOnce())
    const oldSignal = mock.searchFiles.mock.lastCall?.[2]?.signal
    fireEvent.click(screen.getByRole("button", { name: "项目文件夹" }))
    const dialog = within(screen.getByRole("dialog", { name: "项目文件夹" }))
    fireEvent.change(dialog.getByLabelText("项目文件夹路径"), {
      target: { value: changed.workspacePath },
    })
    fireEvent.click(dialog.getByRole("button", { name: "保存项目文件夹" }))
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
    expect(oldSignal?.aborted).toBe(true)
    await act(async () =>
      resolveOldSearch([{ name: "stale.md", path: "stale.md", kind: "file" }])
    )
    expect(screen.queryByTestId("mention-popup")).toBeNull()
    expect(mock.searchFiles).toHaveBeenCalledOnce()
    openMentions()
    await waitFor(() =>
      expect(mock.searchFiles).toHaveBeenLastCalledWith(
        changed.workspacePath,
        "",
        expect.anything()
      )
    )
    expect(screen.queryByRole("option", { name: /stale.md/ })).toBeNull()
  })

  it.each([
    [
      "room_task_owned",
      { taskIds: ["task-15"] },
      /归属任务管理，暂不支持切换项目文件夹.*task-15/,
    ],
    ["session_busy", { blockingConversationIds: [17] }, /会话.*运行.*17/],
    ["room_rebinding", {}, /正在切换项目文件夹/],
    ["idempotency_conflict", {}, /本次请求编号已用于其他操作/],
  ])("localizes a blocked project switch (%s)", async (code, data, message) => {
    mock.rebind.mockRejectedValueOnce({ code, message: "Backend error", data })
    mount()
    fireEvent.click(await screen.findByRole("button", { name: "项目文件夹" }))
    const dialog = within(screen.getByRole("dialog", { name: "项目文件夹" }))
    fireEvent.change(dialog.getByLabelText("项目文件夹路径"), {
      target: { value: "D:/new-project" },
    })
    fireEvent.click(dialog.getByRole("button", { name: "保存项目文件夹" }))
    expect(await dialog.findByRole("alert")).toHaveTextContent(message)
    expect(mock.actions.disconnect).not.toHaveBeenCalled()
  })

  it("reuses the same project switch request when the previous response was lost", async () => {
    mock.rebind.mockRejectedValueOnce(new Error("Response lost"))
    mock.rebind.mockResolvedValueOnce({
      operationId: "op-1",
      bindingRev: "1",
      stateRev: "1",
      status: "projected",
      room: {
        ...room,
        folderId: 27,
        workspacePath: "D:/new-project",
        bindingRev: "1",
      },
    })
    mount()
    fireEvent.click(await screen.findByRole("button", { name: "项目文件夹" }))
    const dialog = within(screen.getByRole("dialog", { name: "项目文件夹" }))
    fireEvent.change(dialog.getByLabelText("项目文件夹路径"), {
      target: { value: "D:/new-project" },
    })
    const save = dialog.getByRole("button", { name: "保存项目文件夹" })
    fireEvent.click(save)
    expect(await dialog.findByRole("alert")).toHaveTextContent("Response lost")
    fireEvent.click(save)
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
    expect(screen.queryByText(/项目切换已提交/)).toBeNull()
    expect(mock.rebind).toHaveBeenCalledTimes(2)
    expect(mock.rebind.mock.calls[1]).toEqual(mock.rebind.mock.calls[0])
  })

  it("revalidates the same conversation ID after another window changes its project", async () => {
    const bound = { ...room, conversationId: 17, bindingRev: "2" }
    const rebound = {
      ...bound,
      folderId: 31,
      workspacePath: "D:/outside",
      bindingRev: "3",
    }
    mock.list.mockResolvedValue([bound])
    mock.existingBinding.mockResolvedValue(binding(bound))
    mock.actions.disconnect.mockImplementationOnce(async (key) => {
      setConnection(null, key)
      return true
    })
    mount()
    await waitFor(() => expect(mock.actions.connect).toHaveBeenCalledTimes(1))
    mock.existingBinding.mockResolvedValue({
      ...binding(rebound),
      sessionId: "existing",
      firstTurn: false,
    })
    submit("Continue in the correct project")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledWith(
        roomKey,
        [{ type: "text", text: "Continue in the correct project" }],
        expect.objectContaining({
          folderId: 31,
          groupChatContext: {
            roomId: room.id,
            taskContent: "Continue in the correct project",
            expectedBindingRev: "3",
          },
        })
      )
    )
    expect(mock.actions.disconnect).toHaveBeenCalledWith(roomKey)
    expect(mock.actions.connect).toHaveBeenLastCalledWith(
      roomKey,
      "codex",
      "D:/outside",
      "existing",
      17
    )
  })

  it("waits for the new project connection when an abandoned handshake is settling", async () => {
    const bound = { ...room, conversationId: 17, bindingRev: "2" }
    const rebound = {
      ...bound,
      folderId: 31,
      workspacePath: "D:/outside",
      bindingRev: "3",
    }
    let releaseOldHandshake!: () => void
    let openQueuedConnection: (() => void) | undefined
    mock.list.mockResolvedValue([bound])
    mock.existingBinding.mockResolvedValue(binding(bound))
    mock.actions.connect
      .mockImplementationOnce(async () => {
        setConnectPending(true)
        await new Promise<void>((resolve) => {
          releaseOldHandshake = resolve
        })
        // The provider clears its old pending marker before yielding to the
        // queued connect. No connection exists at that intermediate point.
        setConnectPending(false)
        queueMicrotask(() => openQueuedConnection?.())
      })
      .mockImplementationOnce(async (_key, agentType, workingDir) => {
        mock.connectPending.set(roomKey, {
          agentType,
          workingDir: workingDir ?? null,
        })
        for (const notify of mock.listeners.get(roomKey) ?? []) notify()
        openQueuedConnection = () => {
          setConnection({ workingDir })
          setConnectPending(false)
        }
      })
    mount()
    await waitFor(() => expect(mock.actions.connect).toHaveBeenCalledTimes(1))
    mock.existingBinding.mockResolvedValue({
      ...binding(rebound),
      sessionId: "existing",
      firstTurn: false,
    })
    submit("Continue while replacing the connection")
    await waitFor(() => expect(mock.actions.connect).toHaveBeenCalledTimes(2))
    expect(mock.actions.sendPrompt).not.toHaveBeenCalled()
    await act(async () => releaseOldHandshake())
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledWith(
        roomKey,
        [{ type: "text", text: "Continue while replacing the connection" }],
        expect.objectContaining({ folderId: 31 })
      )
    )
  })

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
      { ...room, wikiLocation: "legacy", workspacePath: null },
      { ...room, id: "other", title: "Design" },
    ])
    mount()
    fireEvent.click(
      await screen.findByRole("button", { name: "删除 Engineering" })
    )
    const dialog = within(screen.getByRole("dialog"))
    expect(
      dialog.getByText(/删除群聊将同步移除该群聊关联的聊天记录/)
    ).toBeVisible()
    expect(dialog.getByText(/同时删除应用数据目录内的 Wiki 文件/)).toBeVisible()
    expect(mock.deleteRoom).not.toHaveBeenCalled()
    fireEvent.click(dialog.getByRole("button", { name: "删除" }))
    expect(
      await screen.findByRole("heading", { name: "Design" })
    ).toBeInTheDocument()
    expect(mock.deleteRoom).toHaveBeenCalledWith(room.id)
  })

  it("reconciles a 409 deletion when the backend invalidates the room list", async () => {
    const other = { ...room, id: "other", title: "Design" }
    mock.list.mockResolvedValue([room, other])
    mock.deleteRoom.mockRejectedValueOnce({
      code: "room_deleting",
      message: "Group chat deletion in progress",
    })
    const view = mount()
    fireEvent.click(
      await screen.findByRole("button", { name: "删除 Engineering" })
    )
    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", { name: "删除" })
    )
    expect(await screen.findByText("正在删除群聊…")).toBeVisible()
    expect(mock.actions.disconnect).not.toHaveBeenCalled()

    mock.list.mockResolvedValue([other])
    await act(async () => {
      for (const listener of mock.roomsChanged) listener()
    })
    expect(
      await screen.findByRole("heading", { name: "Design" })
    ).toBeInTheDocument()
    expect(
      screen.queryByRole("button", { name: "删除 Engineering" })
    ).toBeNull()
    expect(screen.queryByText("正在删除群聊…")).toBeNull()
    expect(mock.actions.disconnect).toHaveBeenCalledWith(roomKey)
    expect(mock.actions.disconnect).toHaveBeenCalledTimes(1)
    expect(mock.deleteRoom).toHaveBeenCalledTimes(1)
    view.unmount()
    expect(mock.roomsChanged.size).toBe(0)
  })

  it("retries a failed room list invalidation while a deletion is pending", async () => {
    mock.deleteRoom.mockRejectedValueOnce({
      code: "room_deleting",
      message: "Group chat deletion in progress",
    })
    mount()
    fireEvent.click(
      await screen.findByRole("button", { name: "删除 Engineering" })
    )
    await act(async () => {
      fireEvent.click(
        within(screen.getByRole("dialog")).getByRole("button", { name: "删除" })
      )
    })
    expect(screen.getByText("正在删除群聊…")).toBeVisible()

    vi.useFakeTimers()
    try {
      const invalidate = async () => {
        mock.list.mockRejectedValueOnce(new Error("temporary list failure"))
        await act(async () => {
          for (const listener of mock.roomsChanged) listener()
        })
      }
      const backoff = () => act(() => vi.advanceTimersByTimeAsync(2000))
      mock.list.mockResolvedValue([])
      await invalidate()
      expect(screen.getByText("正在删除群聊…")).toBeVisible()
      await backoff()

      expect(
        screen.queryByRole("button", { name: "删除 Engineering" })
      ).toBeNull()
      expect(mock.actions.disconnect).toHaveBeenCalledExactlyOnceWith(roomKey)
      const queries = mock.list.mock.calls.length

      // The next invalidation still fetches, but the failed fetch has no pending deletion.
      await invalidate()
      await backoff()
      expect(mock.list).toHaveBeenCalledTimes(queries + 1)
    } finally {
      vi.useRealTimers()
    }
  })

  it("handles a deletion event that arrives before the 409 reply", async () => {
    const other = { ...room, id: "other", title: "Design" }
    let rejectDelete!: (reason: unknown) => void
    mock.list.mockResolvedValue([room, other])
    mock.deleteRoom.mockImplementationOnce(
      () =>
        new Promise<void>((_, reject) => {
          rejectDelete = reject
        })
    )
    mount()
    fireEvent.click(
      await screen.findByRole("button", { name: "删除 Engineering" })
    )
    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", { name: "删除" })
    )

    mock.list.mockResolvedValue([other])
    await act(async () => {
      for (const listener of mock.roomsChanged) listener()
    })
    expect(mock.actions.disconnect).toHaveBeenCalledWith(roomKey)
    await act(async () => {
      rejectDelete({ code: "room_deleting", message: "Deleting" })
    })
    expect(await screen.findByRole("heading", { name: "Design" })).toBeVisible()
    expect(screen.queryByText("正在删除群聊…")).toBeNull()
    expect(mock.actions.disconnect).toHaveBeenCalledTimes(1)
  })

  it("reconciles a pending deletion that finished while the page was unmounted", async () => {
    const other = { ...room, id: "other", title: "Design" }
    mock.list.mockResolvedValue([room, other])
    mock.deleteRoom.mockRejectedValueOnce({
      code: "room_deleting",
      message: "Deleting",
    })
    const view = mount()
    fireEvent.click(
      await screen.findByRole("button", { name: "删除 Engineering" })
    )
    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", { name: "删除" })
    )
    expect(await screen.findByText("正在删除群聊…")).toBeVisible()
    view.unmount()
    expect(mock.roomsChanged.size).toBe(0)

    mock.list.mockResolvedValue([other])
    mount()
    expect(await screen.findByRole("heading", { name: "Design" })).toBeVisible()
    expect(mock.actions.disconnect).toHaveBeenCalledTimes(1)
    expect(mock.actions.disconnect).toHaveBeenCalledWith(roomKey)
  })

  it("keeps a deleting room blocked until the receipt, then disconnects and clears its runtime", async () => {
    let finishDelete!: () => void
    mock.deleteRoom.mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          finishDelete = resolve
        })
    )
    mock.list.mockResolvedValue([
      room,
      { ...room, id: "other", title: "Design" },
    ])
    mount()
    await screen.findByRole("textbox")
    const input = submit("A queued turn")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    fireEvent.click(screen.getByRole("button", { name: "删除 Engineering" }))
    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", { name: "删除" })
    )
    expect(input).toBeInTheDocument()
    expect(input).toBeDisabled()
    expect(mock.actions.disconnect).not.toHaveBeenCalled()
    expect(runtimeSession()?.optimisticTurns).toHaveLength(1)
    mock.actions.disconnect.mockImplementationOnce(async () => {
      expect(runtimeSession()?.optimisticTurns).toHaveLength(1)
      return true
    })
    await act(async () => finishDelete())
    expect(screen.getByRole("heading", { name: "Design" })).toBeInTheDocument()
    expect(mock.actions.disconnect).toHaveBeenCalledWith(roomKey)
    expect(runtimeSession()).toBeUndefined()
  })

  it.each([
    ["project_team_wiki", "D:/project/Team_wiki/Engineering-abcdef12"],
    ["custom_dir", "/shared/wiki/Engineering-abcdef12"],
    ["legacy", "D:/project/.codeg/collab/engineering"],
  ] as const)(
    "says disk files are retained for %s",
    async (wikiLocation, collabDir) => {
      mock.list.mockResolvedValue([{ ...room, wikiLocation, collabDir }])
      mount()
      fireEvent.click(
        await screen.findByRole("button", { name: "删除 Engineering" })
      )
      const dialog = within(screen.getByRole("dialog"))
      expect(dialog.getByText(/保留磁盘上的协作 Wiki 文件/)).toHaveTextContent(
        collabDir
      )
      expect(mock.deleteRoom).not.toHaveBeenCalled()
    }
  )

  it.each([undefined, "D:/data/group-chats/engineering"])(
    "warns that deleting a rebound room also removes its internal Wiki (%s)",
    async (wikiWorkspacePath) => {
      mock.list.mockResolvedValue([
        {
          ...room,
          bindingRev: "1",
          wikiWorkspacePath,
          wikiLocation: "legacy",
          collabDir: "D:\\data\\group-chats\\engineering\\collab",
        },
      ])
      mount()
      fireEvent.click(
        await screen.findByRole("button", { name: "删除 Engineering" })
      )
      const dialog = within(screen.getByRole("dialog"))
      expect(
        dialog.getByText(/同时删除应用数据目录内的 Wiki 文件/)
      ).toBeVisible()
      expect(dialog.queryByText(/保留磁盘上的协作 Wiki 文件/)).toBeNull()
    }
  )

  it("keeps the active group's shared runtime when another surface releases it", async () => {
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    mock.history.mockResolvedValue(
      history(17, [parsedText("old", "user", "Ready")])
    )
    mount()
    await waitFor(() => expect(getTimelineTurns(17)).toHaveLength(1))
    await act(async () => {
      releaseRuntimeSession(17)
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual(["old"])
  })

  it("keeps room saves locked across Wiki reopen and room switches", async () => {
    mock.list.mockResolvedValue([room, otherRoom])
    let finishSave!: (updated: GroupChatRoom) => void
    mock.update.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finishSave = resolve
        })
    )
    mount()
    const toggleWiki = () =>
      fireEvent.click(screen.getByRole("button", { name: "协作 Wiki" }))
    const editRules = async (value: string) => {
      await userEvent.click(
        await screen.findByRole("tab", { name: "协作规范" })
      )
      const rules = screen.getByRole("textbox", { name: "协作规范" })
      fireEvent.change(rules, { target: { value } })
      return rules
    }
    const save = () => screen.getByRole("button", { name: "保存规则" })
    await editRules("第一版")
    fireEvent.click(save())
    expect(mock.update).toHaveBeenCalledTimes(1)
    toggleWiki()
    toggleWiki()
    expect(screen.getByRole("textbox", { name: "协作规范" })).toBeEnabled()
    expect(save()).toBeDisabled()

    fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
    const otherRules = await editRules("另一个房间")
    expect(otherRules).toBeEnabled()
    fireEvent.click(screen.getByRole("button", { name: /^Engineering/ }))
    await userEvent.click(screen.getByRole("tab", { name: "协作规范" }))
    const reopenedRules = screen.getByRole("textbox", { name: "协作规范" })
    expect(reopenedRules).toBeEnabled()
    expect(save()).toBeDisabled()
    fireEvent.click(save())
    expect(mock.update).toHaveBeenCalledTimes(1)

    await act(async () => finishSave({ ...room, collabRules: "第一版" }))
    expect(reopenedRules).toHaveValue("第一版")
    await editRules("第二版")
    fireEvent.click(save())
    expect(mock.update).toHaveBeenLastCalledWith(room.id, {
      collabRules: "第二版",
    })
  })

  it.each([
    ["owner@Reviewer.example", []],
    ["@Reviewer.example", []],
    ["@Reviewer2", []],
    ["@Reviewer请帮我看一下", []],
    ["@Reviewer/notes", []],
    ["_@Reviewer", []],
    ["请@Reviewer 快速复核", ["review"]],
    ["下一行\n@Reviewer。", ["review"]],
  ] as const)(
    "routes only a complete member mention in %s",
    async (text, memberIds) => {
      mount()
      await screen.findByRole("textbox")
      submit(text)
      await waitFor(() =>
        expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
      )
      expect(buildGroupChatInternalContext).toHaveBeenLastCalledWith(
        expect.anything(),
        { isFirstTurn: true, mentionMemberIds: memberIds }
      )
    }
  )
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
    fireEvent.change(dialog.getByRole("textbox", { name: "房间名称" }), {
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
    "uses the server binding and sends a tracked operation without TODO tracking (workspace %s)",
    async (bound) => {
      const current = bound
        ? room
        : { ...room, folderId: null, workspacePath: null }
      mock.list.mockResolvedValue([current])
      mock.bind.mockResolvedValue(binding(current))
      mock.existingBinding.mockResolvedValue(binding(current))
      mount()
      fireEvent.click(await screen.findByRole("button", { name: "@Reviewer" }))
      const input = screen.getByRole("textbox")
      fireEvent.change(input, { target: { value: "@Reviewer check" } })
      fireEvent.click(screen.getByRole("button", { name: "发送" }))
      await waitFor(() =>
        expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
      )
      expect(mock.bind).toHaveBeenCalledOnce()
      expect(mock.bind).toHaveBeenCalledWith(room.id)
      expect(mock.create).not.toHaveBeenCalled()
      expect(mock.chat).not.toHaveBeenCalled()
      expect(mock.update).not.toHaveBeenCalled()
      expect(mock.actions.connect).toHaveBeenCalledWith(
        "group-chat:engineering",
        "codex",
        bound ? "D:/project" : "D:/scratch",
        undefined,
        17
      )
      expect(mock.sync).not.toHaveBeenCalled()
      expect(buildGroupChatInternalContext).toHaveBeenCalledWith(
        binding(current).room,
        {
          isFirstTurn: true,
          mentionMemberIds: ["review"],
        }
      )
      const [, blocks, options] = mock.actions.sendPrompt.mock.calls[0]
      expect(blocks).toEqual([{ type: "text", text: "@Reviewer check" }])
      expect(options).toMatchObject({
        expectedConnectionId: "acp-7",
        clientMessageId: runtimeSession()?.optimisticTurns[0].id,
        internalContext: expect.stringContaining("## 协作规则"),
        groupChatContext: {
          roomId: room.id,
          taskContent: "@Reviewer check",
          expectedBindingRev: "0",
        },
        trackTodoGoal: false,
      })
      expect(options?.internalContext).not.toContain("@Reviewer check")
      expect(runtimeSession()?.optimisticTurns[0].blocks).toEqual(blocks)
      expect(mock.receipt).toHaveBeenCalledWith(
        room.id,
        options?.clientMessageId
      )
      expect(screen.getByText("Transcript 17")).toBeInTheDocument()
      await endTurn()
      fireEvent.change(input, { target: { value: "continue" } })
      fireEvent.click(screen.getByRole("button", { name: "发送" }))
      await waitFor(() =>
        expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
      )
      expect(mock.bind).toHaveBeenCalledTimes(1)
      expect(buildGroupChatInternalContext).toHaveBeenLastCalledWith(
        expect.anything(),
        { isFirstTurn: false, mentionMemberIds: [] }
      )
    }
  )

  it("replaces the process-only local reply with the completed history once it arrives", async () => {
    mock.list.mockResolvedValue([room, otherRoom])
    mount()
    await screen.findByRole("textbox")
    submit("inspect the evidence")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    const sent = mock.actions.sendPrompt.mock.lastCall?.[2]
    const timestamp = new Date().toISOString()
    const live: LiveMessage = {
      id: "process-only",
      role: "assistant",
      startedAt: Date.now(),
      content: [{ type: "thinking", text: "Reading the task file" }],
    }
    act(() => {
      setConnection({ status: "prompting", liveMessage: live })
      emit({
        type: "user_message",
        connection_id: "acp-7",
        message_id: sent!.clientMessageId!,
        blocks: [{ type: "text", text: "inspect the evidence" }],
        seq: 1,
      })
    })
    expect(
      getTimelineTurns(17).filter(({ turn }) => turn.role === "user")
    ).toHaveLength(1)
    await endTurn()
    expectSettled()
    expect(runtimeSession()?.liveMessage).toBeNull()
    mock.history.mockResolvedValue(
      history(17, [
        {
          id: "parsed-user",
          role: "user",
          timestamp,
          blocks: [{ type: "text", text: "inspect the evidence" }],
        },
        {
          id: "parsed-assistant",
          role: "assistant",
          timestamp,
          blocks: [{ type: "text", text: "Here is the verified conclusion." }],
        },
      ])
    )
    fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
    fireEvent.click(screen.getByRole("button", { name: /^Engineering/ }))
    await waitFor(() =>
      expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
        "parsed-user",
        "parsed-assistant",
      ])
    )
    act(() => mock.sinks.get(roomKey)?.(live, true))
    expect(runtimeSession()?.liveMessage).toBeNull()
    expect(runtimeSession()?.optimisticTurns).toEqual([])
  })

  it("uses the saved room profiles and rules in the next prompt", async () => {
    const boundRoom = { ...room, conversationId: 17 }
    mock.list.mockResolvedValue([boundRoom])
    let saved = boundRoom
    mock.update.mockImplementation(
      async (_id, patch) => (saved = { ...saved, ...patch })
    )
    mount()
    await waitFor(() => expect(getInput()).toBeEnabled())

    await userEvent.click(screen.getByRole("tab", { name: "成员" }))
    const members = within(screen.getByRole("tabpanel", { name: "成员" }))
    const lead = members.getByText("Lead", { selector: "summary *" })
    fireEvent.click(lead)
    fireEvent.change(within(lead.closest("details")!).getByLabelText("人设"), {
      target: { value: "先列举证据再总结" },
    })
    fireEvent.click(members.getByRole("button", { name: "保存配置" }))
    expect(await screen.findByText("成员配置已保存")).toBeVisible()
    await userEvent.click(screen.getByRole("tab", { name: "协作规范" }))
    fireEvent.change(screen.getByRole("textbox", { name: "协作规范" }), {
      target: { value: "先查验收标准。" },
    })
    fireEvent.click(screen.getByRole("button", { name: "保存规则" }))
    expect(await screen.findByText("协作规则已保存")).toBeVisible()

    submit("Review the new draft.")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    const [, blocks, options] = mock.actions.sendPrompt.mock.lastCall!
    expect(blocks).toEqual([{ type: "text", text: "Review the new draft." }])
    expect(options?.internalContext).toContain("人设 先列举证据再总结")
    expect(options?.internalContext).toContain("先查验收标准。")
  })

  it("keeps the live reply when disk has only a partial and folds it on completion retry", async () => {
    mount()
    await screen.findByRole("textbox")
    submit("continue")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    const token = mock.actions.sendPrompt.mock.lastCall![2]!.clientMessageId!
    const timestamp = new Date().toISOString()
    const prompt = {
      id: token,
      timestamp,
      role: "user",
      blocks: [{ type: "text", text: "continue" }],
    } as const
    const partial = {
      id: "parsed-partial",
      timestamp,
      role: "assistant",
      blocks: [{ type: "text", text: "The reply" }],
    } as const
    act(() =>
      setConnection({
        status: "prompting",
        liveMessage: {
          id: "complete-wire",
          role: "assistant",
          startedAt: Date.now(),
          content: [{ type: "text", text: "The reply is complete." }],
        },
      })
    )
    const parsed = [
      { ...prompt, blocks: [...prompt.blocks] },
      { ...partial, blocks: [...partial.blocks] },
    ]
    const runtime = useConversationRuntimeStore.getState().actions
    mock.history.mockResolvedValue({
      ...history(17, parsed),
      in_flight_user_turn_id: token,
    })
    await act(async () =>
      runtime.refetchDetail(17, {
        preserveLive: true,
        reconcileGroupChat: true,
      })
    )
    await endTurn()
    await waitFor(() =>
      expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
        token,
        "live-17-complete-wire",
      ])
    )
    mock.history.mockResolvedValue(
      history(17, [
        { ...parsed[0], id: "parsed-continue" },
        {
          ...parsed[1],
          blocks: [{ type: "text", text: "The reply is complete." }],
        },
      ])
    )
    await waitFor(
      () =>
        expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
          "parsed-continue",
          "parsed-partial",
        ]),
      { timeout: 2500 }
    )
  })

  it("folds a completed round following a cancelled process-only round", async () => {
    mount()
    await screen.findByRole("textbox")
    submit("cancelled task")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    act(() =>
      setConnection({
        status: "prompting",
        liveMessage: {
          id: "cancelled-process",
          role: "assistant",
          startedAt: Date.now(),
          content: [{ type: "thinking", text: "Preparing to read" }],
        },
      })
    )
    await endTurn("cancelled")
    submit("follow-up")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
    )
    const timestamp = new Date().toISOString()
    mock.history.mockResolvedValue(
      history(17, [
        {
          id: "old-prompt",
          role: "user",
          timestamp,
          blocks: [{ type: "text", text: "cancelled task" }],
        },
        {
          id: "old-process",
          role: "assistant",
          timestamp,
          blocks: [{ type: "thinking", text: "Preparing to read" }],
        },
        {
          id: "new-prompt",
          role: "user",
          timestamp,
          blocks: [{ type: "text", text: "follow-up" }],
        },
        {
          id: "new-reply",
          role: "assistant",
          timestamp,
          blocks: [{ type: "text", text: "The follow-up is complete." }],
        },
      ])
    )
    await endTurn()
    await waitFor(() =>
      expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
        "old-prompt",
        "old-process",
        "new-prompt",
        "new-reply",
      ])
    )
  })

  it.each(["covered", "supplemented", "partial"] as const)(
    "waits for both rounds to reach disk when the first is %s",
    async (firstCoverage) => {
      const firstIsPartial = firstCoverage === "partial"
      const firstReply = parsedText(
        "reply-1",
        "assistant",
        firstCoverage === "covered"
          ? "First reply"
          : "First reply, with the persisted conclusion."
      )
      const secondReply = parsedText(
        "reply-2",
        "assistant",
        "Second final reply"
      )
      mount()
      await screen.findByRole("textbox")
      submit("first request")
      await waitFor(() =>
        expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
      )
      act(() =>
        setConnection({
          status: "prompting",
          liveMessage: {
            id: "first-wire",
            role: "assistant",
            startedAt: Date.now(),
            content: firstIsPartial
              ? [{ type: "thinking", text: "Collecting evidence" }]
              : [{ type: "text", text: "First reply" }],
          },
        })
      )
      await endTurn()
      submit("second request")
      await waitFor(() =>
        expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
      )
      act(() =>
        setConnection({
          status: "prompting",
          liveMessage: {
            id: "second-wire",
            role: "assistant",
            startedAt: Date.now(),
            content: [{ type: "thinking", text: "Reading evidence" }],
          },
        })
      )
      const disk: MessageTurn[] = [
        parsedText("user-1", "user", "first request"),
        firstIsPartial
          ? {
              ...firstReply,
              blocks: [{ type: "thinking", text: "Collecting evidence" }],
            }
          : firstReply,
        parsedText("user-2", "user", "second request"),
        {
          ...parsedText("process-2", "assistant", ""),
          blocks: [{ type: "thinking", text: "Reading evidence" }],
        },
      ]
      if (firstIsPartial) disk.push(secondReply)
      mock.history.mockResolvedValue(history(17, disk))
      await endTurn()
      expect(
        getTimelineTurns(17).filter(({ turn }) => turn.role === "user")
      ).toHaveLength(2)
      if (firstCoverage === "supplemented") {
        expect(
          getTimelineTurns(17).some(
            ({ turn }) => turn.source_turn_id === "reply-1"
          )
        ).toBe(true)
      }
      expect(runtimeSession()?.localTurns.length).toBeGreaterThan(0)
      const completeDisk = firstIsPartial
        ? [disk[0], firstReply, ...disk.slice(2)]
        : [...disk, secondReply]
      mock.history.mockResolvedValue(history(17, completeDisk))
      await waitFor(
        () =>
          expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
            "user-1",
            "reply-1",
            "user-2",
            "process-2",
            "reply-2",
          ]),
        { timeout: 2500 }
      )
    }
  )

  it("keeps an older local reply when only the next round has reached disk", async () => {
    mount()
    await screen.findByRole("textbox")
    submit("first request")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    act(() =>
      setConnection({
        status: "prompting",
        liveMessage: {
          id: "first-live-only",
          role: "assistant",
          startedAt: Date.now(),
          content: [
            { type: "text", text: "First reply from the live stream." },
          ],
        },
      })
    )
    await endTurn("cancelled")
    submit("second request")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
    )
    act(() =>
      setConnection({
        status: "prompting",
        liveMessage: {
          id: "second-process",
          role: "assistant",
          startedAt: Date.now(),
          content: [{ type: "thinking", text: "Reading second file." }],
        },
      })
    )
    const timestamp = new Date().toISOString()
    mock.history.mockResolvedValue(
      history(17, [
        {
          id: "disk-prompt-two",
          role: "user",
          timestamp,
          blocks: [{ type: "text", text: "second request" }],
        },
        {
          id: "disk-reply-two",
          role: "assistant",
          timestamp,
          blocks: [{ type: "text", text: "Second final reply from disk." }],
        },
      ])
    )
    const runtime = useConversationRuntimeStore.getState().actions
    await act(async () =>
      runtime.refetchDetail(17, {
        preserveLive: true,
        reconcileGroupChat: true,
      })
    )
    const inFlight = getTimelineTurns(17)
    expect(inFlight.filter(({ turn }) => turn.role === "user")).toHaveLength(2)
    expect(inFlight[inFlight.length - 1]?.phase).toBe("streaming")

    await endTurn()
    await waitFor(() => {
      const turns = getTimelineTurns(17)
      expect(
        turns.flatMap(({ turn }) =>
          turn.blocks.map((block) =>
            block.type === "text" ? block.text : block.type
          )
        )
      ).toEqual([
        "first request",
        "First reply from the live stream.",
        "second request",
        "Second final reply from disk.",
      ])
      expect(turns.some(({ phase }) => phase !== "persisted")).toBe(false)
    })
  })
  it("projects real SOP headings and opens their output from the round strip", async () => {
    mock.list.mockResolvedValue([{ ...room, mode: "team", conversationId: 17 }])
    mock.history.mockResolvedValue(
      history(17, [
        {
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
      ])
    )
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
    expect(await screen.findByText(/Review complete/)).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: /主理人 · Lead/ }))
    expect(screen.getByText("Transcript 17")).toBeInTheDocument()
    fireEvent.click(screen.getByText(/^累计历史轮数/))
    fireEvent.click(screen.getByText("outputs/report.md"))
    expect(await screen.findByText("Final report")).toBeInTheDocument()
  })
  it("keeps the draft and retries the original binding after a write failure", async () => {
    mock.bind.mockRejectedValueOnce(new Error("binding failed"))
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
    expect(mock.create).not.toHaveBeenCalled()
    expect(mock.bind).toHaveBeenCalledTimes(2)
  })
  it("collects the durable round without a frontend feedback channel and restores progress on reopen", async () => {
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    mock.getRoomRun.mockResolvedValue(activeRun)
    const collecting: GroupChatRunSnapshot = {
      ...activeRun,
      stateRev: "9007199254740993",
      state: "collecting",
    }
    mock.collect.mockImplementation(async () => {
      mock.getRoomRun.mockResolvedValue(collecting)
      return collecting
    })
    const page = mount()
    fireEvent.click(await screen.findByRole("button", { name: "立即收束" }))
    expect(mock.collect).toHaveBeenCalledWith({
      roomId: room.id,
      runId: "engineering-first",
      generation: "9007199254740992",
      requestId: expect.any(String),
    })
    expect(await screen.findByText(/正在收束.*剩余在途.*2/)).toBeInTheDocument()
    expect(mock.feedback).not.toHaveBeenCalled()
    expect(screen.getByRole("button", { name: "立即收束" })).toBeDisabled()

    page.unmount()
    mount()
    expect(await screen.findByText(/正在收束.*剩余在途.*2/)).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "停止本轮" })).toBeEnabled()
  })

  it("refreshes the run after a send even if it missed the change event", async () => {
    mount()
    await screen.findByRole("textbox")
    await waitFor(() => expect(mock.getRoomRun).toHaveBeenCalledWith(room.id))
    mock.actions.sendPrompt.mockImplementationOnce(async () => {
      mock.getRoomRun.mockResolvedValue(activeRun)
      return true
    })
    submit("Start a round")
    expect(
      await screen.findByRole("button", { name: "停止本轮" })
    ).toBeEnabled()
  })

  it.each(["room_collecting", "room_stopping"])(
    "restores the composer draft after a %s send rejection",
    async (code) => {
      mock.actions.sendPrompt.mockRejectedValueOnce({
        code,
        message: "The room is finishing its previous round",
      })
      mount()
      await screen.findByRole("textbox")
      const input = submit("Keep this while the round finishes")
      expect(await screen.findByRole("alert")).toHaveTextContent(
        "The room is finishing its previous round"
      )
      expect(input).toHaveValue("Keep this while the round finishes")
      expect(input).toBeEnabled()
      expect(mock.receipt).not.toHaveBeenCalled()
    }
  )

  it("keeps a late response for the previous room out of the selected room", async () => {
    const { promise, resolve } = deferredRun()
    mock.list.mockResolvedValue([room, otherRoom])
    mock.getRoomRun.mockImplementation((id: string) =>
      id === room.id
        ? promise
        : Promise.resolve({ ...activeRun, runId: "design-first" })
    )
    mount()
    await waitFor(() => expect(mock.getRoomRun).toHaveBeenCalledWith(room.id))
    fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
    const stop = await screen.findByRole("button", { name: "停止本轮" })
    mock.stopRound.mockResolvedValue({
      ...activeRun,
      runId: "design-first",
      state: "stopped",
      stateRev: "9007199254740993",
      remainingCount: 0,
    })
    await act(async () => resolve({ ...activeRun, state: "collecting" }))
    expect(screen.queryByText(/正在收束/)).not.toBeInTheDocument()
    fireEvent.click(stop)
    expect(mock.stopRound).toHaveBeenCalledWith(
      expect.objectContaining({ roomId: otherRoom.id, runId: "design-first" })
    )
    expect(await screen.findByText("本轮已停止")).toBeInTheDocument()
  })

  it("coalesces a burst of run changes into a single follow-up read for the visible room", async () => {
    mock.getRoomRun.mockResolvedValue(activeRun)
    mount()
    await screen.findByRole("button", { name: "停止本轮" })
    const { promise, resolve } = deferredRun()
    mock.getRoomRun.mockReturnValueOnce(promise)
    const before = mock.getRoomRun.mock.calls.length
    act(() => emitRunChange(otherRoom.id))
    expect(mock.getRoomRun).toHaveBeenCalledTimes(before)
    act(() => {
      emitRunChange(room.id)
      emitRunChange(room.id)
      emitRunChange(room.id)
    })
    expect(mock.getRoomRun).toHaveBeenCalledTimes(before + 1)
    await act(async () => resolve(activeRun))
    expect(mock.getRoomRun).toHaveBeenCalledTimes(before + 2)
  })

  it("refreshes a visible open round at a low frequency until the round stops", async () => {
    mock.getRoomRun.mockResolvedValue(activeRun)
    const hidden = vi.spyOn(document, "hidden", "get")
    vi.useFakeTimers()
    try {
      await act(async () => {
        mount()
      })
      expect(screen.getByRole("button", { name: "停止本轮" })).toBeEnabled()
      const before = mock.getRoomRun.mock.calls.length
      const stopping: GroupChatRunSnapshot = {
        ...activeRun,
        state: "stopping",
        stateRev: "9007199254740993",
      }
      mock.getRoomRun.mockResolvedValue(stopping)
      await act(async () => vi.advanceTimersByTimeAsync(3999))
      expect(mock.getRoomRun).toHaveBeenCalledTimes(before)
      await act(async () => vi.advanceTimersByTimeAsync(1))
      expect(screen.getByText(/正在停止.*剩余在途.*2/)).toBeInTheDocument()

      mock.getRoomRun.mockResolvedValue({ ...stopping, remainingCount: 1 })
      await act(async () => vi.advanceTimersByTimeAsync(4000))
      expect(screen.getByText(/正在停止.*剩余在途.*1/)).toBeInTheDocument()

      hidden.mockReturnValue(true)
      act(() => document.dispatchEvent(new Event("visibilitychange")))
      const whileHidden = mock.getRoomRun.mock.calls.length
      await act(async () => vi.advanceTimersByTimeAsync(8000))
      expect(mock.getRoomRun).toHaveBeenCalledTimes(whileHidden)

      hidden.mockReturnValue(false)
      mock.getRoomRun.mockResolvedValue({
        ...stopping,
        state: "stopped",
        stateRev: "9007199254740994",
        remainingCount: 0,
      })
      await act(async () => {
        document.dispatchEvent(new Event("visibilitychange"))
      })
      expect(screen.getByText("本轮已停止")).toBeInTheDocument()
      await act(async () => vi.advanceTimersByTimeAsync(8000))
      expect(mock.getRoomRun).toHaveBeenCalledTimes(whileHidden + 1)
    } finally {
      cleanup()
      hidden.mockRestore()
      vi.useRealTimers()
    }
  })

  it("submits plain Enter once and recognizes a member before a newline", async () => {
    mount()
    const input = await screen.findByRole("textbox")
    fireEvent.change(input, { target: { value: "@Reviewer\ncheck this" } })
    expect(fireEvent.keyDown(input, { key: "Enter" })).toBe(false)
    fireEvent.keyDown(input, { key: "Enter", repeat: true })
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    expect(
      mock.actions.sendPrompt.mock.lastCall?.[2]?.groupChatContext
    ).toEqual({
      roomId: room.id,
      taskContent: "@Reviewer\ncheck this",
      expectedBindingRev: "0",
      mentionMemberIds: ["review"],
    })
    expect(buildGroupChatInternalContext).toHaveBeenCalledWith(binding().room, {
      isFirstTurn: true,
      mentionMemberIds: ["review"],
    })
    expect(input).toHaveValue("")
  })

  it("inserts a newline with Shift+Enter", async () => {
    mount()
    const input = await screen.findByRole("textbox")
    const user = userEvent.setup()
    await user.type(input, "first{Shift>}{Enter}{/Shift}second")
    expect(input).toHaveValue("first\nsecond")
    expect(mock.actions.sendPrompt).not.toHaveBeenCalled()
  })

  it("lets the IME confirm composition, including keyCode 229 after compositionend", async () => {
    mount()
    const input = await screen.findByRole("textbox")
    fireEvent.change(input, { target: { value: "继续审查" } })
    fireEvent.compositionStart(input)
    expect(fireEvent.keyDown(input, { key: "Enter" })).toBe(true)
    fireEvent.compositionEnd(input)
    expect(fireEvent.keyDown(input, { key: "Enter", keyCode: 229 })).toBe(true)
    expect(mock.sync).not.toHaveBeenCalled()
    fireEvent.keyDown(input, { key: "Enter" })
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
  })

  it("rejects blank, disabled, modified and repeated submissions", async () => {
    mount()
    const input = await screen.findByRole("textbox")
    submit(" \n ")
    expect(fireEvent.keyDown(input, { key: "Enter" })).toBe(false)
    fireEvent.change(input, { target: { value: "review" } })
    expect(fireEvent.keyDown(input, { key: "Enter", repeat: true })).toBe(false)
    for (const modifier of ["altKey", "ctrlKey", "metaKey"]) {
      expect(fireEvent.keyDown(input, { key: "Enter", [modifier]: true })).toBe(
        true
      )
    }
    expect(mock.create).not.toHaveBeenCalled()
    act(() => setConnection({ status: "prompting" }))
    expect(input).toBeDisabled()
    expect(screen.getByRole("button", { name: "发送" })).toBeDisabled()
    fireEvent.keyDown(input, { key: "Enter" })
    fireEvent.submit(input.closest("form")!)
    expect(mock.create).not.toHaveBeenCalled()
    expect(mock.actions.sendPrompt).not.toHaveBeenCalled()
  })

  it("waits for connected status and live selectors before touching the task or runtime", async () => {
    mock.actions.connect.mockImplementationOnce(async () => {
      setConnection({ status: "connecting", selectorsReady: false })
    })
    mount()
    await screen.findByRole("textbox")
    submit("slow connection")
    expect(screen.getByText("slow connection")).toBeVisible()
    expect(runtimeSession(0)).toBeUndefined()
    await waitFor(() => expect(mock.actions.connect).toHaveBeenCalledTimes(1))
    expect(mock.sync).not.toHaveBeenCalled()
    expectSettled()
    act(() => setConnection({ status: "connected" }))
    expect(mock.sync).not.toHaveBeenCalled()
    expectSettled()
    act(() => setConnection({ selectorsReady: true }))
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    expect(screen.queryByText("slow connection")).toBeNull()
    expect(runtimeSession()?.optimisticTurns[0]?.id).toBe(
      mock.actions.sendPrompt.mock.lastCall?.[2]?.clientMessageId
    )
    expect(mock.sync).not.toHaveBeenCalled()
    expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    await endTurn()
    expectSettled()
  })

  it("shows the local bubble when submitting during a bound room's cold handshake", async () => {
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    mock.actions.connect.mockImplementationOnce(async () => {
      setConnection({ status: "connecting", selectorsReady: false })
    })
    mount()
    await waitFor(() => expect(mock.actions.connect).toHaveBeenCalledOnce())
    submit("During resume")
    expect(screen.getByText("During resume")).toBeVisible()
    expect(mock.bind).not.toHaveBeenCalled()
    expectSettled()
    act(() => setConnection({ status: "connected", selectorsReady: true }))
    await waitFor(() => expect(mock.actions.sendPrompt).toHaveBeenCalledOnce())
    expect(screen.queryByText("During resume")).not.toBeInTheDocument()
    expect(runtimeSession()?.optimisticTurns[0]?.id).toBe(
      mock.actions.sendPrompt.mock.lastCall?.[2]?.clientMessageId
    )
    await endTurn()
  })

  it("renders one bubble at dispatch and never restores an acknowledged draft", async () => {
    mock.renderOptimistic = true
    let rejectSend!: (cause: unknown) => void
    let bubbleCountAtDispatch = 0
    mock.actions.sendPrompt.mockImplementationOnce(
      () =>
        new Promise((_, reject) => {
          bubbleCountAtDispatch = screen.getAllByText("one bubble").length
          rejectSend = reject
        })
    )
    mount()
    await screen.findByRole("textbox")
    const input = submit("one bubble")
    expect(screen.getAllByText("one bubble")).toHaveLength(1)
    await waitFor(() => expect(mock.actions.sendPrompt).toHaveBeenCalledOnce())
    expect(bubbleCountAtDispatch).toBe(1)
    const token = mock.actions.sendPrompt.mock.lastCall![2]!.clientMessageId!
    await act(async () => {
      emit({
        type: "user_message",
        seq: 12,
        connection_id: mock.connections.get(roomKey)!.connectionId,
        message_id: token,
        blocks: [{ type: "text", text: "one bubble" }],
      })
      rejectSend({ code: "group_chat_not_sent", message: "late error" })
    })
    await waitFor(() =>
      expect(mock.receipt).toHaveBeenCalledWith(room.id, token)
    )
    expect(input).toHaveValue("")
    await endTurn()
  })

  it("shows the dispatched bubble in the lead timeline when sending from a member view", async () => {
    mock.renderOptimistic = true
    let bubblesAtDispatch = 0
    mock.actions.sendPrompt.mockImplementationOnce(async () => {
      bubblesAtDispatch = screen.queryAllByText(
        "Review from the member view"
      ).length
      expect.soft(screen.queryAllByRole("status")).toHaveLength(0)
      expect.soft(screen.queryByText("Transcript 17")).toBeVisible()
      return true
    })
    mount()
    const reviewer = await screen.findByRole("button", {
      name: /Reviewer/,
      pressed: false,
    })
    fireEvent.click(reviewer)
    expect(reviewer).toHaveAttribute("aria-pressed", "true")

    submit("Review from the member view")
    expect(screen.getByText("Review from the member view")).toBeVisible()
    await waitFor(() => expect(mock.actions.sendPrompt).toHaveBeenCalledOnce())
    expect(bubblesAtDispatch).toBe(1)
    expect(reviewer).toHaveAttribute("aria-pressed", "false")
    expect(screen.getByText("Transcript 17")).toBeVisible()
    await endTurn()
  })

  it.each(["cancel", "switch"] as const)(
    "invalidates a late binding on %s and keeps a newer draft version",
    async (stop) => {
      let finish!: (saved: ReturnType<typeof binding>) => void
      mock.bind.mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            finish = resolve
          })
      )
      mock.list.mockResolvedValue([
        room,
        { ...room, id: "other", title: "Design" },
      ])
      mount()
      await screen.findByRole("textbox")
      const input = submit("Original draft")
      expect(screen.getByText("Original draft")).toBeVisible()
      // An edit that returns to empty still belongs to a new draft version.
      fireEvent.change(input, { target: { value: "New draft" } })
      fireEvent.change(input, { target: { value: "" } })
      if (stop === "cancel") {
        fireEvent.click(
          within(screen.getByRole("main")).getByRole("button", { name: "取消" })
        )
      } else {
        fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
        fireEvent.click(screen.getByRole("button", { name: /^Engineering/ }))
      }
      await act(async () => finish(binding()))
      expect(screen.queryByText("Original draft")).not.toBeInTheDocument()
      expect(getInput()).toHaveValue("")
      expect(mock.actions.connect).not.toHaveBeenCalled()
      expect(mock.actions.sendPrompt).not.toHaveBeenCalled()
    }
  )

  it("heals a missing conversation when opening a room and binds lazily on submit", async () => {
    mock.list.mockResolvedValue([{ ...room, conversationId: 42 }])
    mock.history.mockImplementation(async (id: number) => {
      if (id === 42) throw Error("Conversation not found")
      return history(id)
    })
    mock.existingBinding.mockResolvedValueOnce(null)
    mount()
    await waitFor(() =>
      expect(mock.existingBinding).toHaveBeenCalledWith(room.id)
    )
    await waitFor(() => expect(screen.queryByText("Transcript 42")).toBeNull())
    expect(mock.bind).not.toHaveBeenCalled()
    submit("Rebuild the binding")
    await waitFor(() => expect(mock.actions.sendPrompt).toHaveBeenCalledOnce())
    expect(mock.bind).toHaveBeenCalledWith(room.id)
    expect(mock.actions.sendPrompt.mock.lastCall?.[2]?.conversationId).toBe(17)
    await endTurn()
  })

  it("also waits for a handshake that resolves after publishing a ready connection", async () => {
    let finishConnect: () => void = () => {}
    mock.actions.connect.mockImplementationOnce(() => {
      setConnection({ status: "connected", selectorsReady: true })
      return new Promise<void>((resolve) => {
        finishConnect = resolve
      })
    })
    mount()
    await screen.findByRole("textbox")
    submit("check the handshake")
    await waitFor(() => expect(mock.actions.connect).toHaveBeenCalledTimes(1))
    expect(mock.sync).not.toHaveBeenCalled()
    await act(async () => finishConnect())
    expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    await endTurn()
  })

  it.each([
    ["a disconnected entry", { status: "disconnected" }],
    ["a history load error", { loadError: "history failure" }],
    ["a removed entry", null],
  ] as const)(
    "aborts a handshake with %s before writing the task",
    async (_case, failure) => {
      mock.actions.connect.mockImplementationOnce(async () => {
        setConnection({ status: "connecting", selectorsReady: false })
      })
      mount()
      await screen.findByRole("textbox")
      const input = submit("handshake draft")
      await waitFor(() => expect(mock.actions.connect).toHaveBeenCalledTimes(1))
      act(() => setConnection(failure))
      expect(await screen.findByRole("alert")).toBeInTheDocument()
      expect(mock.sync).not.toHaveBeenCalled()
      expect(getTimelineTurns(17)).toEqual([])
      expectSettled()
      expect(input).toHaveValue("handshake draft")
    }
  )

  it("restores the draft when the connect call never returns before the handshake timeout", async () => {
    mock.actions.connect.mockImplementationOnce(() => new Promise(() => {}))
    mount()
    await screen.findByRole("textbox")
    vi.useFakeTimers()
    try {
      let input: HTMLTextAreaElement | undefined
      await act(async () => {
        input = submit("timed out draft")
      })
      expect(mock.actions.connect).toHaveBeenCalledTimes(1)
      await act(async () => {
        await vi.advanceTimersByTimeAsync(60_000)
      })
      expect(screen.getByRole("alert")).toHaveTextContent(/握手超时/)
      expect(mock.sync).not.toHaveBeenCalled()
      expectSettled()
      expect(input).toHaveValue("timed out draft")
      expect(input).toBeEnabled()
    } finally {
      vi.useRealTimers()
    }
  })

  it("restores the original draft when the queued send reports task.md publication failed", async () => {
    mock.receiptStatus = "queued"
    mount()
    await screen.findByRole("textbox")
    const input = submit("review after a write failure")
    await waitFor(() => expect(mock.receipt).toHaveBeenCalledTimes(1))
    const token = mock.actions.sendPrompt.mock.lastCall?.[2]?.clientMessageId
    mock.receipt.mockResolvedValueOnce({
      conversationId: 17,
      connectionId: "acp-7",
      status: "not_sent",
      message: "task.md write failed",
    })
    await endTurn("rejected")
    expect(mock.receipt).toHaveBeenLastCalledWith(room.id, token)
    expect(mock.sync).not.toHaveBeenCalled()
    expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    expect(getTimelineTurns(17)).toEqual([])
    expectSettled()
    expect(input).toHaveValue("review after a write failure")
    expect(screen.getByRole("alert")).toHaveTextContent("task.md write failed")
  })

  it("queries after disconnect with the same token and never resends a delivery-unknown request", async () => {
    mock.receiptStatus = "attempted"
    mount()
    await screen.findByRole("textbox")
    const input = submit("possibly delivered")
    await waitFor(() => expect(mock.receipt).toHaveBeenCalledTimes(1))
    const token = mock.actions.sendPrompt.mock.lastCall?.[2]?.clientMessageId
    await act(async () => setConnection({ status: "disconnected" }))
    expect(screen.getByRole("alert")).toHaveTextContent(/送达状态未确认/)
    expect(input).toHaveValue("")
    expect(mock.receipt).toHaveBeenLastCalledWith(room.id, token)
    mock.receiptStatus = "delivery_unknown"
    fireEvent.click(screen.getByRole("button", { name: "查询发送回执" }))
    await waitFor(() => expectSettled())
    expect(screen.getByRole("alert")).toHaveTextContent(/送达状态未确认/)
    expect(input).toHaveValue("")
    expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
  })

  it("restores the draft on a definitive pre-enqueue failure even without a receipt", async () => {
    mock.actions.sendPrompt.mockRejectedValueOnce({
      code: "group_chat_not_sent",
      message: "The receipt ledger could not be opened",
    })
    mock.receipt.mockResolvedValue(null)
    mount()
    await screen.findByRole("textbox")
    const input = submit("Keep this draft")
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "The receipt ledger could not be opened"
    )
    expectSettled()
    expect(input).toHaveValue("Keep this draft")
    expect(input).toBeEnabled()
    expect(mock.receipt).not.toHaveBeenCalled()
  })

  it("unlocks the composer on Stop while the agent's cancellation receipt is still in flight", async () => {
    mock.receiptStatus = "attempted"
    mount()
    await screen.findByRole("textbox")
    const input = submit("Stop this operation")
    await waitFor(() => expect(mock.receipt).toHaveBeenCalledTimes(1))
    await endTurn("cancelled")
    expect(input).toBeEnabled()
    expect(input).toHaveValue("")
    expectSettled()
    expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
  })

  it("refreshes a stale first connection and only resends when the user submits the draft again", async () => {
    mock.actions.sendPrompt.mockRejectedValueOnce({
      code: "group_chat_session_changed",
      message: "Another window bound the room",
    })
    mock.history.mockImplementation(async (id: number) => {
      const detail = history(id)
      detail.summary.external_id = "winning-session"
      return detail
    })
    mount()
    await screen.findByRole("textbox")
    const input = submit("Keep my request")
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Another window bound the room"
    )
    expect(input).toHaveValue("Keep my request")
    expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    fireEvent.click(screen.getByRole("button", { name: "发送" }))
    await waitFor(() =>
      expect(mock.actions.connect).toHaveBeenLastCalledWith(
        roomKey,
        "codex",
        "D:/project",
        "winning-session",
        17
      )
    )
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
    )
  })

  it("reopens a workspace-only room using its bound scratch directory", async () => {
    mock.list.mockResolvedValue([
      { ...room, folderId: null, conversationId: 17 },
    ])
    mock.history.mockImplementation(async (id: number) => {
      const detail = history(id)
      detail.summary.folder_id = 8
      return detail
    })
    mount()
    await waitFor(() =>
      expect(mock.actions.connect).toHaveBeenCalledWith(
        roomKey,
        "codex",
        "D:/scratch",
        "existing",
        17
      )
    )
  })

  it("uses the other window's existing conversation and association state returned by binding", async () => {
    mock.bind.mockResolvedValue({
      ...binding(),
      room: { ...room, conversationId: 99 },
      conversationId: 99,
      firstTurn: false,
      sessionId: "other-window-session",
    })
    mount()
    await screen.findByRole("textbox")
    submit("continue this room")
    await waitFor(() =>
      expect(mock.actions.connect).toHaveBeenCalledWith(
        roomKey,
        "codex",
        "D:/project",
        "other-window-session",
        99
      )
    )
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledWith(
        roomKey,
        expect.any(Array),
        expect.objectContaining({ conversationId: 99 })
      )
    )
    expect(buildGroupChatInternalContext).toHaveBeenCalledWith(
      expect.objectContaining({ conversationId: 99 }),
      { isFirstTurn: false, mentionMemberIds: [] }
    )
  })

  it("stops while collect is pending and follows the authoritative remaining count", async () => {
    const { promise, resolve } = deferredRun()
    mock.getRoomRun.mockResolvedValue(activeRun)
    mock.collect.mockReturnValue(promise)
    const stopping: GroupChatRunSnapshot = {
      ...activeRun,
      stateRev: "9007199254740994",
      state: "stopping",
    }
    mock.stopRound.mockImplementation(async () => {
      mock.getRoomRun.mockResolvedValue(stopping)
      return stopping
    })
    mount()
    const collect = await screen.findByRole("button", { name: "立即收束" })
    const stop = screen.getByRole("button", { name: "停止本轮" })
    fireEvent.click(collect)
    fireEvent.click(collect)
    expect(mock.collect).toHaveBeenCalledTimes(1)
    expect(collect).toBeDisabled()
    expect(stop).toBeEnabled()
    fireEvent.click(stop)
    expect(mock.stopRound).toHaveBeenCalledWith({
      roomId: room.id,
      runId: "engineering-first",
      generation: "9007199254740992",
      requestId: expect.any(String),
    })
    expect(mock.actions.cancel).not.toHaveBeenCalled()
    expect(mock.stopRound.mock.lastCall?.[0].requestId).not.toBe(
      mock.collect.mock.lastCall?.[0].requestId
    )
    expect(await screen.findByText(/正在停止.*剩余在途.*2/)).toBeInTheDocument()
    await act(async () =>
      resolve({
        ...activeRun,
        stateRev: "9007199254740993",
        state: "collecting",
      })
    )
    expect(stop).toBeDisabled()
    expect(screen.queryByText(/正在收束/)).not.toBeInTheDocument()

    mock.getRoomRun.mockResolvedValue({
      ...stopping,
      stateRev: "9007199254740995",
      remainingCount: 1,
    })
    act(() => emitRunChange(room.id))
    expect(await screen.findByText(/正在停止.*剩余在途.*1/)).toBeInTheDocument()
    mock.getRoomRun.mockResolvedValue({
      ...stopping,
      stateRev: "9007199254740996",
      state: "stopped",
      remainingCount: 0,
    })
    act(() => {
      for (const ready of mock.transportReady) ready()
    })
    expect(await screen.findByText("本轮已停止")).toBeInTheDocument()
    expect(stop).not.toBeInTheDocument()
  })

  it("joins a connection attempt while the old connection still shows an error", async () => {
    mount()
    await screen.findByRole("textbox")
    act(() => {
      setConnection({ status: "error", error: "old connection failed" })
      setConnectPending(true)
    })
    await act(async () => submit("wait for the replacement"))
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
    expect(mock.sync).not.toHaveBeenCalled()
    act(() => {
      setConnection({
        connectionId: "replacement",
        status: "connected",
        error: null,
      })
      setConnectPending(false)
    })
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledWith(
        roomKey,
        expect.any(Array),
        expect.objectContaining({ expectedConnectionId: "replacement" })
      )
    )
    expect(mock.actions.connect).not.toHaveBeenCalled()
    await endTurn()
    expectSettled()
  })

  it("exposes Gemini handshake auth recovery without writing the task or adding a pending reply", async () => {
    const gemini = {
      ...room,
      lead: { ...room.lead, agentType: "gemini" as const },
    }
    mock.list.mockResolvedValue([gemini])
    mock.bind.mockResolvedValue(binding(gemini))
    mock.actions.connect.mockImplementationOnce(async () => {
      setConnection({
        agentType: "gemini",
        status: "connecting",
        selectorsReady: false,
      })
    })
    mount()
    await screen.findByRole("textbox")
    const input = submit("  @Reviewer\nreview with Gemini  ")
    await waitFor(() => expect(mock.actions.connect).toHaveBeenCalledTimes(1))
    const authError = "Gemini CLI needs to sign in"
    act(() => {
      setConnection({ error: authError })
      emit({
        type: "error",
        connection_id: "acp-7",
        agent_type: "gemini",
        code: "agent_auth_required",
        message: authError,
        seq: 1,
      })
    })
    expect(await screen.findByRole("alert")).toHaveTextContent(authError)
    expect(mock.sync).not.toHaveBeenCalled()
    expect(mock.actions.sendPrompt).not.toHaveBeenCalled()
    expect(getTimelineTurns(17)).toEqual([])
    expectSettled()
    expect(input).toHaveValue("  @Reviewer\nreview with Gemini  ")
    fireEvent.click(
      screen.getByRole("button", {
        name: messages.Folder.chat.acpConnections.actions.openAgentsSettings,
      })
    )
    expect(mock.settings).toHaveBeenCalledWith("agents", {
      agentType: "gemini",
    })
    fireEvent.click(screen.getByRole("button", { name: /^智能体连接：/ }))
    fireEvent.click(await screen.findByRole("button", { name: "重新连接" }))
    await waitFor(() =>
      expect(mock.actions.connect).toHaveBeenLastCalledWith(
        roomKey,
        "gemini",
        "D:/project",
        "existing",
        17
      )
    )
    expect(input).toHaveValue("  @Reviewer\nreview with Gemini  ")
  })

  it("reloads history and reconnects to the bound conversation after session/load fails", async () => {
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    mock.actions.connect.mockImplementationOnce(async () => {
      setConnection({ status: "connected", loadError: "history unavailable" })
    })
    mount()
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "history unavailable"
    )
    expect(screen.getByText("Transcript 17")).toBeInTheDocument()
    const priorReads = mock.history.mock.calls.length
    fireEvent.click(screen.getByRole("button", { name: "重新加载" }))
    await waitFor(() => expect(mock.actions.connect).toHaveBeenCalledTimes(2))
    expect(mock.actions.clearAcpLoadError).toHaveBeenCalledWith(roomKey)
    expect(mock.history.mock.calls.length).toBeGreaterThan(priorReads)
    expect(mock.actions.connect).toHaveBeenLastCalledWith(
      roomKey,
      "codex",
      "D:/project",
      "existing",
      17
    )
    expect(screen.queryByText("history unavailable")).not.toBeInTheDocument()
  })

  it("times out a stalled history reload and allows another reconnect", async () => {
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    mock.actions.connect.mockImplementationOnce(async () => {
      setConnection({ status: "connected", loadError: "history unavailable" })
    })
    mount()
    const reload = await screen.findByRole("button", { name: "重新加载" })
    await waitFor(() => expect(reload).toBeEnabled())
    mock.history.mockImplementationOnce(() => new Promise(() => {}))

    vi.useFakeTimers()
    try {
      await act(async () => fireEvent.click(reload))
      expect(getInput()).toBeDisabled()
      await act(async () => {
        await vi.advanceTimersByTimeAsync(60_000)
      })
      expect(screen.getByRole("alert")).toHaveTextContent(/超时/)
      expect(getInput()).toBeEnabled()

      fireEvent.click(screen.getByRole("button", { name: /^智能体连接：/ }))
      await act(async () =>
        fireEvent.click(screen.getByRole("button", { name: "重新连接" }))
      )
      expect(mock.actions.reconnect).toHaveBeenCalledWith(roomKey)
      expect(getInput()).toBeEnabled()
      expect(runtimeSession()?.detailLoading).toBe(false)
      expect(screen.queryByRole("alert")).not.toBeInTheDocument()
    } finally {
      vi.useRealTimers()
    }
  })

  it("releases a reconnect wait and its subscription on leaving the page", async () => {
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    const { unmount } = mount()
    await waitFor(() => expect(getInput()).toBeEnabled())
    act(() => {
      setConnection({ status: "error", error: "old connection failed" })
      setConnectPending(true)
    })
    fireEvent.click(screen.getByRole("button", { name: /智能体连接/ }))
    const reconnect = await screen.findByRole("button", { name: "重新连接" })
    const listeners = mock.listeners.get(roomKey)?.size ?? 0
    vi.useFakeTimers()
    const schedule = vi.spyOn(globalThis, "setTimeout")
    const cancel = vi.spyOn(globalThis, "clearTimeout")
    try {
      await act(async () => fireEvent.click(reconnect))
      expect(mock.actions.reconnect).not.toHaveBeenCalled()
      expect(mock.listeners.get(roomKey)?.size).toBe(listeners + 1)
      const timeout = schedule.mock.calls.findIndex(([, ms]) => ms === 60_000)
      expect(timeout).toBeGreaterThanOrEqual(0)
      await act(async () => unmount())
      expect(mock.listeners.get(roomKey)?.size).toBe(0)
      expect(cancel).toHaveBeenCalledWith(schedule.mock.results[timeout].value)
    } finally {
      schedule.mockRestore()
      cancel.mockRestore()
      vi.useRealTimers()
    }
  })

  it("shows the room's retry incident and dismisses it for that connection", async () => {
    mount()
    await screen.findByRole("textbox")
    act(() =>
      setConnection({
        status: "prompting",
        claudeApiRetry: {
          sessionId: "existing",
          attempt: 1,
          maxRetries: 5,
          error: "overloaded",
          errorStatus: 529,
          retryDelayMs: 1000,
          reportsError: true,
        },
        sessionFailures: [
          {
            id: "retry-1",
            revision: 1,
            category: "connection",
            severity: "warning",
            title: "Reconnecting... 1/5",
            actions: [],
            resolved: false,
          },
        ],
      })
    )
    expect(screen.getByRole("status")).toHaveTextContent("overloaded")
    act(() => setConnection({ claudeApiRetry: null }))
    expect(screen.getByRole("status")).toHaveTextContent("Reconnecting... 1/5")
    fireEvent.click(
      screen.getByRole("button", {
        name: messages.Folder.chat.sessionFailure.dismiss,
      })
    )
    expect(mock.actions.dismissSessionFailures).toHaveBeenCalledWith(roomKey, [
      "retry-1",
    ])
  })

  it.each(["false", "throw"] as const)(
    "rolls back the runtime and draft when sendPrompt returns %s",
    async (mode) => {
      let finishSend: () => void = () => {}
      mock.actions.sendPrompt.mockImplementationOnce(
        () =>
          new Promise<boolean>((resolve, reject) => {
            finishSend = () => {
              if (mode === "false") resolve(false)
              else reject(new Error("could not enqueue"))
            }
          })
      )
      mount()
      await screen.findByRole("textbox")
      const input = submit("review again")
      await waitFor(() =>
        expect(runtimeSession()?.syncState).toBe("awaiting_persist")
      )
      mock.receiptStatus = "not_sent"
      await act(async () => finishSend())
      expect(await screen.findByRole("alert")).toBeInTheDocument()
      expectSettled()
      expect(getTimelineTurns(17)).toEqual([])
      expect(input).toHaveValue("review again")
      mock.receiptStatus = "received"
      fireEvent.click(screen.getByRole("button", { name: "发送" }))
      await waitFor(() =>
        expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
      )
      expect(buildGroupChatInternalContext).toHaveBeenLastCalledWith(
        expect.anything(),
        { isFirstTurn: true, mentionMemberIds: [] }
      )
      await endTurn()
    }
  )

  it("rolls back an admitted turn on removal, leaving newer input intact", async () => {
    mount()
    await screen.findByRole("textbox")
    const input = submit("first try")
    await waitFor(() =>
      expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    )
    expect(input).toHaveValue("")
    fireEvent.change(input, { target: { value: "newer draft" } })
    mock.receiptStatus = "not_sent"
    await act(async () => setConnection(null))
    expectSettled()
    expect(getTimelineTurns(17)).toEqual([])
    expect(input).toHaveValue("newer draft")
    mock.receiptStatus = "received"
    fireEvent.click(screen.getByRole("button", { name: "发送" }))
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
    )
    expect(mock.actions.connect).toHaveBeenLastCalledWith(
      roomKey,
      "codex",
      "D:/project",
      "existing",
      17
    )
    expect(buildGroupChatInternalContext).toHaveBeenLastCalledWith(
      expect.anything(),
      { isFirstTurn: true, mentionMemberIds: [] }
    )
    await endTurn()
  })

  it.each(["disconnected", "connected"] as const)(
    "rolls back an empty prompting turn when the connection becomes %s without a completion event",
    async (status) => {
      mount()
      await screen.findByRole("textbox")
      const input = submit("  keep the original draft  ")
      await waitFor(() =>
        expect(runtimeSession()?.syncState).toBe("awaiting_persist")
      )
      const live: LiveMessage = {
        id: "empty-reply",
        role: "assistant",
        startedAt: Date.now(),
        content: [],
      }
      act(() => setConnection({ status: "prompting", liveMessage: live }))
      expect(runtimeSession()?.liveMessage).toEqual(live)
      mock.receiptStatus = "not_sent"
      await act(async () => setConnection({ status }))
      expectSettled()
      expect(runtimeSession()?.liveMessage).toBeNull()
      expect(getTimelineTurns(17)).toEqual([])
      expect(input).toHaveValue("  keep the original draft  ")
      expect(input).toBeEnabled()
    }
  )

  it.each(["disconnected", "connected"] as const)(
    "reconciles a prompting turn that became %s while the group chat page was unmounted",
    async (status) => {
      const boundRoom = { ...room, conversationId: 17 }
      mock.list.mockResolvedValue([boundRoom])
      const page = mount()
      await waitFor(() => expect(getInput()).toBeEnabled())
      submit("take this draft across navigation")
      await waitFor(() =>
        expect(runtimeSession()?.syncState).toBe("awaiting_persist")
      )
      act(() =>
        setConnection({
          status: "prompting",
          liveMessage: {
            id: "empty-away-reply",
            role: "assistant",
            startedAt: Date.now(),
            content: [],
          },
        })
      )
      page.unmount()
      mock.receiptStatus = "not_sent"
      setConnection({ status, liveMessage: null })
      expect(runtimeSession()?.syncState).toBe("awaiting_persist")
      mount()
      expect(await screen.findByRole("textbox")).toHaveValue(
        "take this draft across navigation"
      )
      await waitFor(() => expect(getInput()).toBeEnabled())
      expectSettled()
      expect(runtimeSession()?.liveMessage).toBeNull()
      expect(getTimelineTurns(17)).toEqual([])
    }
  )

  it("keeps a reply persisted off-page after the original connection is removed", async () => {
    const page = mount()
    await screen.findByRole("textbox")
    submit("first task")
    await waitFor(() =>
      expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    )
    act(() => setConnection({ status: "prompting" }))
    page.unmount()

    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    let finishHistoryRead!: (detail: DbConversationDetail) => void
    mock.history.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finishHistoryRead = resolve
        })
    )
    const persisted = history(17, [
      {
        id: "persisted-prompt",
        role: "user",
        timestamp: "2026-11-30T01:00:00Z",
        blocks: [{ type: "text", text: "first task" }],
      },
      {
        id: "persisted-reply",
        role: "assistant",
        timestamp: "2026-11-30T01:00:01Z",
        blocks: [{ type: "text", text: "Finished while away" }],
      },
    ])
    mock.history.mockResolvedValue(persisted)
    setConnection(null)
    mock.actions.connect.mockImplementationOnce(async () => {
      setConnection({ connectionId: "acp-reopened" })
    })
    expect(runtimeSession()?.syncState).toBe("awaiting_persist")

    mount()
    const input = await screen.findByRole("textbox")
    expect(input).toBeDisabled()
    expect(input).toHaveValue("")
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
    await act(async () => finishHistoryRead(persisted))
    await waitFor(() => expect(getInput()).toBeEnabled())
    expect(getInput()).toHaveValue("")
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
    expectSettled()
    expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
      "persisted-prompt",
      "persisted-reply",
    ])

    submit("follow-up task")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
    )
    expect(JSON.stringify(mock.actions.sendPrompt.mock.lastCall)).toContain(
      "从下一个未使用的轮次编号继续"
    )
    await endTurn()
  })

  it.each(["第一轮", "继续"])(
    "walks past the late %s prompt to settle the next round on reconnect",
    async (firstPrompt) => {
      const page = mount()
      await screen.findByRole("textbox")
      submit(firstPrompt)
      await waitFor(() =>
        expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
      )
      act(() =>
        setConnection({
          status: "prompting",
          liveMessage: {
            id: "first-live",
            role: "assistant",
            startedAt: Date.now(),
            content: [{ type: "text", text: "First answer" }],
          },
        })
      )
      await endTurn()
      submit("继续")
      await waitFor(() =>
        expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
      )
      act(() => setConnection({ status: "prompting" }))
      page.unmount()
      setConnection(null)

      mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
      mock.history.mockResolvedValue(
        history(17, [
          parsedText("first-prompt", "user", firstPrompt),
          parsedText("first-reply", "assistant", "First answer"),
          parsedText("second-prompt", "user", "继续"),
          parsedText("second-reply", "assistant", "Second answer"),
        ])
      )
      mount()
      await waitFor(() => expect(getInput()).toBeEnabled())
      expect(getInput()).toHaveValue("")
      expectSettled()
      expect(screen.queryByRole("alert")).not.toBeInTheDocument()
      expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
        "first-prompt",
        "first-reply",
        "second-prompt",
        "second-reply",
      ])
    }
  )

  it("does not settle a second identical prompt using the first answer on reconnect", async () => {
    const page = mount()
    await screen.findByRole("textbox")
    submit("继续")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    act(() =>
      setConnection({
        status: "prompting",
        liveMessage: {
          id: "first-live",
          role: "assistant",
          startedAt: Date.now(),
          content: [{ type: "text", text: "First answer" }],
        },
      })
    )
    await endTurn()
    submit("继续")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
    )
    act(() =>
      setConnection({
        status: "prompting",
        liveMessage: {
          id: "second-live",
          role: "assistant",
          startedAt: Date.now(),
          content: [
            { type: "thinking", text: "Looking for the second answer" },
          ],
        },
      })
    )
    page.unmount()
    setConnection(null)

    const firstDiskRound = [
      parsedText("first-prompt", "user", "继续"),
      parsedText("first-reply", "assistant", "First answer"),
    ]
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    mock.history.mockResolvedValue(history(17, firstDiskRound))
    mount()
    await waitFor(() => expect(getInput()).toBeEnabled())
    expect(getInput()).toHaveValue("")
    expect(
      getTimelineTurns(17).filter(({ turn }) => turn.role === "user")
    ).toHaveLength(2)
    mock.history.mockResolvedValue(
      history(17, [
        ...firstDiskRound,
        parsedText("second-prompt", "user", "继续"),
        parsedText("second-reply", "assistant", "Second answer landed late"),
      ])
    )
    await waitFor(
      () =>
        expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
          "first-prompt",
          "first-reply",
          "second-prompt",
          "second-reply",
        ]),
      { timeout: 2500 }
    )
  })

  it("recovers the first acknowledged turn even if the first history read fails", async () => {
    const page = mount()
    await screen.findByRole("textbox")
    submit("First acknowledged request")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    const token = mock.actions.sendPrompt.mock.lastCall![2]!.clientMessageId!
    act(() => {
      setConnection({ status: "prompting" })
      emit({
        type: "user_message",
        connection_id: mock.connections.get(roomKey)!.connectionId,
        message_id: token,
        blocks: [{ type: "text", text: "First acknowledged request" }],
        seq: 1,
      })
    })
    page.unmount()
    setConnection(null)
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    mock.history.mockRejectedValueOnce(
      new Error("History temporarily unavailable")
    )
    mount()
    await waitFor(() => expect(getInput()).toBeEnabled())
    expect(getInput()).toHaveValue("")
    expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([token])

    mock.history.mockResolvedValue(
      history(17, [
        parsedText("recovered-prompt", "user", "First acknowledged request"),
        parsedText("recovered-reply", "assistant", "The delayed answer"),
      ])
    )
    await waitFor(
      () =>
        expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
          "recovered-prompt",
          "recovered-reply",
        ]),
      { timeout: 2500 }
    )
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  })

  it("unblocks the composer if the runtime already settled the off-page turn", async () => {
    const page = mount()
    await screen.findByRole("textbox")
    submit("settled by another surface")
    await waitFor(() =>
      expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    )
    page.unmount()

    useConversationRuntimeStore.getState().actions.completeTurn(17, {
      id: "background-completion",
      role: "assistant",
      startedAt: Date.now(),
      content: [{ type: "text", text: "Already settled" }],
    })
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    mock.history.mockImplementationOnce(() => new Promise(() => {}))
    setConnection(null)

    mount()
    await waitFor(() => expect(getInput()).toBeEnabled())
    expect(getInput()).toHaveValue("")
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
    expectSettled()
  })

  it("clears a stranded empty live reply on reopen even without a tracked send", async () => {
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    setConnection({ status: "disconnected" })
    const runtime = useConversationRuntimeStore.getState().actions
    runtime.setLiveMessage(17, {
      id: "orphaned-reply",
      role: "assistant",
      startedAt: Date.now(),
      content: [],
    })
    runtime.setSyncState(17, "awaiting_persist")
    mount()
    await waitFor(() => expect(getInput()).toBeEnabled())
    expectSettled()
    expect(runtimeSession()?.liveMessage).toBeNull()
    expect(getTimelineTurns(17)).toEqual([])
  })

  it("restores the draft in the reopened composer if the original dispatch rejects late", async () => {
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    let rejectDispatch!: (error: Error) => void
    mock.actions.sendPrompt.mockImplementationOnce(
      () =>
        new Promise<boolean>((_resolve, reject) => {
          rejectDispatch = reject
        })
    )
    const page = mount()
    await waitFor(() => expect(getInput()).toBeEnabled())
    submit("retry the pending dispatch")
    await waitFor(() => expect(mock.actions.sendPrompt).toHaveBeenCalled())
    page.unmount()

    mount()
    const input = await screen.findByRole("textbox")
    expect(input).toBeDisabled()
    expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    mock.receiptStatus = "not_sent"
    await act(async () => rejectDispatch(new Error("dispatch refused")))
    expect(input).toHaveValue("retry the pending dispatch")
    expect(input).toBeEnabled()
    expect(runtimeSession()?.syncState).toBe("idle")
    expect(getTimelineTurns(17)).toEqual([])
  })

  it("preserves a partial reply after disconnect while another room is visible", async () => {
    mock.list.mockResolvedValue([room, otherRoom])
    mount()
    await screen.findByRole("textbox")
    submit("in progress")
    await waitFor(() =>
      expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    )
    const live: LiveMessage = {
      id: "partial",
      role: "assistant",
      startedAt: Date.now(),
      content: [{ type: "text", text: "Already received" }],
    }
    fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
    await screen.findByRole("heading", { name: "Design" })
    fireEvent.change(getInput(), { target: { value: "design draft" } })
    act(() => setConnection({ status: "prompting", liveMessage: live }))
    expect(runtimeSession()?.liveMessage).toEqual(live)
    await act(async () =>
      setConnection({ status: "disconnected", liveMessage: null })
    )
    expectSettled()
    expect(runtimeSession()?.liveMessage).toBeNull()
    const received = () =>
      getTimelineTurns(17).filter((entry) => entry.turn.role === "assistant")
    expect(received()).toMatchObject([
      {
        turn: { blocks: [{ type: "text", text: "Already received" }] },
      },
    ])
    expect(received()[0].phase).not.toBe("streaming")
    await endTurn()
    expect(received()).toHaveLength(1)
    expect(getInput()).toHaveValue("design draft")
    fireEvent.click(screen.getByRole("button", { name: /^Engineering/ }))
    expect(await screen.findByRole("textbox")).toHaveValue("")
  })

  it("keeps each room's draft and restores a rolled-back turn while it is hidden", async () => {
    mock.list.mockResolvedValue([room, otherRoom])
    mount()
    const input = await screen.findByRole("textbox")
    fireEvent.change(input, { target: { value: "engineering draft" } })
    fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
    fireEvent.change(getInput(), { target: { value: "design draft" } })
    fireEvent.click(screen.getByRole("button", { name: /^Engineering/ }))
    expect(await screen.findByRole("textbox")).toHaveValue("engineering draft")
    fireEvent.click(screen.getByRole("button", { name: "发送" }))
    await waitFor(() =>
      expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    )
    fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
    mock.receiptStatus = "not_sent"
    await act(async () =>
      setConnection({ status: "error", error: "connection broke" })
    )
    expectSettled()
    expect(getInput()).toHaveValue("design draft")
    fireEvent.click(screen.getByRole("button", { name: /^Engineering/ }))
    expect(await screen.findByRole("textbox")).toHaveValue("engineering draft")
  })

  it("skips promotion if another conversation surface settled the same turn", async () => {
    const complete = vi.spyOn(
      useConversationRuntimeStore.getState().actions,
      "completeTurn"
    )
    try {
      mount()
      await screen.findByRole("textbox")
      submit("review with a second view open")
      await waitFor(() =>
        expect(runtimeSession()?.syncState).toBe("awaiting_persist")
      )
      act(() => setConnection({ status: "prompting" }))
      act(() => complete(17))
      await endTurn()
      expectSettled()
      expect(complete).toHaveBeenCalledTimes(1)
      expect(getInput()).toBeEnabled()
    } finally {
      complete.mockRestore()
    }
  })

  it("ignores a late cancel completion while the next prompt is queued", async () => {
    mount()
    await screen.findByRole("textbox")
    submit("first turn")
    await waitFor(() =>
      expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    )
    await endTurn("cancelled")
    submit("second turn")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
    )
    await endTurn("cancelled", 3, false)
    expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    expect(runtimeSession()?.optimisticTurns[0].blocks).toEqual([
      { type: "text", text: "second turn" },
    ])
    await endTurn("end_turn", 4)
    expectSettled()
  })

  it("keeps an old control response from replacing a newer round", async () => {
    const { promise, resolve } = deferredRun()
    mock.getRoomRun.mockResolvedValue(activeRun)
    mock.collect.mockReturnValue(promise)
    mount()
    const collect = await screen.findByRole("button", { name: "立即收束" })
    fireEvent.click(collect)
    mock.getRoomRun.mockResolvedValue({
      ...activeRun,
      runId: "engineering-second",
      generation: "9007199254740993",
      stateRev: "9007199254740994",
    })
    act(() => emitRunChange(room.id))
    await waitFor(() => expect(collect).toBeEnabled())
    await act(async () =>
      resolve({
        ...activeRun,
        state: "collecting",
        stateRev: "9007199254740993",
      })
    )
    expect(collect).toBeEnabled()
    expect(screen.queryByText(/正在收束/)).not.toBeInTheDocument()
    mock.collect.mockResolvedValue({
      ...activeRun,
      runId: "engineering-second",
      generation: "9007199254740993",
      stateRev: "9007199254740995",
      state: "collecting",
    })
    fireEvent.click(collect)
    expect(mock.collect).toHaveBeenLastCalledWith(
      expect.objectContaining({
        runId: "engineering-second",
        generation: "9007199254740993",
      })
    )
    expect(await screen.findByText(/正在收束/)).toBeInTheDocument()
  })

  it("does not retarget a click from the previous round to an undisplayed round", async () => {
    mock.getRoomRun.mockResolvedValue(activeRun)
    mount()
    const collect = await screen.findByRole("button", { name: "立即收束" })
    const { promise, resolve } = deferredRun()
    mock.getRoomRun.mockReturnValueOnce(promise)
    await act(async () => {
      emitRunChange(room.id)
      resolve({
        ...activeRun,
        runId: "engineering-second",
        generation: "9007199254740993",
        stateRev: "9007199254740994",
      })
      await promise
      // The state update is queued, so this handler still belongs to the first round.
      fireEvent.click(collect)
    })
    expect(mock.collect).not.toHaveBeenCalled()
  })

  it("reuses the operation ID when retrying a collect whose response was lost", async () => {
    mock.getRoomRun.mockResolvedValue(activeRun)
    mock.collect.mockRejectedValueOnce(new Error("Connection lost"))
    mock.collect.mockResolvedValue({
      ...activeRun,
      stateRev: "9007199254740993",
      state: "collecting",
    })
    mount()
    const collect = await screen.findByRole("button", { name: "立即收束" })
    fireEvent.click(collect)
    expect(await screen.findByText("Connection lost")).toBeInTheDocument()
    fireEvent.click(collect)
    expect(mock.collect.mock.calls[1]).toEqual(mock.collect.mock.calls[0])
    expect(await screen.findByText(/正在收束/)).toBeInTheDocument()
    expect(screen.queryByText("Connection lost")).not.toBeInTheDocument()
  })

  it("does not reopen a completed partial reply if another chunk arrives after the error", async () => {
    mount()
    await screen.findByRole("textbox")
    submit("in progress")
    await waitFor(() =>
      expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    )
    const live: LiveMessage = {
      id: "partial",
      role: "assistant",
      startedAt: Date.now(),
      content: [{ type: "text", text: "Before the failure" }],
    }
    act(() => setConnection({ status: "prompting", liveMessage: live }))
    await act(async () => setConnection({ error: "connection broke" }))
    expectSettled()
    expect(runtimeSession()?.liveMessage).toBeNull()
    act(() =>
      setConnection({
        liveMessage: {
          ...live,
          content: [{ type: "text", text: "After the failure" }],
        },
      })
    )
    await endTurn("error", 3, false)
    expect(runtimeSession()?.liveMessage).toBeNull()
    expect(
      getTimelineTurns(17).filter((entry) => entry.turn.role === "assistant")
    ).toMatchObject([
      { turn: { blocks: [{ type: "text", text: "Before the failure" }] } },
    ])
  })

  it("rolls back auth_required, reconnects, and resends the restored first turn into the runtime timeline", async () => {
    mount()
    await screen.findByRole("textbox")
    submit("@Reviewer\ncheck access")
    await waitFor(() =>
      expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    )
    const emptyReply: LiveMessage = {
      id: "auth-reply",
      role: "assistant",
      startedAt: Date.now(),
      content: [],
    }
    act(() => setConnection({ status: "prompting", liveMessage: emptyReply }))
    act(() =>
      setConnection({
        liveMessage: {
          ...emptyReply,
          content: [
            { type: "text", text: "  " },
            { type: "turn_error", message: "Log in first", fromAgent: false },
          ],
        },
      })
    )
    mock.receiptStatus = "rejected"
    await endTurn("auth_required")
    mock.receiptStatus = "received"
    expectSettled()
    expect(runtimeSession()?.liveMessage).toBeNull()
    expect(getTimelineTurns(17)).toEqual([])
    expect(getInput()).toHaveValue("@Reviewer\ncheck access")
    const handler = latestFailureHandler()
    expect(handler).toBeDefined()
    act(() => handler?.("login"))
    expect(mock.settings).toHaveBeenCalledWith("agents", { agentType: "codex" })
    mock.actions.reconnect.mockImplementationOnce(async () => {
      setConnection({ connectionId: "authenticated", liveMessage: null })
      return true
    })
    fireEvent.click(screen.getByRole("button", { name: /智能体连接/ }))
    fireEvent.click(await screen.findByRole("button", { name: "重新连接" }))
    await waitFor(() => expect(getInput()).toBeEnabled())
    expect(mock.actions.reconnect).toHaveBeenCalledWith(roomKey)
    fireEvent.change(getInput(), { target: { value: "a separate draft" } })
    act(() => handler?.("retry"))
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(2)
    )
    expect(mock.actions.sendPrompt.mock.lastCall?.[2]).toMatchObject({
      expectedConnectionId: "authenticated",
    })
    expect(
      mock.actions.sendPrompt.mock.lastCall?.[2]?.groupChatContext
    ).toEqual({
      roomId: room.id,
      taskContent: "@Reviewer\ncheck access",
      expectedBindingRev: "0",
      mentionMemberIds: ["review"],
    })
    expect(buildGroupChatInternalContext).toHaveBeenLastCalledWith(
      expect.anything(),
      { isFirstTurn: true, mentionMemberIds: ["review"] }
    )
    expect(getInput()).toHaveValue("a separate draft")
    expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    act(() =>
      setConnection({
        status: "prompting",
        liveMessage: {
          ...emptyReply,
          id: "successful-reply",
          content: [{ type: "text", text: "Access confirmed" }],
        },
      })
    )
    await endTurn()
    expectSettled()
    expect(runtimeSession()?.syncState).toBe("idle")
    expect(getTimelineTurns(17).map(({ turn }) => turn.blocks)).toEqual([
      [{ type: "text", text: "@Reviewer\ncheck access" }],
      [{ type: "text", text: "Access confirmed" }],
    ])
  })

  it("reconciles a persisted reply without false connection error after partial output off-page", async () => {
    const page = mount()
    await screen.findByRole("textbox")
    submit("partial then persisted off-page")
    await waitFor(() =>
      expect(runtimeSession()?.syncState).toBe("awaiting_persist")
    )
    act(() =>
      setConnection({
        status: "prompting",
        liveMessage: {
          id: "partial-live",
          role: "assistant",
          startedAt: Date.now(),
          content: [{ type: "text", text: "Working on it..." }],
        },
      })
    )
    page.unmount()

    const persisted = history(17, [
      {
        id: "persisted-user",
        role: "user",
        timestamp: "2026-11-30T02:00:00Z",
        blocks: [{ type: "text", text: "partial then persisted off-page" }],
      },
      {
        id: "persisted-assistant",
        role: "assistant",
        timestamp: "2026-11-30T02:00:02Z",
        blocks: [{ type: "text", text: "Completed off-page" }],
      },
    ])
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    mock.history.mockResolvedValue(persisted)
    setConnection(null)
    mock.actions.connect.mockImplementationOnce(async () => {
      setConnection({ connectionId: "acp-reopened-after-partial" })
    })

    mount()
    await waitFor(() => expect(getInput()).toBeEnabled())
    expect(getInput()).toHaveValue("")
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
    expectSettled()
    expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
      "persisted-user",
      "persisted-assistant",
    ])
  })

  it("anchors a new batch after the fresher binding history when the last prompt was identical", async () => {
    const bound = { ...room, conversationId: 17 }
    const earlier = [
      parsedText("old-user", "user", "继续"),
      parsedText("old-reply", "assistant", "Old reply"),
    ]
    mock.list.mockResolvedValue([bound])
    mock.history.mockImplementation(async (_id, options) =>
      history(17, options?.tailTurns === 1 ? earlier : [])
    )
    const page = mount()
    await waitFor(() => expect(getInput()).toBeEnabled())
    expect(runtimeSession()?.detail?.turns).toEqual([])
    submit("继续")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    const token = mock.actions.sendPrompt.mock.lastCall![2]!.clientMessageId!
    act(() => {
      setConnection({ status: "prompting" })
      emit({
        type: "user_message",
        connection_id: mock.connections.get(roomKey)!.connectionId,
        message_id: token,
        blocks: [{ type: "text", text: "继续" }],
        seq: 1,
      })
    })
    page.unmount()
    setConnection(null)
    mock.history.mockResolvedValue(history(17, earlier))
    mount()
    await waitFor(() => expect(getInput()).toBeEnabled())
    expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
      "old-user",
      "old-reply",
      token,
    ])
    mock.history.mockResolvedValue(
      history(17, [
        ...earlier,
        parsedText("new-user", "user", "继续"),
        parsedText("new-reply", "assistant", "New reply"),
      ])
    )
    await waitFor(
      () =>
        expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
          "old-user",
          "old-reply",
          "new-user",
          "new-reply",
        ]),
      { timeout: 2500 }
    )
  })

  it("recovers a missed completion while the room remains open", async () => {
    mount()
    await screen.findByRole("textbox")
    submit("Reconnect in place")
    await waitFor(() =>
      expect(mock.actions.sendPrompt).toHaveBeenCalledTimes(1)
    )
    const prompt = parsedText("disk-user", "user", "Reconnect in place")
    act(() =>
      setConnection({
        status: "prompting",
        liveMessage: {
          id: "incomplete-wire",
          role: "assistant",
          startedAt: Date.now(),
          content: [{ type: "text", text: "I am checking the files." }],
        },
      })
    )
    mock.history.mockResolvedValue(history(17, [prompt]))
    await act(async () =>
      setConnection({ status: "connected", liveMessage: null })
    )
    expectSettled()
    expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toContain(
      "live-17-incomplete-wire"
    )
    mock.history.mockResolvedValue(
      history(17, [
        prompt,
        parsedText("disk-reply", "assistant", "The file check passed."),
      ])
    )
    await waitFor(
      () =>
        expect(getTimelineTurns(17).map(({ turn }) => turn.id)).toEqual([
          "disk-user",
          "disk-reply",
        ]),
      { timeout: 2500 }
    )
  })

  it("alerts on handshake timeout and forces a fresh reconnect on retry even while connectPending stays true", async () => {
    mock.list.mockResolvedValue([{ ...room, conversationId: 17 }])
    mount()
    await waitFor(() => expect(getInput()).toBeEnabled())
    mock.actions.reconnect
      .mockImplementationOnce(async () => {
        setConnection({
          connectionId: "stalled-handshake",
          status: "connecting",
          selectorsReady: false,
          error: null,
        })
        setConnectPending(true)
        return true
      })
      .mockImplementationOnce(async () => {
        setConnectPending(false)
        setConnection({
          connectionId: "fresh-after-timeout",
          status: "connected",
          selectorsReady: true,
          error: null,
        })
        return true
      })

    fireEvent.click(screen.getByRole("button", { name: /智能体连接/ }))
    const reconnectBtn = await screen.findByRole("button", { name: "重新连接" })

    vi.useFakeTimers()
    try {
      await act(async () => {
        fireEvent.click(reconnectBtn)
      })
      expect(mock.actions.reconnect).toHaveBeenCalledTimes(1)
      expect(getInput()).toBeDisabled()

      await act(async () => {
        vi.advanceTimersByTime(60_000)
      })
      expect(screen.getByRole("alert")).toHaveTextContent(
        messages.Folder.chat.acpConnections.backendErrors.initializeTimeout.replace(
          "{agent}",
          "Codex"
        )
      )
      expect(getInput()).toBeEnabled()

      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "重新连接" }))
      })
      expect(mock.actions.reconnect).toHaveBeenCalledTimes(2)
      expect(mock.actions.reconnect).toHaveBeenLastCalledWith(roomKey)
      expect(screen.queryByRole("alert")).not.toBeInTheDocument()
      expect(getInput()).toBeEnabled()
    } finally {
      vi.useRealTimers()
    }
  })
})
