import { expect, it, vi } from "vitest"
import {
  groupChatCreateRoom,
  groupChatDeleteRoom,
  groupChatListRooms,
  groupChatListWiki,
  groupChatListWorkbuddyTeams,
  groupChatReadWikiFile,
  groupChatSyncTask,
  groupChatUpdateRoom,
} from "./api"
import type {
  CreateGroupChatRoomRequest,
  SyncGroupTaskRequest,
  UpdateGroupChatRoomRequest,
} from "./types"

const { call } = vi.hoisted(() => ({ call: vi.fn().mockResolvedValue(null) }))
vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call }),
}))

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
      promptMd: null,
      color: "#333333",
      short: "LE",
    },
    members: [],
    folderId: null,
    workspacePath: null,
    maxRounds: 4,
    singleExecPolicy: "in_session",
    workbuddyTeamId: "workbuddy-team",
  }
  const update: UpdateGroupChatRoomRequest = { conversationId: 231 }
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
    ["group_chat_update_room", { id, request: { conversationId: 231 } }],
    ["group_chat_delete_room", { id }],
    ["group_chat_list_workbuddy_teams", {}],
    ["group_chat_sync_task", { request: { roomId: id, userQuery: "Review" } }],
    ["group_chat_list_wiki", { roomId: id }],
    ["group_chat_read_wiki_file", { roomId: id, relativePath }],
  ])
})
