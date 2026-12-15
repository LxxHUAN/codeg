import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, expect, it, vi } from "vitest"
import messages from "@/i18n/messages/en.json"
import { clearMessageInputDraft } from "@/lib/message-input-draft"
import type { GroupChatDeliveryReceipt, GroupChatRoom } from "@/lib/types"
import { requestGroupChatFocus } from "@/lib/workbench-focus"
import { GroupChatPage } from "./group-chat-page"

const mock = vi.hoisted(() => ({
  transport: {},
  listRooms: vi.fn(),
  listMessages: vi.fn(),
  listWiki: vi.fn(),
  readWiki: vi.fn(),
  deleteRoom: vi.fn(),
  permission: vi.fn(),
  searchFiles: vi.fn(),
  send: vi.fn(),
  continueRound: vi.fn(),
  publish: vi.fn(),
  rebind: vi.fn(),
  collect: vi.fn(),
  stop: vi.fn(),
  mentionPolicy: vi.fn(),
  requestSummary: vi.fn(),
  legacy: vi.fn(),
  session: vi.fn(),
  roomTodoPolicy: vi.fn(),
  listTodoSuggestions: vi.fn(),
  resolveTodoSuggestion: vi.fn(),
  addTodoMessage: vi.fn(),
  events: new Map<string, Set<(event: unknown) => void>>(),
  ready: new Set<() => void>(),
}))

vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  groupChatListRooms: mock.listRooms,
  groupChatListMessages: mock.listMessages,
  groupChatListWiki: mock.listWiki,
  groupChatReadWikiFile: mock.readWiki,
  groupChatDeleteRoom: mock.deleteRoom,
  acpRespondPermission: mock.permission,
  searchWorkspaceFiles: mock.searchFiles,
  groupChatSend: mock.send,
  groupChatContinueRound: mock.continueRound,
  groupChatPublishBlind: mock.publish,
  groupChatRebindFolder: mock.rebind,
  groupChatCollect: mock.collect,
  groupChatStopRound: mock.stop,
  groupChatSetMentionPolicy: mock.mentionPolicy,
  groupChatRequestSummary: mock.requestSummary,
  groupChatReadLegacyHistory: mock.legacy,
  groupChatReadMessageSession: mock.session,
  todoGetRoomPolicy: mock.roomTodoPolicy,
  todoListSuggestions: mock.listTodoSuggestions,
  todoResolveSuggestion: mock.resolveTodoSuggestion,
  todoAddMessage: mock.addTodoMessage,
}))

vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: async (name: string, handler: (event: unknown) => void) => {
    const listeners = mock.events.get(name) ?? new Set()
    listeners.add(handler)
    mock.events.set(name, listeners)
    return () => listeners.delete(handler)
  },
  onTransportReady: (handler: () => void) => {
    mock.ready.add(handler)
    return () => mock.ready.delete(handler)
  },
}))

vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  getTransport: () => mock.transport,
}))

vi.mock("@/components/ai-elements/message", () => ({
  MessageResponse: ({ children }: { children: string }) => (
    <div>{children}</div>
  ),
}))

vi.mock("@/components/message/message-list-view", () => ({
  MessageListView: ({
    snapshot,
  }: {
    snapshot: { turns: { id: string }[] }
  }) => <div>{snapshot.turns.map((turn) => turn.id).join(", ")}</div>,
}))

vi.mock("@/components/message/sub-agent-session-dialog", () => ({
  SubAgentSessionDialog: ({
    loadSnapshot,
  }: {
    loadSnapshot?: () => Promise<unknown>
  }) => (
    <button type="button" onClick={() => void loadSnapshot?.()}>
      Read scoped transcript
    </button>
  ),
}))

vi.mock("@/components/chat/connection-blocking-prompts", () => ({
  ConnectionBlockingPromptCards: ({
    prompts,
    onRespondPermission,
  }: {
    prompts: { permission: { request_id: string } | null }
    onRespondPermission: (requestId: string, optionId: string) => void
  }) =>
    prompts.permission && (
      <button
        onClick={() =>
          onRespondPermission(prompts.permission!.request_id, "allow")
        }
      >
        Allow member
      </button>
    ),
}))

const lead = {
  id: "lead",
  name: "Lead",
  short: "L",
  role: "lead",
  agentType: "codex",
  color: "gray",
  strengths: [],
}
const room: GroupChatRoom = {
  id: "engineering",
  title: "Engineering",
  lead,
  members: [{ ...lead, id: "reviewer", name: "Reviewer", role: "review" }],
  mode: "group",
  bindingRev: "10",
  collabDir: "D:/engineering/wiki",
  maxRounds: 4,
  singleExecPolicy: "sub_acp",
  createdAt: "2026-12-01T00:00:00Z",
  updatedAt: "2026-12-01T00:00:00Z",
}
const other = { ...room, id: "design", title: "Design" }
const run = {
  runId: "run-1",
  generation: "12",
  stateRev: "20",
  state: "completed",
  remainingCount: 0,
  blindState: "off",
  blindCompleted: 0,
  blindTotal: 0,
}
const receipt: GroupChatDeliveryReceipt = {
  receiptId: "delivery-1",
  runId: run.runId,
  requestId: "client-1",
  bindingRev: room.bindingRev,
  targetMemberId: "reviewer",
  turnKey: "turn-1",
  status: "running",
}
const firstMessage = {
  messageId: "message-1",
  roomId: room.id,
  runId: "run-1",
  roundNo: "1",
  seq: "1",
  visibility: "public",
  senderKind: "member",
  memberId: "reviewer",
  senderSnapshot: { name: "Reviewer" },
  agentType: "codex",
  kind: "chat",
  bodyMd: "Recorded response",
  mentionMemberIds: [],
  sourceConversationId: 45,
  sourceTurnKey: "turn-1",
  createdAt: "2026-12-01T00:00:00Z",
}

function page(overrides = {}) {
  return {
    items: [],
    nextAfterSeq: "0",
    hasMore: false,
    lastPublicSeq: "0",
    stateRev: "11",
    bindingRev: "10",
    controlState: null,
    legacyHistoryRef: null,
    sharedDirectory: false,
    ...overrides,
  }
}

function renderPage() {
  return render(
    <NextIntlClientProvider locale="en" messages={messages} timeZone="UTC">
      <GroupChatPage />
    </NextIntlClientProvider>
  )
}

function emit(name: string, data: unknown) {
  for (const listener of mock.events.get(name) ?? []) listener(data)
}

function pushTimeline(roomId = room.id) {
  act(() => emit("group-chat://timeline", { roomId }))
}

