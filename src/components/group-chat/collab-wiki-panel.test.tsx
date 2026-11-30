import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useState } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"
import messages from "@/i18n/messages/zh-CN.json"
import type {
  GroupChatRoom,
  GroupMemberSpec,
  UpdateGroupChatRoomRequest,
} from "@/lib/types"
import { CollabWikiPanel } from "./collab-wiki-panel"

const mock = vi.hoisted(() => ({
  list: vi.fn(),
  read: vi.fn(),
  teams: vi.fn(),
  update: vi.fn(),
}))

vi.mock("@/lib/api", () => ({
  groupChatListWiki: mock.list,
  groupChatReadWikiFile: mock.read,
  groupChatListWorkbuddyTeams: mock.teams,
}))

const lead: GroupMemberSpec = {
  id: "host",
  name: "协调员",
  role: "主理人",
  agentType: "codex",
  strengths: ["统筹"],
  persona: "先确认任务",
  color: "neutral",
  short: "协",
}
const expert: GroupMemberSpec = {
  ...lead,
  id: "expert",
  name: "质检专家",
  role: "质检",
  strengths: ["回归测试"],
  promptMd: "按角色卡查验流程",
}
const room: GroupChatRoom = {
  id: "qa-room",
  title: "复核",
  mode: "team",
  conversationId: 17,
  lead,
  members: [expert],
  collabDir: "/project/Team_wiki/qa",
  maxRounds: 4,
  singleExecPolicy: "hybrid",
  workbuddyTeamId: "team-template",
  createdAt: "",
  updatedAt: "",
}

function mount(initialTab: string, initialRoom = room) {
  const onRoomUpdated = vi.fn()
  function View() {
    const [tab, setTab] = useState(initialTab)
    const [value, setValue] = useState(initialRoom)
    return (
      <CollabWikiPanel
        room={value}
        savingRoom={false}
        onSaveRoom={async (request) => {
          const updated = {
            ...value,
            ...(await mock.update(value.id, request)),
          }
          onRoomUpdated(updated)
          setValue(updated)
          return true
        }}
        onClose={vi.fn()}
        revision={0}
        selected={null}
        onSelect={vi.fn()}
        tab={tab}
        onTab={setTab}
      />
    )
  }
  render(
    <NextIntlClientProvider locale="zh-CN" messages={messages}>
      <View />
    </NextIntlClientProvider>
  )
  return onRoomUpdated
}

function member(name: string) {
  const summary = screen.getByText(name, { selector: "summary *" })
  const details = summary.closest("details")!
  if (!details.open) fireEvent.click(summary.closest("summary")!)
  return within(details)
}

beforeEach(() => {
  vi.clearAllMocks()
  mock.list.mockResolvedValue([])
  mock.teams.mockResolvedValue([
    {
      id: room.workbuddyTeamId,
      lead: { ...lead, strengths: ["模板统筹，复核"] },
      members: [expert],
    },
  ])
  mock.update.mockImplementation(
    async (_id: string, patch: UpdateGroupChatRoomRequest) => ({
      ...patch,
      ...(patch.collabRules === "" ? { collabRules: null } : {}),
    })
  )
})

