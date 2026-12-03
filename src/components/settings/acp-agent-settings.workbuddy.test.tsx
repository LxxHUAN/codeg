import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import { beforeEach, expect, it, vi } from "vitest"

import en from "@/i18n/messages/en.json"
import {
  acpDetectAgentLocalVersion,
  acpGetAgentStatus,
  acpListAgents,
  acpPreflight,
  acpSetWorkBuddyNoAutoLaunch,
  acpUpdateAgentEnv,
  listModelProviders,
  workbuddyLaunchDesktop,
} from "@/lib/api"
import { subscribe } from "@/lib/platform"
import type { AcpAgentInfo } from "@/lib/types"
import { AcpAgentSettings } from "./acp-agent-settings"

const { desktop, remote } = vi.hoisted(() => ({
  desktop: vi.fn(),
  remote: vi.fn(),
}))
vi.mock("@/lib/api", async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>()
  return Object.fromEntries(
    Object.entries(actual).map(([name, value]) => [
      name,
      typeof value === "function" ? vi.fn(() => new Promise(() => {})) : value,
    ])
  )
})
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  isDesktop: desktop,
  isRemoteDesktopMode: remote,
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(async () => () => {}),
}))
vi.mock("next/navigation", () => {
  const params = new URLSearchParams()
  return { useSearchParams: () => params }
})

const workbuddy: AcpAgentInfo = {
  agent_type: "workbuddy",
  skills_capable: true,
  registry_id: "codeg-workbuddy",
  registry_version: null,
  supports_custom_version: false,
  name: "WorkBuddy",
  description: "",
  available: true,
  distribution_type: "system",
  is_acp_adapter: false,
  supports_self_update: false,
  custom_source: null,
  enabled: true,
  sort_order: 0,
  installed_version: "5.11.3",
  host_tools_agent_mode: false,
  workbuddy_no_auto_launch: true,
  env: { WORKBUDDY_HOME: "custom", CODEG_WORKBUDDY_NO_AUTO_LAUNCH: "1" },
  config_json: null,
  config_file_path: null,
  codex_auth_json: null,
  cline_secrets_json: null,
  codex_config_toml: null,
  codex_model_catalog: null,
  codex_sandbox_settings: null,
  grok_config_toml: null,
  grok_settings: null,
  hermes_config_yaml: null,
  cursor_cli_config_json: null,
  cursor_settings: null,
  model_provider_id: null,
  icon_url: null,
}

beforeEach(() => {
  vi.clearAllMocks()
  desktop.mockReturnValue(false)
  remote.mockReturnValue(false)
  vi.mocked(acpListAgents).mockReset().mockResolvedValue([workbuddy])
  vi.mocked(listModelProviders).mockResolvedValue([])
  vi.mocked(acpDetectAgentLocalVersion).mockResolvedValue(null)
  vi.mocked(acpGetAgentStatus).mockRejectedValue(new Error("unavailable"))
  vi.mocked(acpPreflight).mockResolvedValue({
    agent_type: "workbuddy",
    agent_name: "WorkBuddy",
    passed: true,
    checks: [],
    adapter: null,
  })
})

function renderSettings() {
  return render(
    <NextIntlClientProvider locale="en" messages={en}>
      <AcpAgentSettings />
    </NextIntlClientProvider>
  )
}

const toggleName = "Prevent WorkBuddy desktop from starting automatically"
const envEditor = () =>
  screen.getByPlaceholderText(/^KEY1=VALUE1\s+KEY2=VALUE2$/)
const workbuddyWithAutoLaunch: AcpAgentInfo = {
  ...workbuddy,
  workbuddy_no_auto_launch: false,
  env: { ...workbuddy.env, CODEG_WORKBUDDY_NO_AUTO_LAUNCH: "0" },
}

function notifyWorkBuddyUpdated() {
  const listener = vi
    .mocked(subscribe)
    .mock.calls.find(([name]) => name === "app://acp-agents-updated")?.[1]
  expect(listener).toBeTypeOf("function")
  act(() => listener?.({ agent_type: "workbuddy", reason: "env_updated" }))
}