function preview(
  chunkSeq: string,
  bodyMd: string,
  memberId = "reviewer",
  turnKey = "turn-1",
  runId?: string
) {
  act(() =>
    emit("group-chat://preview", {
      roomId: room.id,
      runId,
      memberId,
      turnKey,
      chunkSeq,
      bodyMd,
    })
  )
}

beforeEach(() => {
  vi.resetAllMocks()
  mock.transport = {}
  mock.events.clear()
  mock.ready.clear()
  mock.listRooms.mockResolvedValue([room, other])
  mock.listMessages.mockResolvedValue(page())
  mock.listWiki.mockResolvedValue([])
  mock.permission.mockResolvedValue(undefined)
  mock.searchFiles.mockResolvedValue([])
  mock.legacy.mockResolvedValue(null)
  mock.session.mockResolvedValue(null)
  mock.roomTodoPolicy.mockResolvedValue({ enabled: false })
  mock.listTodoSuggestions.mockResolvedValue([])
  clearMessageInputDraft("group-chat:engineering")
  clearMessageInputDraft("group-chat:design")
})

afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.restoreAllMocks()
})

const mentionPolicy = {
  stateRev: "11",
  mentionPolicyRev: "0",
  mentionEnableAfterSeq: "0",
  policy: {
    allowMemberMentions: false,
    maxMentionsPerPost: 2,
    maxMentionHops: 2,
    maxMemberTriggersPerRound: 4,
    maxMemberTriggersPerRun: 8,
  },
}

it("focuses the exact source pair when the room is already open", async () => {
  mock.listMessages.mockResolvedValue(
    page({
      items: [
        { ...firstMessage, sourceConversationId: 19, bodyMd: "Other source" },
        { ...firstMessage, messageId: "message-2", seq: "2" },
      ],
      lastPublicSeq: "2",
      nextAfterSeq: "2",
    })
  )
  renderPage()
  await screen.findByText("Recorded response")

  act(() =>
    requestGroupChatFocus({
      roomId: room.id,
      source: { conversationId: 45, turnKey: "turn-1" },
    })
  )

  await waitFor(() =>
    expect(document.activeElement).toHaveAttribute("data-seq", "2")
  )
  expect(screen.getByText("Other source")).toBeVisible()
})

it("applies a versioned mention policy even while the timeline stays empty", async () => {
  mock.listMessages.mockResolvedValue(
    page({ mentionPolicy, memberMentionsAvailable: true })
  )
  mock.mentionPolicy.mockResolvedValue({
    ...mentionPolicy,
    stateRev: "12",
    mentionPolicyRev: "1",
    policy: { ...mentionPolicy.policy, allowMemberMentions: true },
  })
  renderPage()
  const button = await screen.findByRole("switch", { name: "Member mentions" })
  await waitFor(() => expect(button).toBeEnabled())
  expect(button).toHaveAttribute("aria-checked", "false")
  fireEvent.click(button)
  expect(mock.mentionPolicy).toHaveBeenCalledWith({
    roomId: room.id,
    expectedMentionPolicyRev: "0",
    allowMemberMentions: true,
  })
  await waitFor(() => expect(button).toHaveAttribute("aria-checked", "true"))
  expect(screen.getByText(/Up to 2 hops and 4 mentions/)).toBeVisible()
})

it("requires Phase B tools and hides the member switch in Team mode", async () => {
  mock.listMessages.mockResolvedValue(
    page({ mentionPolicy, memberMentionsAvailable: false })
  )
  mock.listRooms.mockResolvedValue([room, { ...other, mode: "team" }])
  renderPage()
  const noTools = await screen.findByText("Requires Phase B group-chat tools")
  expect(noTools).toBeVisible()
  expect(screen.getByRole("switch", { name: "Member mentions" })).toBeDisabled()
  fireEvent.click(screen.getByText("Design"))
  await waitFor(() =>
    expect(screen.queryByRole("switch", { name: "Member mentions" })).toBeNull()
  )
})

it("saves all four mention limits from the policy version shown in settings", async () => {
  mock.listMessages.mockResolvedValue(
    page({ mentionPolicy, memberMentionsAvailable: true })
  )
  mock.mentionPolicy.mockResolvedValue({
    ...mentionPolicy,
    stateRev: "12",
    mentionPolicyRev: "1",
    policy: { ...mentionPolicy.policy, maxMentionHops: 3 },
  })
  renderPage()
  const settings = await screen.findByRole("button", {
    name: "Member mention limits",
  })
  await waitFor(() => expect(settings).toBeEnabled())
  fireEvent.click(settings)
  const dialog = await screen.findByRole("dialog")
  fireEvent.change(within(dialog).getByLabelText("Relay hops"), {
    target: { value: "3" },
  })
  fireEvent.click(within(dialog).getByRole("button", { name: "Save" }))
  await waitFor(() =>
    expect(mock.mentionPolicy).toHaveBeenCalledWith({
      roomId: room.id,
      expectedMentionPolicyRev: "0",
      allowMemberMentions: false,
      maxMentionsPerPost: 2,
      maxMentionHops: 3,
      maxMemberTriggersPerRound: 4,
      maxMemberTriggersPerRun: 8,
    })
  )
})

it("jumps to the relay source and updates canceled feedback from an empty page", async () => {
  const mention = {
    ...receipt,
    targetMemberId: "lead",
    status: "queued",
    mentionSourceMessageId: firstMessage.messageId,
  }
  const origin = {
    ...firstMessage,
    postId: "original-post",
    mentionDeliveries: [mention],
  }
  const answer = {
    ...firstMessage,
    messageId: "relay-reply",
    seq: "2",
    memberId: "lead",
    sourceTurnKey: "relayed-turn",
    senderSnapshot: { name: "Lead" },
    bodyMd: "Relay response",
    mentionRelay: {
      sourceMessageId: firstMessage.messageId,
      sourceSeq: "1",
      sourceMemberId: "reviewer",
      sourceMemberName: "Reviewer",
      hopDepth: 1,
      maxHops: 2,
    },
  }
  mock.listMessages.mockResolvedValue(
    page({
      items: [origin, answer],
      lastPublicSeq: "2",
      nextAfterSeq: "2",
      stateRev: "20",
      controlState: { ...run, deliveries: [mention] },
    })
  )
  mock.requestSummary.mockResolvedValue(mention)
  renderPage()
  const badge = await screen.findByRole("button", {
    name: "Replying to @Reviewer · Relay 1/2",
  })
  fireEvent.click(badge)
  expect(document.activeElement).toHaveAttribute("data-seq", "1")
  mock.listMessages.mockResolvedValue(
    page({
      lastPublicSeq: "2",
      nextAfterSeq: "2",
      stateRev: "21",
      controlState: {
        ...run,
        stateRev: "21",
        deliveries: [{ ...mention, status: "canceled_policy" }],
      },
    })
  )
  pushTimeline()
  expect(
    await screen.findByText(/Canceled · Quota used, undelivered/)
  ).toBeVisible()
  fireEvent.click(
    screen.getByRole("button", { name: "Ask the lead to summarize" })
  )
  expect(mock.requestSummary).toHaveBeenCalledWith(
    expect.objectContaining({
      roomId: room.id,
      runId: run.runId,
      generation: run.generation,
    })
  )
})

