import {
  act,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import { GroupChatDelegationReconnect } from "@/components/group-chat/group-chat-delegation-reconnect"
import messages from "@/i18n/messages/en.json"
import { useDelegationFeatureDrift } from "@/hooks/use-delegation-feature-drift"
import type { DelegationSettings } from "@/lib/api"
import { DelegationParallelControl } from "./delegation-parallel-control"

const mock = vi.hoisted(() => ({
  get: vi.fn(),
  set: vi.fn(),
  connections: vi.fn(),
  find: vi.fn(),
  disconnect: vi.fn(),
  subscribe: vi.fn(),
}))
vi.mock("@/lib/api", () => ({
  getDelegationSettings: mock.get,
  setDelegationSettings: mock.set,
  acpListConnections: mock.connections,
  acpFindConnectionForConversation: mock.find,
  acpDisconnect: mock.disconnect,
}))
vi.mock("@/lib/platform", () => ({
  subscribe: mock.subscribe,
  onTransportReady: () => null,
}))
const base: DelegationSettings = {
  enabled: true,
  depth_limit: 1,
  completed_cache_max_mb: 512,
  parallelModeEnabled: false,
  parallelPolicy: { mode: "auto", maxParallel: 2, allowSameAgent: false },
  desiredFeaturesRev: "1",
}
beforeEach(() => {
  mock.get.mockReset().mockResolvedValue(base)
  mock.set
    .mockReset()
    .mockImplementation(async (patch: Partial<DelegationSettings>) => ({
      ...base,
      ...patch,
    }))
  mock.subscribe.mockReset().mockResolvedValue(() => {})
  mock.find.mockReset().mockResolvedValue(null)
  mock.disconnect.mockReset().mockResolvedValue(true)
  mock.connections
    .mockReset()
    .mockResolvedValue([
      { id: "parent", connection_features_rev: "1", delegation_enabled: true },
    ])
})

it("opens on demand, saves only the selected settings and offers the existing workspace flow", async () => {
  const workspace = vi.fn()
  render(
    <NextIntlClientProvider locale="en" messages={messages}>
      <DelegationParallelControl onChooseWorkspace={workspace} />
    </NextIntlClientProvider>
  )
  expect(mock.get).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole("button", { name: "Parallel delegation" }))
  expect(
    await screen.findByLabelText("Restore conservative serial mode")
  ).toBeChecked()
  expect(screen.getByLabelText("Concurrent tasks")).toHaveValue("2")
  fireEvent.click(screen.getByLabelText("Restore conservative serial mode"))
  await screen.findByText("Independent tasks can produce output concurrently.")
  expect(mock.set).toHaveBeenLastCalledWith({ parallelModeEnabled: true })
  fireEvent.change(screen.getByLabelText("Mode"), {
    target: { value: "serial" },
  })
  await screen.findByText("Tasks run serially with one output at a time.")
  expect(mock.set).toHaveBeenLastCalledWith({
    parallelPolicy: { mode: "serial", maxParallel: 2, allowSameAgent: false },
  })
  fireEvent.click(screen.getByRole("button", { name: "Choose workspace" }))
  expect(workspace).toHaveBeenCalledOnce()
})

it("compares the actual connection with the saved revision and hides disabled or unrelated drift", async () => {
  const { result, rerender } = renderHook(
    ({ id }) => useDelegationFeatureDrift(id),
    { initialProps: { id: "parent" } }
  )
  await waitFor(() => expect(mock.connections).toHaveBeenCalled())
  expect(result.current).toBeNull()
  const changed = mock.subscribe.mock.calls[0][1]
  act(() => changed({ ...base, desiredFeaturesRev: "2" }))
  await waitFor(() => expect(result.current).toBe("2"))
  mock.connections.mockResolvedValue([
    {
      id: "parent",
      connection_features_rev: "1",
      delegation_tools_supported: false,
      delegation_enabled: false,
    },
  ])
  act(() => changed({ ...base, desiredFeaturesRev: "2" }))
  await waitFor(() => expect(result.current).toBeNull())
  act(() => changed({ ...base, enabled: false, desiredFeaturesRev: "2" }))
  await waitFor(() => expect(result.current).toBeNull())
  rerender({ id: "other" })
  expect(result.current).toBeNull()
})

it("releases only the room's idle lead connection so the next turn uses the new tools", async () => {
  mock.get.mockResolvedValue({ ...base, desiredFeaturesRev: "2" })
  mock.find.mockResolvedValue({ connection_id: "parent" })
  const view = (busy: boolean) => (
    <NextIntlClientProvider locale="en" messages={messages}>
      <GroupChatDelegationReconnect
        conversationId={42}
        agentType="codex"
        busy={busy}
      />
    </NextIntlClientProvider>
  )
  const { rerender } = render(view(true))
  const action = await screen.findByRole("button", {
    name: "Reconnect on the next turn",
  })
  expect(action).toBeDisabled()
  rerender(view(false))
  fireEvent.click(action)
  await waitFor(() =>
    expect(mock.disconnect).toHaveBeenCalledWith("parent", true)
  )
  expect(mock.find).toHaveBeenLastCalledWith(42, undefined, "codex")
  await waitFor(() => expect(action).not.toBeInTheDocument())
})
