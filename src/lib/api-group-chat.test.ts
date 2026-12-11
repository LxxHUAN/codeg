import { expect, it, vi } from "vitest"
import {
  acpPrompt,
  ensureGroupChatBinding,
  getExistingGroupChatBinding,
  getGroupChatSendReceipt,
  groupChatCollect,
  groupChatContinueRound,
  groupChatCreateRoom,
  groupChatDeleteRoom,
  groupChatGetRoomRun,
  groupChatGetDeliveryReceipts,
  groupChatListMessages,
  groupChatListRooms,
  groupChatListWiki,
  groupChatListWorkbuddyTeams,
  groupChatPublishBlind,
  groupChatReadLegacyHistory,
  groupChatReadMessageSession,
  groupChatReadWikiFile,
  groupChatRebindFolder,
  groupChatRequestSummary,
  groupChatSend,
  groupChatSetMentionPolicy,
  groupChatStopRound,
  groupChatSyncTask,
  groupChatUpdateRoom,
} from "./api"
import * as tauri from "./tauri"
import { TauriTransport } from "./transport/tauri-transport"
import { WebTransport } from "./transport/web-transport"
import type {
  CreateGroupChatRoomRequest,
  SyncGroupTaskRequest,
  UpdateGroupChatRoomRequest,
} from "./types"

const { call, invoke, transport } = vi.hoisted(() => ({
  call: vi.fn().mockResolvedValue(null),
  invoke: vi.fn().mockResolvedValue(null),
  transport: vi.fn(),
}))
vi.mock("@/lib/transport", () => ({
  getTransport: () => transport() ?? { call },
  isDesktop: () => false,
}))
vi.mock("@tauri-apps/api/core", () => ({ invoke }))

it.each(["desktop", "web"] as const)(
  "preserves timeline command envelopes and decimal revisions through %s",
  async (mode) => {
    const request = {
      roomId: "engineering",
      clientMessageId: "client-1",
      text: "Review",
      mentionMemberIds: ["reviewer"],
      blind: false,
      expectedBindingRev: "9007199254740993",
    }
    const continueRequest = {
      ...request,
      previousRunId: "run-1",
      expectedStateRev: "9007199254740995",
    }
    const list = {
      roomId: request.roomId,
      afterSeq: "9007199254740996",
      knownStateRev: "9007199254740995",
    }
    const publish = {
      roomId: request.roomId,
      runId: "run-1",
      generation: "9007199254740994",
      requestId: "publish-1",
    }
    const policy = {
      roomId: request.roomId,
      expectedMentionPolicyRev: "9007199254740997",
      allowMemberMentions: true,
      maxMentionHops: 3,
    }
    const callList = [
      ["group_chat_send", { request }, () => groupChatSend(request)],
      [
        "group_chat_continue_round",
        { request: continueRequest },
        () => groupChatContinueRound(continueRequest),
      ],
      ["group_chat_list_messages", list, () => groupChatListMessages(list)],
      [
        "group_chat_set_mention_policy",
        { request: policy },
        () => groupChatSetMentionPolicy(policy),
      ],
      [
        "group_chat_request_summary",
        { request: publish },
        () => groupChatRequestSummary(publish),
      ],
      [
        "group_chat_publish_blind",
        { request: publish },
        () => groupChatPublishBlind(publish),
      ],
      [
        "group_chat_get_delivery_receipts",
        {
          roomId: request.roomId,
          runId: publish.runId,
          clientMessageId: request.clientMessageId,
        },
        () =>
          groupChatGetDeliveryReceipts(
            request.roomId,
            publish.runId,
            request.clientMessageId
          ),
      ],
      [
        "group_chat_read_message_session",
        { roomId: request.roomId, messageId: "message-1" },
        () => groupChatReadMessageSession(request.roomId, "message-1"),
      ],
      [
        "group_chat_read_legacy_history",
        { roomId: request.roomId },
        () => groupChatReadLegacyHistory(request.roomId),
      ],
    ] as const
    const fetch = vi.fn(async () => Response.json(null))
    vi.stubGlobal("fetch", fetch)
    const target =
      mode === "desktop"
        ? new TauriTransport()
        : new WebTransport("https://codeg.example")
    try {
      for (const [command, payload, callApi] of callList) {
        transport.mockReturnValueOnce(target)
        await callApi()
        if (mode === "desktop") {
          expect(invoke.mock.lastCall).toEqual([command, payload])
        } else {
          const [url, options] = fetch.mock.lastCall as unknown as [
            string,
            RequestInit,
          ]
          expect(url).toBe(`https://codeg.example/api/${command}`)
          expect(options.method).toBe("POST")
          expect(JSON.parse(String(options.body))).toEqual(payload)
        }
      }
    } finally {
      vi.unstubAllGlobals()
    }
  }
)

