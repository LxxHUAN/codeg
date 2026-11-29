import { useEffect, useState, type FormEvent } from "react"
import { useTranslations } from "next-intl"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { getAgentLabel } from "@/lib/custom-agents"
import { groupChatCreateRoom, groupChatListWorkbuddyTeams } from "@/lib/api"
import { isSupportedGroupLeadAgent } from "@/lib/group-chat-prompt"
import type {
  AgentType,
  GroupChatRoom,
  GroupMemberSpec,
  SingleExecPolicy,
  WorkBuddyExpertTeamTemplate,
} from "@/lib/types"

const defaults: AgentType[] = ["codex", "claude_code", "gemini"]
const field = "block w-full rounded-md border bg-background p-2 text-sm"
function persona(agentType: AgentType): GroupMemberSpec {
  const name = getAgentLabel(agentType)
  return {
    id: agentType,
    name,
    agentType,
    role: name,
    strengths: [],
    color: "neutral",
    short: name.slice(0, 1),
  }
}

export function CreateGroupDialog({
  onClose,
  onCreated,
}: {
  onClose: () => void
  onCreated: (room: GroupChatRoom) => void
}) {
  const t = useTranslations()
  const folders = useAppWorkspaceStore((s) => s.allFolders)
  const { agents } = useAcpAgents()
  const choices = agents.length
    ? agents.filter((a) => a.enabled && a.available).map((a) => a.agent_type)
    : defaults
  const [picked, setPicked] = useState<AgentType[] | null>(null)
  const selected = (picked ?? choices.slice(0, 2)).filter((a) =>
    choices.includes(a)
  )
  const [preferred, setPreferred] = useState<AgentType | null>(null)
  const eligible = selected.filter(isSupportedGroupLeadAgent)
  const team = selected.length === 1
  const lead = team
    ? selected[0]
    : (eligible.find((a) => a === preferred) ?? eligible[0])
  const [templates, setTemplates] = useState<WorkBuddyExpertTeamTemplate[]>([])
  const [templateId, setTemplateId] = useState("")
  const template = templates.find((v) => v.id === templateId) ?? templates[0]
  const [policy, setPolicy] = useState<SingleExecPolicy>("hybrid")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  useEffect(() => {
    if (!team) return
    let current = true
    groupChatListWorkbuddyTeams()
      .then((v) => current && setTemplates(v))
      .catch((e) => current && setError(String(e)))
    return () => {
      current = false
    }
  }, [team])
  async function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!lead || busy || (team && !template)) return
    const data = new FormData(event.currentTarget)
    const title = String(data.get("title")).trim()
    if (!title) return
    const folder = folders.find((f) => String(f.id) === data.get("folder"))
    setBusy(true)
    setError("")
    try {
      const room = await groupChatCreateRoom({
        title,
        mode: team ? "team" : "group",
        folderId: folder?.id ?? null,
        workspacePath: folder?.path ?? null,
        maxRounds: Number(data.get("rounds")),
        singleExecPolicy: policy,
        workbuddyTeamId: team ? template.id : null,
        lead: team ? { ...template.lead, agentType: lead } : persona(lead),
        members: team
          ? template.members.map((m) => ({ ...m, agentType: lead }))
          : selected.filter((a) => a !== lead).map(persona),
      })
      onCreated(room)
    } catch (e) {
      setError(String(e))
      setBusy(false)
    }
  }
  return (
    <Dialog open onOpenChange={(open) => !open && !busy && onClose()}>
      <DialogContent
        aria-describedby={undefined}
        className="max-h-[85vh] overflow-auto"
      >
        <DialogHeader>
          <DialogTitle>{t("GroupChat.newRoom")}</DialogTitle>
        </DialogHeader>
        <form onSubmit={create} className="space-y-4 text-sm">
          <label className="block">
            {t("GroupChat.roomTitle")}
            <Input autoFocus required name="title" />
          </label>
          <div className="grid grid-cols-2 gap-3">
            <label>
              {t("GroupChat.workspace")}
              <select className={field} name="folder">
                <option value="">{t("SystemSettings.none")}</option>
                {folders
                  .filter((f) => f.kind !== "chat")
                  .map((f) => (
                    <option key={f.id} value={f.id}>
                      {f.name}
                    </option>
                  ))}
              </select>
            </label>
            <label>
              {t("GroupChat.maxRounds")}
              <Input
                name="rounds"
                type="number"
                min={1}
                max={8}
                required
                defaultValue={4}
              />
            </label>
          </div>
          <fieldset>
            <legend>{t("GroupChat.members")}</legend>
            <div className="flex flex-wrap gap-2">
              {choices.map((a) => (
                <label
                  key={a}
                  className="flex items-center gap-1 rounded-md border px-2 py-1"
                >
                  <input
                    type="checkbox"
                    checked={selected.includes(a)}
                    onChange={(e) =>
                      setPicked(
                        e.target.checked
                          ? [...selected, a]
                          : selected.filter((v) => v !== a)
                      )
                    }
                  />
                  {getAgentLabel(a)}
                </label>
              ))}
            </div>
            {!agents.length && <small>离线默认 Agent 列表</small>}
          </fieldset>
          {selected.length > 0 && (
            <div className="space-y-3 rounded-md bg-muted/50 p-3">
              <strong>
                {team
                  ? "单 Agent 专家团队模式（WorkBuddy）"
                  : "多 Agent 群聊模式"}
              </strong>
              {team ? (
                <>
                  <label className="block">
                    WorkBuddy
                    <select
                      className={field}
                      value={template?.id ?? ""}
                      onChange={(e) => setTemplateId(e.target.value)}
                    >
                      {templates.map((v) => (
                        <option key={v.id} value={v.id}>
                          {v.name}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="block">
                    {t("GroupChat.executionPolicy")}
                    <select
                      className={field}
                      value={policy}
                      onChange={(e) =>
                        setPolicy(e.target.value as SingleExecPolicy)
                      }
                    >
                      {["hybrid", "sub_acp", "in_session"].map((v) => (
                        <option key={v}>{v}</option>
                      ))}
                    </select>
                  </label>
                  {lead === "codex" && policy === "hybrid" && (
                    <p>
                      Codex 自动采用同会话 SOP（in_session），避免并发写锁。
                    </p>
                  )}
                </>
              ) : (
                <>
                  <label className="block">
                    {t("GroupChat.lead")}
                    <select
                      className={field}
                      value={lead ?? ""}
                      onChange={(e) =>
                        setPreferred(e.target.value as AgentType)
                      }
                    >
                      {eligible.map((a) => (
                        <option key={a} value={a}>
                          {getAgentLabel(a)}
                        </option>
                      ))}
                    </select>
                  </label>
                  {selected.some((a) => !isSupportedGroupLeadAgent(a)) && (
                    <p>OpenClaw、Pi、Cline 仅可作为群聊成员。</p>
                  )}
                </>
              )}
            </div>
          )}
          {error && <p role="alert">{error}</p>}
          <Button type="submit" disabled={busy || !lead || (team && !template)}>
            {t("Folder.common.create")}
          </Button>
        </form>
      </DialogContent>
    </Dialog>
  )
}
