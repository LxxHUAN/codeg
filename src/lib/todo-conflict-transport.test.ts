import { afterEach, expect, it, vi } from "vitest"
import { invoke } from "@tauri-apps/api/core"
import {
  extractAppCommandError,
  isTodoVersionConflict,
  todoUndoConflictKey,
} from "./app-error"
import { TauriTransport } from "./transport/tauri-transport"
import { WebTransport } from "./transport/web-transport"

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }))
afterEach(() => vi.unstubAllGlobals())

it("recognizes the same version conflict from real IPC and HTTP transport adapters", async () => {
  const body = { code: "todo_version_conflict", message: "Goal changed" }
  const args = {
    id: "goal",
    request: { expectedVersion: 4, subgoalsMd: "- [x] Plan" },
  }
  vi.mocked(invoke).mockRejectedValue(body)
  const fetch = vi
    .fn()
    .mockResolvedValue(new Response(JSON.stringify(body), { status: 409 }))
  vi.stubGlobal("fetch", fetch)
  const ipc = new TauriTransport()
  const http = new WebTransport("http://localhost")
  try {
    for (const transport of [ipc, http]) {
      const failure = await transport
        .call("todo_update_goal", args)
        .catch((error: unknown) => error)
      expect(isTodoVersionConflict(failure)).toBe(true)
    }
    expect(invoke).toHaveBeenCalledWith("todo_update_goal", args)
    expect(fetch).toHaveBeenCalledWith(
      "http://localhost/api/todo_update_goal",
      expect.objectContaining({ body: JSON.stringify(args) })
    )
    expect(
      isTodoVersionConflict({ code: "turn_in_progress", message: "Busy" })
    ).toBe(false)
  } finally {
    http.destroy()
  }
})

it("preserves undo conflict details from IPC and HTTP", async () => {
  const body = {
    code: "undo_conflict",
    message: "Unsafe to undo",
    data: {
      conflicts: [
        {
          goalId: "goal",
          reason: "version_mismatch",
          expectedRev: 2,
          currentRev: 3,
        },
      ],
    },
  }
  vi.mocked(invoke).mockRejectedValue(body)
  vi.stubGlobal(
    "fetch",
    vi
      .fn()
      .mockResolvedValue(new Response(JSON.stringify(body), { status: 409 }))
  )
  const http = new WebTransport("http://localhost")
  try {
    for (const transport of [new TauriTransport(), http]) {
      const failure = await transport
        .call("todo_undo_conversation_turn_event", {
          request: { eventId: "turn" },
        })
        .catch((error: unknown) => error)
      expect(todoUndoConflictKey(failure)).toBe("sessionUndoConflict")
      expect(extractAppCommandError(failure)?.data).toEqual(body.data)
    }
  } finally {
    http.destroy()
  }
})