it("passes the frozen group chat RPC names and camelCase payloads to transport", async () => {
  const id = "release"
  const relativePath = "outputs/report.html"
  const create: CreateGroupChatRoomRequest = {
    title: "Release review",
    mode: "team",
    lead: {
      id: "lead",
      name: "Lead",
      role: "Facilitator",
      agentType: "codex",
      strengths: ["Planning"],
      persona: "Evidence-first facilitator",
      promptMd: null,
      color: "#333333",
      short: "LE",
    },
    members: [],
    folderId: null,
    workspacePath: null,
    customWikiDir: "/wiki",
    collabRules: "Check the release criteria first.",
    maxRounds: 4,
    singleExecPolicy: "in_session",
    workbuddyTeamId: "workbuddy-team",
  }
  const update: UpdateGroupChatRoomRequest = {
    collabRules: "",
  }
  const sync: SyncGroupTaskRequest = { roomId: id, userQuery: "Review" }

  await groupChatListRooms()
  await groupChatCreateRoom(create)
  await groupChatUpdateRoom(id, update)
  await groupChatDeleteRoom(id)
  await groupChatListWorkbuddyTeams()
  await groupChatSyncTask(sync)
  await groupChatListWiki(id)
  await groupChatReadWikiFile(id, relativePath)

  expect(call.mock.calls).toEqual([
    ["group_chat_list_rooms", {}],
    ["group_chat_create_room", { request: create }],
    ["group_chat_update_room", { id, request: update }],
    ["group_chat_delete_room", { id }],
    ["group_chat_list_workbuddy_teams", {}],
    ["group_chat_sync_task", { request: { roomId: id, userQuery: "Review" } }],
    ["group_chat_list_wiki", { roomId: id }],
    ["group_chat_read_wiki_file", { roomId: id, relativePath }],
  ])
})

it("sends internal ACP context as a separate field through both transports", async () => {
  const fetch = vi.fn().mockResolvedValue(new Response("null"))
  vi.stubGlobal("fetch", fetch)
  const blocks = [{ type: "text", text: "Original request" }] as const
  const internalContext = "Internal roster and collaboration rules"
  const payload = {
    blocks,
    connectionId: "acp-1",
    folderId: 2,
    conversationId: 3,
    clientMessageId: "turn-1",
    trackTodoGoal: null,
    internalContext,
  }
  const send = (withContext: boolean) =>
    acpPrompt(
      "acp-1",
      [...blocks],
      2,
      3,
      "turn-1",
      null,
      null,
      withContext ? { internalContext } : undefined
    )
  try {
    transport.mockReturnValueOnce(new TauriTransport())
    await send(true)
    expect(invoke).toHaveBeenCalledWith("acp_prompt", payload)

    transport.mockReturnValueOnce(new WebTransport("https://codeg.example"))
    await send(true)
    expect(fetch).toHaveBeenCalledWith(
      "https://codeg.example/api/acp_prompt",
      expect.objectContaining({ method: "POST" })
    )
    expect(JSON.parse(fetch.mock.lastCall?.[1].body)).toEqual(payload)

    transport.mockReturnValueOnce(new TauriTransport())
    await send(false)
    expect(invoke.mock.lastCall?.[1]).not.toHaveProperty("internalContext")
  } finally {
    vi.unstubAllGlobals()
  }
})

it.each(["desktop", "web"] as const)(
  "reads and controls a durable round through the %s transport",
  async (mode) => {
    const request = {
      roomId: "release",
      runId: "run-23",
      generation: "9007199254740993",
      requestId: "control-1",
    }
    const stopping = {
      runId: request.runId,
      generation: request.generation,
      stateRev: "9007199254740994",
      state: "stopping",
      remainingCount: 3,
    }
    const fetch = vi.fn(() =>
      Promise.resolve(new Response(JSON.stringify(stopping)))
    )
    vi.stubGlobal("fetch", fetch)
    const target =
      mode === "desktop"
        ? new TauriTransport()
        : new WebTransport("https://codeg.example")
    const assertCommand = (command: string, payload: object) => {
      if (mode === "desktop") {
        expect(invoke.mock.lastCall).toEqual([command, payload])
      } else {
        const [url, options] = fetch.mock.lastCall as unknown as [
          string,
          RequestInit,
        ]
        expect(url).toBe(`https://codeg.example/api/${command}`)
        expect(options.method).toBe("POST")
        expect(JSON.parse(String(options.body))).toEqual(payload)
      }
    }
    try {
      transport.mockReturnValueOnce(target)
      if (mode === "desktop") invoke.mockResolvedValueOnce(stopping)
      await expect(groupChatGetRoomRun(request.roomId)).resolves.toEqual(
        stopping
      )
      assertCommand("group_chat_get_room_run", { roomId: request.roomId })

      transport.mockReturnValueOnce(target)
      if (mode === "desktop") invoke.mockResolvedValueOnce(stopping)
      await groupChatCollect(request)
      assertCommand("group_chat_collect", { request })

      transport.mockReturnValueOnce(target)
      if (mode === "desktop") invoke.mockResolvedValueOnce(stopping)
      await expect(groupChatStopRound(request)).resolves.toEqual(stopping)
      assertCommand("group_chat_stop_round", { request })
    } finally {
      vi.unstubAllGlobals()
    }
  }
)

