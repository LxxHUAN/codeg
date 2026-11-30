import { expect, it, vi } from "vitest"
import {
  acpPrompt,
  groupChatCreateRoom,
  groupChatDeleteRoom,
  groupChatListRooms,
  groupChatListWiki,
  groupChatListWorkbuddyTeams,
  groupChatReadWikiFile,
  groupChatSyncTask,
  groupChatUpdateRoom,
} from "./api"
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
    conversationId: 231,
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