it("collects the current run before continuing from an inline mention limit", async () => {
  mock.listMessages.mockResolvedValue(
    page({
      items: [
        {
          ...firstMessage,
          postId: "blocked-post",
          mentionRejections: [{ code: "mention_round_limit", httpStatus: 422 }],
        },
      ],
      lastPublicSeq: "1",
      nextAfterSeq: "1",
      stateRev: "20",
      controlState: { ...run, state: "active", deliveries: [] },
    })
  )
  mock.collect.mockResolvedValue({
    ...run,
    state: "collecting",
    stateRev: "21",
  })
  mock.continueRound.mockResolvedValue({ runId: "run-2", stateRev: "23" })
  renderPage()
  fireEvent.click(
    await screen.findByRole("button", { name: "Continue one round" })
  )
  expect(mock.collect).toHaveBeenCalledWith(
    expect.objectContaining({
      roomId: room.id,
      runId: run.runId,
      generation: run.generation,
    })
  )
  expect(mock.continueRound).not.toHaveBeenCalled()
  mock.listMessages.mockResolvedValue(
    page({
      lastPublicSeq: "1",
      nextAfterSeq: "1",
      stateRev: "22",
      controlState: { ...run, stateRev: "22", deliveries: [] },
    })
  )
  pushTimeline()
  await waitFor(() =>
    expect(mock.continueRound).toHaveBeenCalledWith(
      expect.objectContaining({
        roomId: room.id,
        previousRunId: run.runId,
        expectedStateRev: "22",
      })
    )
  )
})

it("exposes TODO actions and saved suggestions only on the published group message", async () => {
  const suggestion = {
    id: "suggestion-1",
    conversationId: firstMessage.sourceConversationId,
    turnKey: firstMessage.sourceTurnKey,
    roomId: room.id,
    memberId: firstMessage.memberId,
    goalId: "goal-1",
    relation: "continue",
    summary: "Add a test",
    status: "pending",
    createdAt: firstMessage.createdAt,
    resolvedAt: null,
  }
  mock.roomTodoPolicy.mockResolvedValue({
    enabled: true,
    canAddMessage: true,
    canTrack: false,
  })
  mock.listMessages.mockResolvedValue(page({ controlState: run }))
  mock.resolveTodoSuggestion.mockResolvedValue({
    ...suggestion,
    status: "adopted",
  })
  mock.addTodoMessage.mockResolvedValue({ id: "goal-2" })
  renderPage()
  await waitFor(() => expect(mock.listTodoSuggestions).toHaveBeenCalled())
  preview("1", "Working", "reviewer", run.runId)
  expect(screen.getByText("Working")).toBeVisible()
  expect(
    screen.queryByRole("button", { name: messages.Todo.addMessage })
  ).not.toBeInTheDocument()

  mock.listTodoSuggestions.mockResolvedValue([suggestion])
  mock.listMessages.mockResolvedValue(
    page({
      items: [firstMessage],
      controlState: run,
      nextAfterSeq: "1",
      lastPublicSeq: "1",
    })
  )
  pushTimeline()
  expect(await screen.findByText(messages.Todo.suggestionPending)).toBeVisible()
  fireEvent.click(
    screen.getByRole("button", { name: messages.Todo.suggestionAdopt })
  )
  expect(await screen.findByText(messages.Todo.suggestionAdopted)).toBeVisible()
  expect(mock.resolveTodoSuggestion).toHaveBeenCalledWith("suggestion-1", true)
  fireEvent.click(
    screen.getByRole("button", { name: messages.Todo.addMessage })
  )
  expect(
    await screen.findByRole("button", { name: messages.Todo.messageAdded })
  ).toBeDisabled()
  expect(mock.addTodoMessage).toHaveBeenCalledWith({
    roomId: room.id,
    messageId: firstMessage.messageId,
  })
})

it("sends a selected member ID and replaces the pending bubble with the matching public message", async () => {
  let finish: (() => void) | undefined
  mock.send.mockImplementation(
    (request: { clientMessageId: string }) =>
      new Promise((resolve) => {
        finish = () => {
          mock.listMessages.mockResolvedValue(
            page({
              items: [
                {
                  ...firstMessage,
                  senderKind: "user",
                  senderSnapshot: { name: "You" },
                  memberId: null,
                  sourceTurnKey: null,
                  bodyMd: "Review this",
                  clientMessageId: request.clientMessageId,
                },
              ],
              nextAfterSeq: "1",
              lastPublicSeq: "1",
            })
          )
          resolve({
            messageId: "message-1",
            seq: "1",
            runId: "run-1",
            generation: "12",
            stateRev: "20",
            deliveries: [],
          })
        }
      })
  )

  renderPage()
  const input = await screen.findByRole("textbox")
  await waitFor(() => expect(input).toBeEnabled())
  fireEvent.click(screen.getByRole("button", { name: "@Reviewer" }))
  fireEvent.change(input, { target: { value: "Review this" } })
  fireEvent.click(screen.getByRole("button", { name: "Send" }))
  const optimistic = screen.getByText("Review this").closest("article")
  expect(optimistic).toBeInTheDocument()
  expect(mock.send).toHaveBeenCalledWith({
    roomId: room.id,
    clientMessageId: expect.any(String),
    text: "Review this",
    mentionMemberIds: ["reviewer"],
    blind: false,
    expectedBindingRev: "10",
  })

  await act(async () => finish?.())
  const final = screen.getByText("Review this").closest("article")
  expect(final).toBe(optimistic)
  expect(final).toHaveAttribute("data-seq", "1")
  expect(screen.getAllByText("Review this")).toHaveLength(1)
})

it("keeps the newest preview and replaces it on the original bubble when its final sequence arrives", async () => {
  renderPage()
  const input = await screen.findByRole("textbox")
  await waitFor(() => expect(input).toBeEnabled())
  preview("9007199254740993", "Current stream")
  const original = screen.getByText("Current stream").closest("article")
  preview("9007199254740992", "Old stream")
  expect(screen.queryByText("Old stream")).toBeNull()

  mock.listMessages.mockResolvedValue(
    page({
      items: [firstMessage],
      nextAfterSeq: "1",
      lastPublicSeq: "1",
      controlState: {
        ...run,
        deliveries: [{ ...receipt, status: "completed" }],
      },
    })
  )
  pushTimeline()
  const recorded = await screen.findByText("Recorded response")
  expect(recorded.closest("article")).toBe(original)
  preview("9007199254740994", "Late stream")
  expect(screen.queryByText("Late stream")).toBeNull()
})