it("shows the effective toggle and saves only that key, with an idle-reconnect hint", async () => {
  const info = vi.spyOn(toast, "info")
  vi.mocked(acpSetWorkBuddyNoAutoLaunch).mockResolvedValue({
    enabled: false,
    staleConnectionCount: 2,
  })
  renderSettings()
  const toggle = await screen.findByRole("switch", { name: toggleName })
  expect(toggle).toBeChecked()
  expect(screen.getByText("Desktop-free CodeBuddy CLI")).toBeInTheDocument()
  fireEvent.change(envEditor(), {
    target: {
      value: "# draft\nWORKBUDDY_HOME=edited\nCODEG_WORKBUDDY_NO_AUTO_LAUNCH=1",
    },
  })
  vi.mocked(acpListAgents).mockResolvedValue([workbuddyWithAutoLaunch])
  await userEvent.click(toggle)
  await waitFor(() => expect(toggle).not.toBeChecked())
  expect(envEditor()).toHaveValue(
    "# draft\nWORKBUDDY_HOME=edited\nCODEG_WORKBUDDY_NO_AUTO_LAUNCH=0"
  )
  expect(acpSetWorkBuddyNoAutoLaunch).toHaveBeenCalledWith(false)
  expect(acpUpdateAgentEnv).not.toHaveBeenCalled()
  expect(info).toHaveBeenCalledWith(
    "Applies to new connections. Reconnect existing sessions when they are idle."
  )
  info.mockRestore()
})

it("ignores an agent-list response started before a local toggle save", async () => {
  vi.mocked(acpSetWorkBuddyNoAutoLaunch).mockResolvedValue({
    enabled: false,
    staleConnectionCount: 0,
  })
  renderSettings()
  const toggle = await screen.findByRole("switch", { name: toggleName })
  let resolveOld!: (agents: AcpAgentInfo[]) => void
  vi.mocked(acpListAgents).mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        resolveOld = resolve
      })
  )
  notifyWorkBuddyUpdated()
  await waitFor(() => expect(resolveOld).toBeTypeOf("function"))
  vi.mocked(acpListAgents).mockResolvedValue([workbuddyWithAutoLaunch])
  await userEvent.click(toggle)
  await waitFor(() => expect(toggle).not.toBeChecked())
  await act(async () => resolveOld([workbuddy]))
  expect(toggle).not.toBeChecked()
  expect(envEditor()).toHaveValue(
    "WORKBUDDY_HOME=custom\nCODEG_WORKBUDDY_NO_AUTO_LAUNCH=0"
  )
})

it("refreshes the toggle and rebases only its draft key after a cross-window save", async () => {
  renderSettings()
  const toggle = await screen.findByRole("switch", { name: toggleName })
  fireEvent.change(envEditor(), {
    target: {
      value: "WORKBUDDY_HOME=typing\nCODEG_WORKBUDDY_NO_AUTO_LAUNCH=1",
    },
  })
  vi.mocked(acpListAgents).mockResolvedValueOnce([workbuddyWithAutoLaunch])
  notifyWorkBuddyUpdated()
  await waitFor(() => expect(toggle).not.toBeChecked())
  expect(envEditor()).toHaveValue(
    "WORKBUDDY_HOME=typing\nCODEG_WORKBUDDY_NO_AUTO_LAUNCH=0"
  )
})

it("shows the original preflight fault when the broker handshake fails", async () => {
  vi.mocked(acpPreflight).mockResolvedValue({
    agent_type: "workbuddy",
    agent_name: "WorkBuddy",
    passed: false,
    checks: [
      {
        check_id: "workbuddy_ipc",
        label: "WorkBuddy desktop connection",
        status: "fail",
        message: "WorkBuddy broker HMAC verification failed",
        fixes: [],
      },
    ],
    adapter: null,
  })
  renderSettings()
  expect(
    await screen.findByText("WorkBuddy broker HMAC verification failed")
  ).toBeInTheDocument()
})

it.each([
  { client: "Desktop", localDesktop: true, remoteDesktop: false },
  { client: "Web", localDesktop: false, remoteDesktop: false },
  { client: "Remote Desktop", localDesktop: true, remoteDesktop: true },
])(
  "shows the correct preflight recovery on $client",
  async ({ localDesktop, remoteDesktop }) => {
    desktop.mockReturnValue(localDesktop)
    remote.mockReturnValue(remoteDesktop)
    vi.mocked(acpPreflight).mockRejectedValue({
      code: "workbuddy_desktop_required",
      message: "the raw error",
    })
    vi.mocked(workbuddyLaunchDesktop).mockResolvedValue()
    renderSettings()
    const alert = await screen.findByRole("alert")
    expect(alert).not.toHaveTextContent("the raw error")
    if (localDesktop && !remoteDesktop) {
      expect(workbuddyLaunchDesktop).not.toHaveBeenCalled()
      await userEvent.click(
        within(alert).getByRole("button", {
          name: "Start WorkBuddy desktop",
        })
      )
      expect(workbuddyLaunchDesktop).toHaveBeenCalledOnce()
    } else {
      expect(alert).toHaveTextContent("On the host running Codeg")
      expect(within(alert).queryByRole("button")).not.toBeInTheDocument()
      expect(workbuddyLaunchDesktop).not.toHaveBeenCalled()
    }
  }
)
