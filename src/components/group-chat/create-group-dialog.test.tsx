import {
  fireEvent,
  act,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"
import messages from "@/i18n/messages/zh-CN.json"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType, WorkBuddyExpertTeamTemplate } from "@/lib/types"
import { CreateGroupDialog } from "./create-group-dialog"

const mock = vi.hoisted(() => ({
  create: vi.fn(),
  teams: vi.fn(),
  browseNative: vi.fn(),
  desktop: false,
  remote: null as string | null,
  agentTypes: [] as AgentType[],
  agentMode: [] as AgentType[],
  delegation: vi.fn(),
}))

vi.mock("@/lib/api", () => ({
  groupChatCreateRoom: mock.create,
  groupChatListWorkbuddyTeams: mock.teams,
  getDelegationSettings: mock.delegation,
}))
vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: () => [
    {
      id: 7,
      name: "研发",
      path: String.raw`D:\projects\team`,
      kind: "regular",
    },
    { id: 8, name: "研发", path: "D:/other/team", kind: "regular" },
    { id: 9, name: "临时对话", path: "D:/scratch", kind: "chat" },
    { id: 10, name: "个人", path: "D:/personal", kind: "personal" },
    { id: 11, name: "旧分类", path: "D:/other", kind: "project" },
  ],
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({
    agents: mock.agentTypes.map((agent_type) => ({
      agent_type,
      enabled: true,
      available: true,
      host_tools_agent_mode: mock.agentMode.includes(agent_type),
    })),
  }),
}))
vi.mock("@/lib/platform", () => ({
  isDesktop: () => mock.desktop,
  openFileDialog: mock.browseNative,
}))
vi.mock("@/lib/transport", () => ({
  getActiveRemoteConnectionId: () => mock.remote,
}))
vi.mock("@/components/shared/directory-browser-dialog", () => ({
  DirectoryBrowserDialog: ({
    open,
    onSelect,
    onOpenChange,
  }: {
    open: boolean
    onSelect: (path: string) => void
    onOpenChange: (open: boolean) => void
  }) =>
    open && (
      <button
        type="button"
        onClick={() => {
          onSelect("/server/wiki")
          onOpenChange(false)
        }}
      >
        Choose server directory
      </button>
    ),
}))

const host = {
  id: "host",
  name: "领队",
  role: "协调",
  strengths: ["统筹"],
  agentType: "workbuddy",
  color: "neutral",
  short: "领",
  promptMd: "统筹所有专家的角色卡",
}
const template: WorkBuddyExpertTeamTemplate = {
  id: "test-team",
  name: "工程专家团",
  description: "",
  source: "test",
  lead: host,
  members: [
    {
      ...host,
      id: "tester",
      name: "质检专家",
      role: "测试",
      strengths: ["回归测试"],
      promptMd: "按角色卡核对测试覆盖",
    },
  ],
}

function mount() {
  render(
    <NextIntlClientProvider locale="zh-CN" messages={messages}>
      <CreateGroupDialog onClose={vi.fn()} onCreated={vi.fn()} />
    </NextIntlClientProvider>
  )
}

function change(label: string, value: string) {
  fireEvent.change(screen.getByLabelText(label), { target: { value } })
}

function member(name: string) {
  const summary = screen.getByText(name, { selector: "summary *" })
  const details = summary.closest("details")!
  if (!details.open) fireEvent.click(summary.closest("summary")!)
  return within(details)
}

beforeEach(() => {
  vi.clearAllMocks()
  mock.desktop = false
  mock.remote = null
  mock.agentTypes = []
  mock.agentMode = []
  mock.delegation.mockResolvedValue({ enabled: true })
  mock.teams.mockResolvedValue([template])
  mock.create.mockResolvedValue({ id: "new" })
  mock.browseNative.mockResolvedValue(String.raw`C:\my-wikis`)
})

