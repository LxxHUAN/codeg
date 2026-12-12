import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { expect, it, vi } from "vitest"
import messages from "@/i18n/messages/en.json"
import type { GroupChatContribution } from "@/lib/group-chat-prompt"
import type { GroupChatRoom, GroupMemberSpec } from "@/lib/types"
import { RoundChainStrip } from "./round-chain-strip"

it("counts historical rounds independently of the task limit and resolves host, member and former member names", () => {
  const lead: GroupMemberSpec = {
    id: "lead",
    agentType: "codex",
    name: "Coordinator",
    role: "Lead",
    strengths: [],
    color: "neutral",
    short: "C",
  }
  const room: GroupChatRoom = {
    id: "test",
    title: "Review",
    mode: "group",
    bindingRev: "0",
    lead,
    members: [{ ...lead, id: "review", name: "Reviewer" }],
    maxRounds: 1,
    singleExecPolicy: "hybrid",
    collabDir: "/project/Team_wiki",
    createdAt: "",
    updatedAt: "",
  }
  const contribution = (roleId: string): GroupChatContribution => ({
    id: roleId,
    roleId,
    source: "in_session",
    agentType: "codex",
    status: "ok",
    taskId: null,
    task: null,
    resultText: null,
    errorCode: null,
    childConversationId: null,
    childConnectionId: null,
    durationMs: null,
    artifactPaths: [],
    outputPaths: roleId === "lead" ? ["outputs/findings.md"] : [],
  })
  const selectFile = vi.fn()
  render(
    <NextIntlClientProvider locale="en" messages={messages}>
      <RoundChainStrip
        room={room}
        rounds={[
          { round: 1, contributions: [contribution("lead")] },
          {
            round: 2,
            contributions: [contribution("review"), contribution("removed")],
          },
        ]}
        onSelectWikiFile={selectFile}
      />
    </NextIntlClientProvider>
  )
  fireEvent.click(screen.getByText(/Historical rounds 2/))
  expect(screen.getByText(/Soft limit per task 1/)).toBeVisible()
  expect(screen.getByText(/Coordinator · ok/)).toBeVisible()
  expect(screen.getByText(/Reviewer · ok/)).toBeVisible()
  expect(screen.getByText(/Former member \(removed\)/)).toBeVisible()
  fireEvent.click(screen.getByRole("button", { name: "outputs/findings.md" }))
  expect(selectFile).toHaveBeenCalledWith("outputs/findings.md")
})