it("keeps a member's proactive chat and handoff alongside the unfinished final reply", async () => {
  renderPage()
  await waitFor(() => expect(screen.getByRole("textbox")).toBeEnabled())
  preview("1", "Still working")
  const original = screen.getByText("Still working").closest("article")
  const posts = [
    { ...firstMessage, postId: "p1", bodyMd: "Question for the group" },
    {
      ...firstMessage,
      postId: "p2",
      messageId: "second",
      seq: "2",
      kind: "handoff",
      bodyMd: "Review the draft",
    },
  ]
  mock.listMessages.mockResolvedValue(
    page({
      items: posts,
      nextAfterSeq: "2",
      lastPublicSeq: "2",
      controlState: run,
    })
  )
  pushTimeline()
  expect(await screen.findByText("Review the draft")).toBeVisible()
  expect(screen.getByText("Question for the group")).toBeVisible()
  expect(screen.getByText("Still working").closest("article")).toBe(original)
  mock.listMessages.mockResolvedValue(
    page({
      items: [{ ...firstMessage, messageId: "last", seq: "3" }],
      nextAfterSeq: "3",
      lastPublicSeq: "3",
      controlState: run,
    })
  )
  pushTimeline()
  expect(
    (await screen.findByText("Recorded response")).closest("article")
  ).toBe(original)
  expect(screen.getByText("Question for the group")).toBeVisible()
})

it.each([
  "failed",
  "canceled",
  "not_sent",
  "rejected",
  "completed",
] satisfies GroupChatDeliveryReceipt["status"][])(
  "settles only the matching preview for a %s receipt and ignores its late chunks",
  async (status) => {
    mock.listMessages.mockResolvedValue(
      page({
        stateRev: "20",
        controlState: { ...run, state: "active", deliveries: [receipt] },
      })
    )
    renderPage()
    await screen.findByRole("button", { name: "Stop round" })
    preview("1", "Matching stream")
    preview("1", "Another member", "lead")
    preview("1", "Another turn", "reviewer", "turn-2")
    expect(screen.getByText("Matching stream")).toBeVisible()

    mock.listMessages.mockResolvedValue(
      page({
        stateRev: "21",
        controlState: {
          ...run,
          state: "active",
          deliveries: [{ ...receipt, status }],
        },
      })
    )
    pushTimeline()
    await waitFor(() =>
      expect(screen.queryByText("Matching stream")).toBeNull()
    )
    expect(screen.getByText("Another member")).toBeVisible()
    expect(screen.getByText("Another turn")).toBeVisible()

    mock.listMessages.mockResolvedValue(
      page({
        stateRev: "22",
        controlState: { ...run, runId: "run-2", deliveries: [] },
      })
    )
    pushTimeline()
    await waitFor(() =>
      expect(screen.getByRole("textbox", { name: "Group Chat" })).toBeEnabled()
    )
    expect(screen.queryByText("Another member")).toBeNull()
    expect(screen.queryByText("Another turn")).toBeNull()
    preview("2", "Late matching stream")
    preview("2", "Late unpublished stream", "reviewer", "turn-2")
    preview("1", "New run stream", "reviewer", "turn-3")
    expect(screen.queryByText("Late matching stream")).toBeNull()
    expect(screen.queryByText("Late unpublished stream")).toBeNull()
    expect(screen.getByText("New run stream")).toBeVisible()
  }
)

it("continues streaming after a delivery_unknown receipt recovers to running", async () => {
  mock.listMessages.mockResolvedValue(
    page({
      stateRev: "20",
      controlState: { ...run, state: "active", deliveries: [receipt] },
    })
  )
  renderPage()
  await screen.findByRole("button", { name: "Stop round" })
  preview("1", "Initial stream")

  mock.listMessages.mockResolvedValue(
    page({
      stateRev: "21",
      controlState: {
        ...run,
        state: "active",
        deliveries: [
          { ...receipt, status: "delivery_unknown", reasonCode: "ack_timeout" },
        ],
      },
    })
  )
  await act(async () => emit("group-chat://timeline", { roomId: room.id }))
  expect(screen.getByText("Initial stream")).toBeVisible()

  mock.listMessages.mockResolvedValue(
    page({
      stateRev: "22",
      controlState: { ...run, state: "active", deliveries: [receipt] },
    })
  )
  await act(async () => emit("group-chat://timeline", { roomId: room.id }))
  preview("2", "Recovered stream")
  expect(screen.getByText("Recovered stream")).toBeVisible()
})

it("keeps a recoverable delivery_unknown preview and clears an exited one in the same run", async () => {
  mock.listMessages.mockResolvedValue(
    page({ controlState: { ...run, state: "active", deliveries: [receipt] } })
  )
  renderPage()
  await screen.findByRole("button", { name: "Stop round" })
  preview("1", "Unconfirmed stream")
  preview("1", "Exited stream", "lead", "exited-turn")
  expect(screen.getByText("Exited stream")).toBeVisible()

  mock.listMessages.mockResolvedValue(
    page({
      stateRev: "20",
      controlState: {
        ...run,
        state: "active",
        deliveries: [
          {
            ...receipt,
            status: "delivery_unknown",
            reasonCode: "response_unconfirmed",
          },
          {
            ...receipt,
            receiptId: "exited-receipt",
            targetMemberId: "lead",
            turnKey: "exited-turn",
            status: "delivery_unknown",
            reasonCode: "execution_exited",
          },
        ],
      },
    })
  )
  await act(async () => emit("group-chat://timeline", { roomId: room.id }))
  expect(screen.getByText("Unconfirmed stream")).toBeVisible()
  expect(screen.queryByText("Exited stream")).toBeNull()
  preview("2", "Late exited stream", "lead", "exited-turn")
  expect(screen.queryByText("Late exited stream")).toBeNull()
})

it("preserves an early preview for the next run and hides late chunks for the old run", async () => {
  mock.listMessages.mockResolvedValue(
    page({
      stateRev: "20",
      controlState: { ...run, state: "active", deliveries: [receipt] },
    })
  )
  renderPage()
  await screen.findByRole("button", { name: "Stop round" })
  preview("1", "Previous run", "reviewer", "turn-1", run.runId)
  preview("1", "Early next run", "reviewer", "turn-2", "run-2")
  expect(screen.getByText("Previous run")).toBeVisible()
  expect(screen.queryByText("Early next run")).toBeNull()

  mock.listMessages.mockResolvedValue(
    page({
      stateRev: "21",
      controlState: { ...run, runId: "run-2", state: "active", deliveries: [] },
    })
  )
  await act(async () => emit("group-chat://timeline", { roomId: room.id }))
  expect(screen.getByText("Early next run")).toBeVisible()
  expect(screen.queryByText("Previous run")).toBeNull()
  preview("1", "Late old turn", "lead", "old-unseen", run.runId)
  expect(screen.queryByText("Late old turn")).toBeNull()
})