it.each(["desktop", "web"] as const)(
  "binds, sends and queries the token with the same %s wire contract",
  async (mode) => {
    const fetch = vi.fn(async () => new Response("null"))
    vi.stubGlobal("fetch", fetch)
    const roomId = "room-4a"
    const clientMessageId = "optimistic-group-chat-abc"
    const target =
      mode === "desktop"
        ? new TauriTransport()
        : new WebTransport("https://codeg.example")
    const inspect = (command: string, payload: object) => {
      if (mode === "desktop") {
        expect(invoke.mock.lastCall).toEqual([command, payload])
      } else {
        const [url, request] = fetch.mock.lastCall as unknown as [
          string,
          RequestInit,
        ]
        expect(url).toBe(`https://codeg.example/api/${command}`)
        expect(request.method).toBe("POST")
        expect(JSON.parse(String(request.body))).toEqual(payload)
      }
    }
    try {
      transport.mockReturnValueOnce(target)
      await ensureGroupChatBinding(roomId)
      inspect("ensure_group_chat_binding", { roomId })

      transport.mockReturnValueOnce(target)
      await expect(getExistingGroupChatBinding(roomId)).resolves.toBeNull()
      inspect("ensure_group_chat_binding", { roomId, existingOnly: true })

      transport.mockReturnValueOnce(target)
      const rebind = {
        roomId,
        requestId: "rebind-7",
        expectedBindingRev: "9007199254740993",
        target: { folderId: 27, path: "/working/new-project" },
      }
      await groupChatRebindFolder(rebind)
      inspect("group_chat_rebind_folder", { request: rebind })

      transport.mockReturnValueOnce(target)
      const blocks = [{ type: "text" as const, text: "Review" }]
      const groupChatContext = {
        roomId,
        taskContent: "Review",
        expectedBindingRev: "9007199254740994",
        mentionMemberIds: ["reviewer-2"],
      }
      await acpPrompt("acp-group", blocks, 2, 3, clientMessageId, null, false, {
        groupChatContext,
      })
      inspect("acp_prompt", {
        connectionId: "acp-group",
        blocks,
        folderId: 2,
        conversationId: 3,
        clientMessageId,
        trackTodoGoal: false,
        groupChatContext,
      })

      transport.mockReturnValueOnce(target)
      await getGroupChatSendReceipt(roomId, clientMessageId)
      inspect("group_chat_send_receipt", { roomId, clientMessageId })

      if (mode === "desktop") {
        await tauri.ensureGroupChatBinding(roomId)
        inspect("ensure_group_chat_binding", { roomId })
        await tauri.getGroupChatSendReceipt(roomId, clientMessageId)
        inspect("group_chat_send_receipt", { roomId, clientMessageId })
        await tauri.acpPrompt(
          "acp-group",
          blocks,
          2,
          3,
          clientMessageId,
          null,
          false,
          {
            groupChatContext,
          }
        )
        expect(invoke.mock.lastCall?.[1]).toMatchObject({
          groupChatContext,
          trackTodoGoal: false,
        })
      }
    } finally {
      vi.unstubAllGlobals()
    }
  }
)

it.each(["desktop", "web"] as const)(
  "preserves a definitive pre-enqueue group failure over %s",
  async (mode) => {
    const error = {
      code: "group_chat_not_sent",
      message: "Group chat receipt ledger unavailable",
    }
    if (mode === "desktop") {
      invoke.mockRejectedValueOnce(error)
      transport.mockReturnValueOnce(new TauriTransport())
    } else {
      vi.stubGlobal(
        "fetch",
        vi.fn(async () => Response.json(error, { status: 409 }))
      )
      transport.mockReturnValueOnce(new WebTransport("https://codeg.example"))
    }
    try {
      await expect(
        acpPrompt(
          "acp-group",
          [{ type: "text", text: "Review" }],
          2,
          3,
          "group-id",
          null,
          false,
          { groupChatContext: { roomId: "room-4a", taskContent: "Review" } }
        )
      ).rejects.toEqual(error)
    } finally {
      vi.unstubAllGlobals()
    }
  }
)
