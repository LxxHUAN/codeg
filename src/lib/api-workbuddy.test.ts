import { afterEach, expect, it, vi } from "vitest"
import { acpSetWorkBuddyNoAutoLaunch, workbuddyLaunchDesktop } from "./api"
import { TauriTransport } from "./transport/tauri-transport"
import { WebTransport } from "./transport/web-transport"

const { invoke, transport, desktop, remote } = vi.hoisted(() => ({
  invoke: vi.fn(),
  transport: vi.fn(),
  desktop: vi.fn(),
  remote: vi.fn(),
}))
vi.mock("./transport", () => ({
  getTransport: transport,
  isDesktop: desktop,
  isRemoteDesktopMode: remote,
}))
vi.mock("@tauri-apps/api/core", () => ({ invoke }))

afterEach(() => vi.unstubAllGlobals())

it("uses flat Desktop arguments and the wrapped Web request", async () => {
  const result = { enabled: true, staleConnectionCount: 2 }
  invoke.mockResolvedValueOnce(result)
  desktop.mockReturnValue(true)
  remote.mockReturnValue(false)
  transport.mockReturnValue(new TauriTransport())
  await expect(acpSetWorkBuddyNoAutoLaunch(true)).resolves.toEqual(result)
  expect(invoke).toHaveBeenLastCalledWith("acp_set_workbuddy_no_auto_launch", {
    enabled: true,
  })

  const fetch = vi.fn().mockResolvedValue(Response.json(result))
  vi.stubGlobal("fetch", fetch)
  transport.mockReturnValue(new WebTransport("https://codeg.example"))
  desktop.mockReturnValue(false)
  await expect(acpSetWorkBuddyNoAutoLaunch(true)).resolves.toEqual(result)
  expect(fetch).toHaveBeenCalledWith(
    "https://codeg.example/api/acp_set_workbuddy_no_auto_launch",
    expect.objectContaining({
      method: "POST",
      body: JSON.stringify({ request: { enabled: true } }),
    })
  )
})

it("uses Desktop IPC only for the manual desktop launch", async () => {
  transport.mockReturnValue(new TauriTransport())
  desktop.mockReturnValue(true)
  remote.mockReturnValue(false)
  invoke.mockResolvedValueOnce(null)
  await workbuddyLaunchDesktop()
  expect(invoke).toHaveBeenLastCalledWith("workbuddy_launch_desktop", {})
  invoke.mockClear()

  remote.mockReturnValue(true)
  await expect(workbuddyLaunchDesktop()).rejects.toThrow()
  desktop.mockReturnValue(false)
  remote.mockReturnValue(false)
  await expect(workbuddyLaunchDesktop()).rejects.toThrow()
  expect(invoke).not.toHaveBeenCalled()
})