it.each([
  { bindingRev: "8", stateRev: "7", resetRequired: true },
  { bindingRev: "8", stateRev: "12", resetRequired: false },
  { bindingRev: "12", stateRev: "12", resetRequired: false },
  { bindingRev: "10", stateRev: "7", resetRequired: true },
])(
  "refreshes room metadata and resets its cursor for binding $bindingRev, resetRequired $resetRequired",
  async ({ bindingRev, stateRev, resetRequired }) => {
    mock.listMessages.mockResolvedValue(
      page({
        items: [firstMessage],
        nextAfterSeq: "1",
        lastPublicSeq: "1",
      })
    )
    renderPage()
    const input = await screen.findByRole("textbox", { name: "Group Chat" })
    await waitFor(() => expect(input).toBeEnabled())
    expect(screen.getByText("Recorded response")).toBeVisible()
    preview("1", "Old preview", "reviewer", "old-turn")
    expect(screen.getByText("Old preview")).toBeVisible()

    let finishRead: (() => void) | undefined
    mock.listRooms.mockResolvedValue([
      {
        ...room,
        title: "Refreshed Engineering",
        bindingRev,
        updatedAt: "2026-11-30T00:00:00Z",
      },
      other,
    ])
    mock.listMessages.mockImplementation(({ afterSeq }) => {
      if (afterSeq === "1")
        return Promise.resolve(
          page({ nextAfterSeq: "1", bindingRev, stateRev, resetRequired })
        )
      if (afterSeq === "2")
        return Promise.resolve(
          page({ nextAfterSeq: "2", lastPublicSeq: "2", bindingRev, stateRev })
        )
      return new Promise((resolve) => {
        finishRead = () =>
          resolve(
            page({
              bindingRev,
              stateRev,
              items: [
                {
                  ...firstMessage,
                  bodyMd: "Refreshed response",
                  seq: "2",
                },
              ],
              nextAfterSeq: "2",
              lastPublicSeq: "2",
            })
          )
      })
    })
    mock.send.mockRejectedValue({ code: "room_collecting", message: "Busy" })
    pushTimeline()

    await screen.findByRole("heading", { name: "Refreshed Engineering" })
    expect(screen.queryByText("Recorded response")).toBeNull()
    expect(screen.queryByText("Old preview")).toBeNull()
    expect(input).toBeDisabled()
    await waitFor(() => expect(finishRead).toBeDefined())
    await act(async () => finishRead?.())
    expect(await screen.findByText("Refreshed response")).toBeVisible()
    preview("2", "Late old preview", "reviewer", "old-turn")
    expect(screen.queryByText("Late old preview")).toBeNull()

    expect(input).toBeEnabled()
    fireEvent.change(input, { target: { value: "Send after refresh" } })
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Send" }))
    })
    expect(mock.send).toHaveBeenCalledWith(
      expect.objectContaining({ expectedBindingRev: bindingRev })
    )
  }
)

it("uses the incremental cursor and shows private progress when the empty page advances state", async () => {
  mock.listMessages.mockImplementation(({ afterSeq }) =>
    Promise.resolve(
      afterSeq === "1"
        ? page({
            nextAfterSeq: "1",
            lastPublicSeq: "1",
            stateRev: "20",
            controlState: {
              ...run,
              state: "collecting",
              blindState: "private",
              blindCompleted: 1,
              blindTotal: 2,
              blindDeadlineAt: "2026-12-01T00:03:00Z",
            },
          })
        : page({ items: [firstMessage], nextAfterSeq: "1", lastPublicSeq: "1" })
    )
  )
  mock.publish.mockImplementation(async () => ({
    ...run,
    blindState: "published",
  }))
  renderPage()
  await screen.findByText("Recorded response")
  pushTimeline()
  const publish = await screen.findByRole("button", { name: "Publish now" })
  expect(mock.listMessages).toHaveBeenCalledWith({
    roomId: room.id,
    afterSeq: "1",
    knownStateRev: "11",
  })
  expect(screen.getByRole("progressbar")).toHaveAttribute("value", "1")
  fireEvent.click(publish)
  expect(mock.publish).toHaveBeenCalledWith({
    roomId: room.id,
    generation: "12",
    runId: "run-1",
    requestId: expect.any(String),
  })
})

it("loads the frozen history above public messages and reads the selected message's scoped session", async () => {
  mock.listMessages.mockResolvedValue(
    page({
      items: [firstMessage],
      nextAfterSeq: "1",
      lastPublicSeq: "1",
      legacyHistoryRef: {
        conversationId: 30,
        externalId: "old",
        messageCount: 1,
      },
    })
  )
  mock.legacy.mockResolvedValue({
    summary: { id: 30, agent_type: "codex" },
    turns: [{ id: "Frozen history", role: "user", blocks: [] }],
  })
  renderPage()
  const legacy = await screen.findByText("Frozen history")
  const recorded = await screen.findByText("Recorded response")
  expect(
    legacy.compareDocumentPosition(recorded) & Node.DOCUMENT_POSITION_FOLLOWING
  ).toBeTruthy()
  expect(mock.legacy).toHaveBeenCalledWith(room.id)
  fireEvent.click(screen.getByRole("button", { name: "View session" }))
  fireEvent.click(
    screen.getByRole("button", { name: "Read scoped transcript" })
  )
  expect(mock.session).toHaveBeenCalledWith(room.id, "message-1")
})

it("requests authenticated incremental pages without skipping over the server cursor", async () => {
  const seq = "9007199254740993"
  const seq2 = "9007199254740994"
  mock.listMessages.mockImplementation(({ afterSeq }) =>
    Promise.resolve(
      !afterSeq
        ? page({
            items: [{ ...firstMessage, seq }],
            nextAfterSeq: seq,
            lastPublicSeq: seq2,
            hasMore: true,
          })
        : afterSeq === seq
          ? page({
              items: [
                {
                  ...firstMessage,
                  messageId: "m2",
                  seq: seq2,
                  sourceTurnKey: "t2",
                  bodyMd: "Second page",
                },
              ],
              nextAfterSeq: seq2,
              lastPublicSeq: seq2,
            })
          : page({ nextAfterSeq: seq2, lastPublicSeq: seq2 })
    )
  )
  renderPage()
  expect(await screen.findByText("Second page")).toBeVisible()
  expect(screen.getAllByText("Recorded response")).toHaveLength(1)
  expect(mock.listMessages).toHaveBeenCalledWith({
    roomId: room.id,
    afterSeq: seq,
    knownStateRev: "11",
  })
})