describe("group chat Wiki settings", () => {
  it("saves the host and expert profiles without changing the bound host or role card", async () => {
    const onRoomUpdated = mount("members")
    const host = member(lead.name)
    const memberEditor = member(expert.name)
    expect(host.getByText("主理人（主持人）")).toBeInTheDocument()
    expect(host.getByText(/codex/)).toBeVisible()
    expect(host.queryByRole("combobox")).not.toBeInTheDocument()
    fireEvent.change(host.getByLabelText("人设"), {
      target: { value: "先核对证据" },
    })
    fireEvent.change(memberEditor.getByLabelText("专长"), {
      target: { value: "分析、验收" },
    })
    fireEvent.change(memberEditor.getByLabelText("人设"), {
      target: { value: "实事求是" },
    })
    fireEvent.click(screen.getByRole("button", { name: "保存配置" }))
    const updated = {
      lead: { ...lead, persona: "先核对证据" },
      members: [
        { ...expert, strengths: ["分析", "验收"], persona: "实事求是" },
      ],
    }
    await waitFor(() =>
      expect(mock.update).toHaveBeenCalledWith(room.id, updated)
    )
    expect(onRoomUpdated).toHaveBeenCalledWith(expect.objectContaining(updated))
    expect(screen.getByRole("status")).toHaveTextContent("成员配置已保存")
    fireEvent.click(host.getByRole("button", { name: "恢复默认" }))
    await waitFor(() =>
      expect(host.getByLabelText("专长")).toHaveValue("模板统筹，复核")
    )
    fireEvent.click(screen.getByRole("button", { name: "保存配置" }))
    await waitFor(() =>
      expect(mock.update).toHaveBeenLastCalledWith(
        room.id,
        expect.objectContaining({
          lead: expect.objectContaining({ strengths: ["模板统筹，复核"] }),
        })
      )
    )
  })

  it("preserves edited profile fields when a template could not be restored", async () => {
    mock.teams.mockRejectedValueOnce(new Error("模板读取失败"))
    mount("members")
    const host = member(lead.name)
    fireEvent.change(host.getByLabelText("人设"), {
      target: { value: "保存前的草稿" },
    })
    fireEvent.click(host.getByRole("button", { name: "恢复默认" }))
    expect(await screen.findByRole("alert")).toHaveTextContent("模板读取失败")
    expect(host.getByLabelText("人设")).toHaveValue("保存前的草稿")
    expect(screen.getByRole("button", { name: "保存配置" })).toBeEnabled()
  })

  it("saves trimmed custom rules and the budget, then immediately restores server defaults", async () => {
    const onRoomUpdated = mount("rules")
    const rules = screen.getByRole<HTMLTextAreaElement>("textbox", {
      name: "协作规范",
    })
    expect(rules.value).toContain("在主会话内分阶段")
    expect(rules.value).toContain("软预算上限为 4 轮")
    const maxRounds = screen.getByRole("spinbutton", { name: "最多轮次" })
    expect(maxRounds).toHaveAttribute("min", "1")
    expect(maxRounds).toHaveAttribute("max", "8")
    fireEvent.change(maxRounds, { target: { value: "6" } })
    expect(rules.value).toContain("软预算上限为 6 轮")
    fireEvent.change(rules, { target: { value: "  优先审查验收材料。  " } })
    fireEvent.click(screen.getByRole("button", { name: "保存规则" }))
    await waitFor(() => expect(onRoomUpdated).toHaveBeenCalledTimes(1))
    expect(mock.update).toHaveBeenLastCalledWith(room.id, {
      maxRounds: 6,
      collabRules: "优先审查验收材料。",
    })
    expect(screen.getByRole("status")).toHaveTextContent("协作规则已保存")
    fireEvent.click(screen.getByRole("button", { name: "恢复默认" }))
    await waitFor(() => expect(onRoomUpdated).toHaveBeenCalledTimes(2))
    expect(mock.update).toHaveBeenLastCalledWith(room.id, {
      collabRules: "",
    })
    expect(rules.value).toContain("软预算上限为 6 轮")
    expect(rules.value).toContain("跨轮接力")
  })

  it("omits the round count from a rules-only save", async () => {
    mount("rules")
    const maxRounds = screen.getByRole("spinbutton", { name: "最多轮次" })
    fireEvent.change(maxRounds, { target: { value: "6" } })
    fireEvent.change(maxRounds, { target: { value: "4" } })
    fireEvent.change(screen.getByRole("textbox", { name: "协作规范" }), {
      target: { value: "更新规则，不调整轮次。" },
    })
    fireEvent.click(screen.getByRole("button", { name: "保存规则" }))
    await screen.findByRole("status")
    expect(mock.update).toHaveBeenCalledWith(room.id, {
      collabRules: "更新规则，不调整轮次。",
    })
  })

  it("changes the rounds independently and keeps a failed edit available for retry", async () => {
    let fail!: (error: Error) => void
    mock.update.mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          fail = reject
        })
    )
    const onRoomUpdated = mount("rules", {
      ...room,
      collabRules: "已保存的规则",
    })
    const button = screen.getByRole("button", { name: "保存规则" })
    const maxRounds = screen.getByRole("spinbutton", { name: "最多轮次" })
    fireEvent.change(maxRounds, { target: { value: "5" } })
    fireEvent.click(button)
    fireEvent.click(button)
    expect(button).toBeDisabled()
    expect(mock.update).toHaveBeenCalledTimes(1)
    expect(mock.update).toHaveBeenCalledWith(room.id, { maxRounds: 5 })
    await act(async () => fail(new Error("保存失败")))
    expect(screen.getByRole("alert")).toHaveTextContent("保存失败")
    expect(onRoomUpdated).not.toHaveBeenCalled()
    expect(maxRounds).toHaveValue(5)
    expect(screen.getByRole("textbox", { name: "协作规范" })).toHaveValue(
      "已保存的规则"
    )
    expect(button).toBeEnabled()
  })
})