describe("group chat creation", () => {
  it("reports host tool mode only for the selected lead and explains alternatives", () => {
    mock.agentTypes = ["codex", "claude_code"]
    mock.agentMode = ["codex"]
    mount()
    expect(screen.getByText(/自行处理文件和命令/)).toHaveTextContent(
      "可让主理人在同一会话内组织专家分工"
    )
    change("主理人", "claude_code")
    expect(screen.queryByText(/自行处理文件和命令/)).not.toBeInTheDocument()
  })

  it("explains the alternative when agent delegation is turned off", async () => {
    mock.delegation.mockResolvedValue({ enabled: false })
    mount()
    expect(await screen.findByText(/委派开关已关闭/)).toHaveTextContent(
      "将子任务分到其他会话协作"
    )
  })
  it.each(["pi", "cline", "open_claw"] as const)(
    "disables subprocess delegation for a single %s and saves in-session settings",
    async (agentType) => {
      mock.agentTypes = ["claude_code", "codex", agentType]
      mount()
      change("房间名称", "专家团")
      const pick = (agent: AgentType) =>
        fireEvent.click(
          screen.getByRole("checkbox", { name: getAgentLabel(agent) })
        )
      pick("codex")
      change("执行策略", "sub_acp")
      pick(agentType)
      pick("claude_code")
      expect(screen.getByRole("option", { name: "sub_acp" })).toBeDisabled()
      expect(screen.getByLabelText("执行策略")).toHaveValue("in_session")
      expect(screen.getByText(/不支持子 Agent 委派/)).toBeVisible()
      await waitFor(() =>
        expect(screen.getByRole("button", { name: "创建" })).toBeEnabled()
      )
      fireEvent.click(screen.getByRole("button", { name: "创建" }))
      await waitFor(() =>
        expect(mock.create).toHaveBeenCalledWith(
          expect.objectContaining({
            lead: expect.objectContaining({ agentType }),
            singleExecPolicy: "in_session",
          })
        )
      )
    }
  )

  it("previews Team_wiki under the selected project and uses project-based creation", async () => {
    mount()
    change("房间名称", "研发 / 复核")
    change("项目文件夹", "7")
    expect(
      screen.getByText("D:\\projects\\team\\Team_wiki\\研发-复核-短ID\\")
    ).toBeVisible()
    expect(
      screen.queryByRole("button", { name: "选择文件夹" })
    ).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "创建" }))
    await waitFor(() =>
      expect(mock.create).toHaveBeenCalledWith(
        expect.objectContaining({
          folderId: 7,
          workspacePath: String.raw`D:\projects\team`,
          customWikiDir: null,
          collabRules: null,
        })
      )
    )
  })

  it("lists only registered regular projects and includes paths for duplicate names", async () => {
    await act(async () => {
      mount()
    })
    const projectOptions = within(
      screen.getByRole("combobox", { name: "项目文件夹" })
    ).getAllByRole("option")
    expect(projectOptions.map((option) => option.textContent)).toEqual([
      "暂无",
      "研发 — D:\\projects\\team",
      "研发 — D:/other/team",
    ])
  })

  it("creates a room from a browsed server project path without registering it from the UI", async () => {
    mount()
    change("房间名称", "Release")
    fireEvent.click(screen.getByRole("button", { name: "浏览项目文件夹" }))
    fireEvent.click(
      screen.getByRole("button", { name: "Choose server directory" })
    )
    expect(mock.browseNative).not.toHaveBeenCalled()
    expect(mock.create).not.toHaveBeenCalled()
    expect(screen.getByLabelText("项目文件夹路径")).toHaveValue("/server/wiki")
    expect(
      screen.getByText("/server/wiki/Team_wiki/Release-短ID/")
    ).toBeVisible()
    fireEvent.click(screen.getByRole("button", { name: "创建" }))
    await waitFor(() =>
      expect(mock.create).toHaveBeenCalledWith(
        expect.objectContaining({
          workspacePath: "/server/wiki",
          customWikiDir: null,
        })
      )
    )
    expect(mock.create.mock.lastCall?.[0]).not.toHaveProperty("folderId")
  })

  it.each([
    [false, null, "/server/wiki", "/server/wiki/Release-短ID/"],
    [true, "remote", "/server/wiki", "/server/wiki/Release-短ID/"],
    [true, null, String.raw`C:\my-wikis`, "C:\\my-wikis\\Release-短ID\\"],
  ] as const)(
    "chooses the filesystem owner before submitting a custom Wiki path (%s, %s)",
    async (desktop, remote, path, preview) => {
      mock.desktop = desktop
      mock.remote = remote
      mount()
      change("房间名称", "Release")
      change("协作 Wiki 路径", "/manual")
      expect(screen.getByText("/manual/Release-短ID/")).toBeVisible()
      fireEvent.click(screen.getByRole("button", { name: "选择文件夹" }))
      if (desktop && !remote) {
        expect(mock.browseNative).toHaveBeenCalledWith({
          directory: true,
          multiple: false,
        })
      } else {
        fireEvent.click(
          screen.getByRole("button", { name: "Choose server directory" })
        )
        expect(mock.browseNative).not.toHaveBeenCalled()
      }
      await waitFor(() =>
        expect(screen.getByLabelText("协作 Wiki 路径")).toHaveValue(path)
      )
      expect(screen.getByText(preview)).toBeVisible()
      fireEvent.click(screen.getByRole("button", { name: "创建" }))
      await waitFor(() =>
        expect(mock.create).toHaveBeenCalledWith(
          expect.objectContaining({
            folderId: null,
            workspacePath: null,
            customWikiDir: path,
          })
        )
      )
    }
  )

  it("keeps edits across changes of host and membership and saves custom rules", async () => {
    mount()
    const codex = getAgentLabel("codex")
    const claude = getAgentLabel("claude_code")
    change("房间名称", "Release")
    expect(member(codex).getByLabelText("专长")).toHaveValue(
      "任务拆解、分工统筹、证据验收"
    )
    fireEvent.change(member(codex).getByLabelText("人设"), {
      target: { value: "主看证据" },
    })
    fireEvent.change(member(claude).getByLabelText("专长"), {
      target: { value: "语义，回归, 验收" },
    })
    change("主理人", "claude_code")
    expect(member(codex).getByLabelText("人设")).toHaveValue("主看证据")
    fireEvent.click(screen.getByRole("checkbox", { name: claude }))
    fireEvent.click(screen.getByRole("checkbox", { name: claude }))
    expect(member(claude).getByLabelText("专长")).toHaveValue(
      "语义，回归, 验收"
    )
    fireEvent.click(screen.getByText("协作规范", { selector: "summary span" }))
    expect(
      screen.getByLabelText<HTMLTextAreaElement>("协作规范").value
    ).not.toContain("默认盲评隔离")
    change("协作规范", "先检查验收材料。")
    fireEvent.click(screen.getByRole("button", { name: "创建" }))
    await waitFor(() =>
      expect(mock.create).toHaveBeenCalledWith(
        expect.objectContaining({
          lead: expect.objectContaining({
            agentType: "claude_code",
            strengths: ["语义", "回归", "验收"],
          }),
          members: [
            expect.objectContaining({
              agentType: "codex",
              persona: "主看证据",
            }),
          ],
          collabRules: "先检查验收材料。",
        })
      )
    )
  })

  it("keeps WorkBuddy strengths and role cards when editing or restoring expert profiles", async () => {
    mount()
    change("房间名称", "专家复核")
    fireEvent.click(
      screen.getByRole("checkbox", { name: getAgentLabel("claude_code") })
    )
    await screen.findByRole("option", { name: template.name })
    const expert = member("质检专家")
    expect(expert.getByLabelText("专长")).toHaveValue("回归测试")
    fireEvent.change(expert.getByLabelText("专长"), {
      target: { value: "临时值" },
    })
    fireEvent.click(expert.getByRole("button", { name: "恢复默认" }))
    expect(expert.getByLabelText("专长")).toHaveValue("回归测试")
    fireEvent.change(expert.getByLabelText("人设"), {
      target: { value: "优先查缺陷" },
    })
    fireEvent.click(screen.getByRole("button", { name: "创建" }))
    await waitFor(() =>
      expect(mock.create).toHaveBeenCalledWith(
        expect.objectContaining({
          mode: "team",
          lead: expect.objectContaining({
            strengths: ["统筹"],
            promptMd: host.promptMd,
          }),
          members: [
            expect.objectContaining({
              strengths: ["回归测试"],
              promptMd: template.members[0].promptMd,
              persona: "优先查缺陷",
            }),
          ],
        })
      )
    )
  })
})