it("polls only a visible room on a shared data directory and refreshes immediately on focus", async () => {
  vi.useFakeTimers()
  const visibility = vi.spyOn(document, "hidden", "get").mockReturnValue(false)
  let sharedDirectory = false
  let bindingRev = room.bindingRev
  mock.listMessages.mockImplementation(({ roomId }) =>
    Promise.resolve(
      page({
        bindingRev,
        sharedDirectory: sharedDirectory && roomId === room.id,
      })
    )
  )
  renderPage()
  await act(async () => {})
  const withoutPeer = mock.listMessages.mock.calls.length
  await act(async () => vi.advanceTimersByTimeAsync(6_000))
  expect(mock.listMessages).toHaveBeenCalledTimes(withoutPeer)
  sharedDirectory = true
  await act(async () => emit("group-chat://peer", {}))
  expect(mock.listMessages).toHaveBeenCalledTimes(withoutPeer + 1)
  const initial = mock.listMessages.mock.calls.length
  await act(async () => vi.advanceTimersByTimeAsync(1_999))
  expect(mock.listMessages).toHaveBeenCalledTimes(initial)
  await act(async () => vi.advanceTimersByTimeAsync(1))
  expect(mock.listMessages).toHaveBeenCalledTimes(initial + 1)
  visibility.mockReturnValue(true)
  fireEvent(document, new Event("visibilitychange"))
  await act(async () => vi.advanceTimersByTimeAsync(6_000))
  expect(mock.listMessages).toHaveBeenCalledTimes(initial + 1)

  visibility.mockReturnValue(false)
  fireEvent(window, new Event("focus"))
  await act(async () => {})
  expect(mock.listMessages).toHaveBeenCalledTimes(initial + 2)

  bindingRev = "12"
  await act(async () => emit("group-chat://timeline", { roomId: room.id }))
  const awaitingRoomList = mock.listMessages.mock.calls.length
  await act(async () => vi.advanceTimersByTimeAsync(6_000))
  expect(mock.listMessages).toHaveBeenCalledTimes(awaitingRoomList + 3)

  bindingRev = room.bindingRev
  fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
  await act(async () => {})
  const didSwitch = mock.listMessages.mock.calls.length
  await act(async () => vi.advanceTimersByTimeAsync(6_000))
  expect(mock.listMessages).toHaveBeenCalledTimes(didSwitch)
  expect(mock.listMessages.mock.lastCall?.[0]).toMatchObject({
    roomId: other.id,
  })
})

it("stops after two same-process room-list retries and still refreshes on events", async () => {
  vi.useFakeTimers()
  renderPage()
  await act(async () => {})

  mock.listMessages.mockResolvedValue(page({ bindingRev: "12" }))
  await act(async () => emit("group-chat://timeline", { roomId: room.id }))
  const initial = mock.listMessages.mock.calls.length
  await act(async () => vi.advanceTimersByTimeAsync(12_000))
  expect(mock.listMessages).toHaveBeenCalledTimes(initial + 2)

  mock.listMessages.mockResolvedValue(page({ items: [firstMessage] }))
  await act(async () => emit("group-chat://timeline", { roomId: room.id }))
  expect(screen.getByText("Recorded response")).toBeVisible()
  expect(mock.listMessages).toHaveBeenCalledTimes(initial + 3)
  await act(async () => vi.advanceTimersByTimeAsync(12_000))
  expect(mock.listMessages).toHaveBeenCalledTimes(initial + 3)
})

it("ignores a late read for the previous room and reads after reconnect", async () => {
  let finish: (() => void) | undefined
  mock.listMessages.mockImplementation(({ roomId }) =>
    roomId === room.id
      ? new Promise((resolve) => {
          finish = () => resolve(page({ items: [firstMessage] }))
        })
      : Promise.resolve(page())
  )
  renderPage()
  fireEvent.click(await screen.findByRole("button", { name: /^Design/ }))
  await act(async () => finish?.())
  expect(screen.queryByText("Recorded response")).toBeNull()
  const before = mock.listMessages.mock.calls.length
  await act(async () => {
    for (const ready of mock.ready) ready()
  })
  expect(mock.listMessages.mock.calls.length).toBeGreaterThan(before)
  expect(mock.listMessages.mock.lastCall?.[0]).toMatchObject({
    roomId: other.id,
  })
})

it("keeps one usable member bar while refreshing a bound room", async () => {
  mock.listRooms.mockResolvedValue([
    {
      ...room,
      conversationId: 30,
      members: [
        ...room.members,
        { ...lead, id: "builder", name: "Builder", role: "build" },
        { ...lead, id: "tester", name: "Tester", role: "test" },
      ],
    },
  ])
  mock.listMessages.mockResolvedValue(
    page({ items: [firstMessage], nextAfterSeq: "1", lastPublicSeq: "1" })
  )
  renderPage()
  await screen.findByText("Recorded response")

  for (let i = 2; i <= 9; i += 1) {
    const seq = String(i)
    const bodyMd = `Response ${seq}`
    mock.listMessages.mockResolvedValue(
      page({
        items: [
          {
            ...firstMessage,
            messageId: `message-${seq}`,
            sourceTurnKey: `turn-${seq}`,
            seq,
            bodyMd,
          },
        ],
        nextAfterSeq: seq,
        lastPublicSeq: seq,
      })
    )
    pushTimeline()
    await screen.findByText(bodyMd)
  }

  const bars = screen.getAllByRole("navigation", { name: "Members" })
  expect(bars).toHaveLength(1)
  expect(within(bars[0]).getAllByRole("button")).toHaveLength(4)
  const reviewer = within(bars[0]).getByRole("button", { name: "Reviewer" })
  fireEvent.click(reviewer)
  expect(reviewer).toHaveAttribute("aria-pressed", "true")
  expect(screen.getByText("Response 9").closest("article")).toHaveAttribute(
    "data-member-highlighted",
    "true"
  )
})

