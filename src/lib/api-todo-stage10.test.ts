import { expect, it, vi } from "vitest"
import {
  todoAddMessage,
  todoDispatch,
  todoGetRoomPolicy,
  todoReopenGoal,
} from "./api"
import { TauriTransport } from "./transport/tauri-transport"
import { WebTransport } from "./transport/web-transport"
import type { TodoDispatchRequest } from "./types"

const { invoke, activeTransport } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue(null),
  activeTransport: vi.fn(),
}))
vi.mock("@tauri-apps/api/core", () => ({ invoke }))
vi.mock("@/lib/transport", () => ({ getTransport: activeTransport }))

it.each(["desktop", "web"] as const)(
  "uses the Stage 10 TODO contract over %s",
  async (mode) => {
    const reopen = {
      goalId: "goal",
      subgoalId: "li-subgoal",
      expectedWriteVersion: "9007199254740993",
    }
    const request: TodoDispatchRequest = {
      ...reopen,
      idempotencyKey: "one-submission",
      channel: "continue_conversation",
      target: { conversationId: 12, changeDescription: "Update the tests" },
      reopen: true,
      attachmentIds: ["attachment"],
    }
    const add = { roomId: "room", messageId: "message" }
    const fetch = vi.fn(async () => Response.json(null))
    vi.stubGlobal("fetch", fetch)
    const transport =
      mode === "desktop"
        ? new TauriTransport()
        : new WebTransport("https://codeg.example")
    activeTransport.mockReturnValue(transport)
    try {
      for (const [command, args, run] of [
        ["todo_dispatch", { request }, () => todoDispatch(request)],
        ["todo_reopen_goal", { request: reopen }, () => todoReopenGoal(reopen)],
        ["todo_add_message", { request: add }, () => todoAddMessage(add)],
        [
          "todo_get_room_policy",
          { roomId: "room" },
          () => todoGetRoomPolicy("room"),
        ],
      ] as const) {
        await run()
        if (mode === "desktop")
          expect(invoke.mock.lastCall).toEqual([command, args])
        else
          expect(fetch).toHaveBeenLastCalledWith(
            `https://codeg.example/api/${command}`,
            expect.objectContaining({
              method: "POST",
              body: JSON.stringify(args),
            })
          )
      }
    } finally {
      if (transport instanceof WebTransport) transport.destroy()
      vi.unstubAllGlobals()
    }
  }
)