it("highlights the selected member without changing the timeline and collapses consecutive progress", async () => {
  const progress = {
    ...firstMessage,
    kind: "progress",
    sourceTurnKey: null,
  }
  mock.listMessages.mockResolvedValue(
    page({
      items: [
        firstMessage,
        { ...progress, bodyMd: "Started", messageId: "p2", seq: "2" },
        {
          ...progress,
          bodyMd: "Finished checking",
          messageId: "p3",
          seq: "3",
          createdAt: "2026-12-01T00:00:04Z",
        },
      ],
      nextAfterSeq: "3",
      lastPublicSeq: "3",
    })
  )
  renderPage()
  const recorded = await screen.findByText("Recorded response")
  const member = screen.getByRole("button", { name: "Reviewer" })
  fireEvent.click(member)
  expect(recorded.closest("article")).toHaveAttribute(
    "data-member-highlighted",
    "true"
  )
  expect(member).toHaveAttribute("aria-pressed", "true")
  fireEvent.click(member)
  expect(recorded.closest("article")).not.toHaveAttribute(
    "data-member-highlighted"
  )
  const progressSummary = screen.getByText("Reviewer · +2 progress updates")
  expect(progressSummary.closest("details")).not.toHaveAttribute("open")
})

it("routes a continued round using the displayed run and exact room revision", async () => {
  mock.listMessages.mockResolvedValue(
    page({
      stateRev: "9007199254740993",
      controlState: run,
    })
  )
  mock.continueRound.mockRejectedValue({
    code: "room_budget_exhausted",
    message: "Round limit reached",
  })
  renderPage()
  const button = await screen.findByRole("button", { name: "Continue round" })
  fireEvent.change(screen.getByRole("textbox", { name: "Group Chat" }), {
    target: { value: "Check again" },
  })
  fireEvent.click(button)
  expect(mock.continueRound).toHaveBeenCalledWith({
    roomId: room.id,
    clientMessageId: expect.any(String),
    text: "Check again",
    blind: false,
    expectedBindingRev: "10",
    previousRunId: "run-1",
    expectedStateRev: "9007199254740993",
  })
  expect(mock.send).not.toHaveBeenCalled()
  expect(await screen.findByText("Round limit reached")).toBeVisible()
})

it("sends blind mode only when selected and restores the draft if privacy admission fails", async () => {
  mock.send.mockRejectedValue({
    code: "blind_isolation_unavailable",
    message: "Runtime cannot isolate replies",
  })
  renderPage()
  const input = await screen.findByRole("textbox", { name: "Group Chat" })
  const blind = screen.getByRole("switch", { name: /Blind review/ })
  await waitFor(() => expect(input).toBeEnabled())
  expect(blind).not.toBeChecked()
  expect(screen.getByText("Publishes after 180 s")).toBeVisible()
  fireEvent.click(blind)
  fireEvent.change(input, { target: { value: "Review privately" } })
  fireEvent.click(screen.getByRole("button", { name: "Send" }))
  expect(mock.send).toHaveBeenCalledWith(
    expect.objectContaining({ blind: true })
  )
  expect(
    await screen.findByText(messages.GroupChat.blindUnavailable)
  ).toBeVisible()
  expect(input).toHaveValue("Review privately")
  expect(blind).toBeChecked()
})

it("allows a public round in a room whose blind-review default is on", async () => {
  mock.listRooms.mockResolvedValue([{ ...room, blindDefault: true }, other])
  mock.send.mockRejectedValue({
    code: "invalid_input",
    message: "Request rejected",
  })
  renderPage()
  const input = await screen.findByRole("textbox", { name: "Group Chat" })
  const blind = screen.getByRole("switch", { name: /Blind review/ })
  await waitFor(() => expect(input).toBeEnabled())
  expect(blind).toBeChecked()
  fireEvent.click(blind)
  fireEvent.change(input, { target: { value: "Review in public" } })
  fireEvent.click(screen.getByRole("button", { name: "Send" }))
  expect(mock.send).toHaveBeenCalledWith(
    expect.objectContaining({ blind: false })
  )
  await waitFor(() => expect(input).toHaveValue("Review in public"))
  expect(blind).not.toBeChecked()
})

it("keeps the selected ID and plain draft across room switches and shows the direct route in the picker", async () => {
  const duplicate = { ...room.members[0], id: "audit", role: "security" }
  mock.listRooms.mockResolvedValue([
    { ...room, members: [...room.members, duplicate] },
    other,
  ])
  renderPage()
  const input = await screen.findByRole("textbox", { name: "Group Chat" })
  await waitFor(() => expect(input).toBeEnabled())
  fireEvent.change(input, { target: { value: "Review" } })
  fireEvent.click(
    screen.getByRole("button", { name: messages.GroupChat.mentionOpen })
  )
  expect(screen.getByText(messages.GroupChat.mentionDirectHint)).toBeVisible()
  fireEvent.click(screen.getByRole("option", { name: /Reviewer security/ }))
  expect(input).toHaveValue("Review ")
  fireEvent.click(screen.getByRole("button", { name: /^Design/ }))
  expect(screen.getByRole("textbox", { name: "Group Chat" })).toHaveValue("")
  fireEvent.click(screen.getByRole("button", { name: /^Engineering/ }))
  expect(screen.getByRole("textbox", { name: "Group Chat" })).toHaveValue(
    "Review "
  )
  expect(
    screen.getByRole("button", { name: /Remove.*Reviewer.*security/ })
  ).toBeVisible()
})

it("ignores repeated Enter and composition while the mention picker is open", async () => {
  renderPage()
  const input = await screen.findByRole("textbox", { name: "Group Chat" })
  await waitFor(() => expect(input).toBeEnabled())
  fireEvent.compositionStart(input)
  fireEvent.change(input, { target: { value: "@无" } })
  fireEvent.keyDown(input, { key: "Enter" })
  expect(screen.queryByTestId("mention-popup")).toBeNull()
  fireEvent.compositionEnd(input)
  fireEvent.keyDown(input, { key: "Enter", repeat: true })
  expect(mock.send).not.toHaveBeenCalled()
})

it("deletes the confirmed room and shows the next room's timeline", async () => {
  mock.deleteRoom.mockImplementation(async () => {
    mock.listRooms.mockResolvedValue([other])
    return null
  })
  renderPage()
  fireEvent.click(
    await screen.findByRole("button", { name: "Delete Engineering" })
  )
  const dialog = screen.getByRole("dialog")
  fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }))
  await screen.findByRole("heading", { name: "Design" })
  expect(mock.deleteRoom).toHaveBeenCalledWith(room.id)
  expect(screen.queryByRole("button", { name: /Engineering/ })).toBeNull()
})

it("rechecks a bare name against the current roster and keeps ambiguous names as text", async () => {
  const duplicate = { ...room.members[0], id: "peer" }
  mock.listRooms
    .mockResolvedValueOnce([room])
    .mockResolvedValue([{ ...room, members: [...room.members, duplicate] }])
  mock.send.mockRejectedValue({
    code: "room_collecting",
    message: "Round is collecting",
  })
  renderPage()
  const input = await screen.findByRole("textbox", { name: "Group Chat" })
  await waitFor(() => expect(input).toBeEnabled())
  fireEvent.change(input, { target: { value: "@Reviewer inspect" } })
  fireEvent.click(screen.getByRole("button", { name: "Send" }))
  await waitFor(() => expect(mock.send).toHaveBeenCalledOnce())
  expect(mock.send.mock.lastCall?.[0]).toMatchObject({
    text: "@Reviewer inspect",
  })
  expect(mock.send.mock.lastCall?.[0]).not.toHaveProperty("mentionMemberIds")
  expect(screen.getByText(messages.GroupChat.mentionAmbiguous)).toBeVisible()
})

it("keeps newer input after a definitive rejection and restores the old draft only when the composer is empty", async () => {
  let reject: ((error: unknown) => void) | undefined
  mock.send.mockImplementation(
    () =>
      new Promise((_, failed) => {
        reject = failed
      })
  )
  renderPage()
  const input = await screen.findByRole("textbox", { name: "Group Chat" })
  await waitFor(() => expect(input).toBeEnabled())
  fireEvent.change(input, { target: { value: "First message" } })
  fireEvent.click(screen.getByRole("button", { name: "Send" }))
  fireEvent.change(input, { target: { value: "Newer draft" } })
  await act(async () =>
    reject?.({ code: "invalid_input", message: "First message rejected" })
  )
  expect(screen.getByRole("alert")).toHaveTextContent("First message rejected")
  expect(input).toHaveValue("Newer draft")
  expect(screen.queryByText("First message")).toBeNull()
})

it("keeps an unknown send pending until reconciliation and reuses its ID on manual retry", async () => {
  mock.send.mockRejectedValue(new Error("Connection lost"))
  renderPage()
  const input = await screen.findByRole("textbox", { name: "Group Chat" })
  await waitFor(() => expect(input).toBeEnabled())
  fireEvent.change(input, { target: { value: "Check once" } })
  fireEvent.click(screen.getByRole("button", { name: "Send" }))
  const retry = await screen.findByRole("button", { name: "Retry send" })
  const request = mock.send.mock.lastCall?.[0]
  fireEvent.click(screen.getByRole("button", { name: "Check send receipt" }))
  expect(mock.send).toHaveBeenCalledOnce()
  fireEvent.click(retry)
  expect(mock.send).toHaveBeenCalledTimes(2)
  expect(mock.send.mock.lastCall?.[0]).toEqual(request)
  expect(screen.getAllByText("Check once")).toHaveLength(1)
})

it("keeps expert-team role sections within the host's message", async () => {
  mock.listRooms.mockResolvedValue([{ ...room, mode: "team" }])
  mock.listMessages.mockResolvedValue(
    page({
      items: [
        {
          ...firstMessage,
          kind: "summary",
          memberId: "lead",
          senderSnapshot: { name: "Lead" },
          bodyMd: "Outline\n### [Round #1 | Role: reviewer]\nReview notes",
        },
      ],
      nextAfterSeq: "1",
      lastPublicSeq: "1",
    })
  )
  renderPage()
  const reply = (await screen.findByText("Review notes")).closest("article")
  expect(reply).toHaveTextContent("Lead")
  expect(reply).toHaveTextContent("Host summary")
  expect(reply).toHaveTextContent("Reviewer")
  expect(screen.queryByRole("switch", { name: /Blind review/ })).toBeNull()
})

it("answers a public member's pending decision and drops cards when a private round is shown", async () => {
  const pendingPermission = {
    request_id: "permission-1",
    tool_call_id: "tool-1",
    tool_call: { title: "Check repository" },
    options: [],
    created_at: firstMessage.createdAt,
  }
  const deliveries = [
    {
      receiptId: "delivery-1",
      runId: run.runId,
      requestId: "client-1",
      bindingRev: room.bindingRev,
      targetMemberId: "reviewer",
      status: "running",
      connectionId: "authorized-connection",
      blockingPrompts: { pending_permission: pendingPermission },
    },
  ]
  const publicRun = { ...run, state: "active", deliveries }
  mock.listMessages.mockResolvedValue(
    page({ stateRev: "20", controlState: publicRun })
  )
  renderPage()
  fireEvent.click(await screen.findByRole("button", { name: "Allow member" }))
  expect(mock.permission).toHaveBeenCalledWith(
    "authorized-connection",
    "permission-1",
    "allow"
  )

  mock.listMessages.mockResolvedValue(
    page({
      stateRev: "21",
      controlState: {
        ...publicRun,
        state: "collecting",
        blindState: "private",
        blindTotal: 1,
      },
    })
  )
  pushTimeline()
  await screen.findByRole("button", { name: "Publish now" })
  expect(screen.queryByRole("button", { name: "Allow member" })).toBeNull()
})

it("coalesces member status updates to a minimum 500 ms spacing", async () => {
  vi.useFakeTimers()
  const receipt = {
    receiptId: "delivery-1",
    runId: run.runId,
    requestId: "client-1",
    bindingRev: room.bindingRev,
    targetMemberId: "reviewer",
    status: "running",
  }
  mock.listMessages.mockResolvedValue(
    page({
      stateRev: "20",
      controlState: { ...run, state: "active", deliveries: [receipt] },
    })
  )
  renderPage()
  await act(async () => {})
  await act(async () => vi.advanceTimersByTimeAsync(0))
  const reviewer = screen.getByRole("button", { name: "Reviewer" })
  expect(reviewer).toHaveAttribute("aria-description", "Running")

  mock.listMessages.mockResolvedValue(
    page({
      stateRev: "21",
      controlState: {
        ...run,
        deliveries: [{ ...receipt, status: "completed" }],
      },
    })
  )
  pushTimeline()
  await act(async () => {})
  await act(async () => vi.advanceTimersByTimeAsync(499))
  expect(reviewer).toHaveAttribute("aria-description", "Running")
  await act(async () => vi.advanceTimersByTimeAsync(1))
  expect(reviewer).toHaveAttribute("aria-description", "Completed")
})

it("shows a workspace-blocked delivery as queued alongside a running member", async () => {
  mock.listMessages.mockResolvedValue(
    page({
      stateRev: "20",
      controlState: {
        ...run,
        state: "active",
        deliveries: [
          receipt,
          {
            ...receipt,
            receiptId: "delivery-2",
            targetMemberId: "lead",
            status: "queued",
            reasonCode: "workspace_lease_conflict",
          },
        ],
      },
    })
  )
  renderPage()
  const leadButton = await screen.findByRole("button", { name: "Lead · Lead" })
  const reviewer = screen.getByRole("button", { name: "Reviewer" })
  await waitFor(() => expect(leadButton).toHaveAccessibleDescription("Queued"))
  expect(reviewer).toHaveAccessibleDescription("Running")
  expect(screen.getByText("Lead is waiting for the workspace.")).toBeVisible()
})
