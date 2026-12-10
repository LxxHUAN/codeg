import { useEffect, useId, useState, type FormEvent } from "react"
import { useTranslations } from "next-intl"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Button } from "@/components/ui/button"
import { DelegationParallelControl } from "@/components/chat/composer/delegation-parallel-control"
import { Input } from "@/components/ui/input"
import { Textarea } from "@/components/ui/textarea"
import { DirectoryPathInput } from "@/components/shared/directory-path-input"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import {
  getDelegationSettings,
  groupChatCreateRoom,
  groupChatListWorkbuddyTeams,
} from "@/lib/api"
import {
  createDefaultMemberSpec,
  getDefaultGroupChatCollabRules,
  getDefaultMemberProfile,
  isSupportedGroupLeadAgent,
  resolveEffectiveSinglePolicy,
} from "@/lib/group-chat-prompt"
import { joinFsPath } from "@/lib/path-utils"
import type {
  AgentType,
  GroupChatFolderTarget,
  GroupChatRoom,
  GroupMemberSpec,
  SingleExecPolicy,
  WorkBuddyExpertTeamTemplate,
} from "@/lib/types"
import {
  applyMemberProfileDraft,
  GroupMemberProfileEditor,
  type MemberProfileDraft,
} from "./group-member-profile-editor"
import { ProjectFolderSelector } from "./project-folder-selector"

const defaults: AgentType[] = ["codex", "claude_code", "gemini"]
const field = "block w-full rounded-md border bg-background p-2 text-sm"
function wikiPreview(base: string, title: string, shortId: string): string {
  const words = title.split(/[^\p{Alphabetic}\p{Number}]+/u).filter(Boolean)
  const slug = [...words.join("-")].slice(0, 48).join("").replace(/-+$/, "")
  return joinFsPath(base, `${slug || "room"}-${shortId}/`)
}

export function CreateGroupDialog({
  onClose,
  onCreated,
}: {
  onClose: () => void
  onCreated: (room: GroupChatRoom) => void
}) {
  const t = useTranslations()
  const { agents } = useAcpAgents()
  const wikiPathId = useId()
  const [title, setTitle] = useState("")
  const [project, setProject] = useState<GroupChatFolderTarget>({})
  const [customWikiDir, setCustomWikiDir] = useState("")
  const workspacePath = project.path?.trim() || null
  const wikiBase = workspacePath
    ? joinFsPath(workspacePath, "Team_wiki")
    : customWikiDir.trim()
  const [rounds, setRounds] = useState("4")
  const [rulesDraft, setRulesDraft] = useState<string | null>(null)
  const [profileDrafts, setProfileDrafts] = useState<
    Record<string, MemberProfileDraft>
  >({})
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
  const mode = team ? "team" : "group"
  const lead = team
    ? selected[0]
    : (eligible.find((a) => a === preferred) ?? eligible[0])
  const [delegationEnabled, setDelegationEnabled] = useState<boolean | null>(
    null
  )
  const leadHandlesTools = agents.find(
    (agent) => agent.agent_type === lead
  )?.host_tools_agent_mode
  const [templates, setTemplates] = useState<WorkBuddyExpertTeamTemplate[]>([])
  const [templateId, setTemplateId] = useState("")
  const template = templates.find((v) => v.id === templateId) ?? templates[0]
  const [policy, setPolicy] = useState<SingleExecPolicy>("hybrid")
  const supportsDelegation = lead == null || isSupportedGroupLeadAgent(lead)
  const roomPolicy =
    !supportsDelegation && policy === "sub_acp" ? "in_session" : policy
  const maxRounds = Number(rounds)
  const validRounds =
    Number.isInteger(maxRounds) && maxRounds >= 1 && maxRounds <= 8
  const defaultRules = getDefaultGroupChatCollabRules(
    mode,
    resolveEffectiveSinglePolicy({
      singleExecPolicy: roomPolicy,
      lead: { agentType: lead ?? "codex" },
    }),
    validRounds ? maxRounds : 4
  )
  let roster: GroupMemberSpec[] = []
  if (lead && !team) {
    roster = [
      createDefaultMemberSpec(lead, true),
      ...selected
        .filter((agent) => agent !== lead)
        .map((agent) => createDefaultMemberSpec(agent, false)),
    ]
  }
  if (lead && team && template) {
    roster = [
      {
        ...template.lead,
        agentType: lead,
        persona:
          template.lead.persona?.trim() ||
          getDefaultMemberProfile(lead, true).persona,
      },
      ...template.members.map((member) => ({ ...member, agentType: lead })),
    ]
  }
  const profileKey = (memberId: string) =>
    team ? `template:${template?.id}:${memberId}` : `agent:${memberId}`
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  useEffect(() => {
    let current = true
    void getDelegationSettings()
      .then((settings) => {
        if (current) setDelegationEnabled(settings.enabled)
      })
      .catch(() => {})
    return () => {
      current = false
    }
  }, [])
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
    const roomTitle = title.trim()
    if (!roster.length || busy || !roomTitle || !validRounds) return
    const [leadSpec, ...members] = roster.map((member) =>
      applyMemberProfileDraft(member, profileDrafts[profileKey(member.id)])
    )
    const collabRules = rulesDraft?.trim()
    setBusy(true)
    setError("")
    try {
      const room = await groupChatCreateRoom({
        title: roomTitle,
        mode,
        ...(project.folderId !== undefined && { folderId: project.folderId }),
        ...(!workspacePath && { folderId: null }),
        workspacePath,
        customWikiDir: workspacePath ? null : customWikiDir.trim() || null,
        collabRules:
          collabRules && collabRules !== defaultRules ? collabRules : null,
        maxRounds,
        singleExecPolicy: roomPolicy,
        workbuddyTeamId: team ? template?.id : null,
        lead: leadSpec,
        members,
      })
      if (workspacePath && project.folderId == null && room.folderId != null)
        void useAppWorkspaceStore.getState().fetchFolders()
      onCreated(room)
    } catch (e) {
      setError(toErrorMessage(e))
      setBusy(false)
    }
  }
  return (
    <Dialog open onOpenChange={(open) => !open && !busy && onClose()}>
      <DialogContent
        aria-describedby={undefined}
        className="max-h-[85vh] overflow-auto sm:max-w-xl"
      >
        <DialogHeader>
          <DialogTitle>{t("GroupChat.newRoom")}</DialogTitle>
        </DialogHeader>
        <form onSubmit={create} className="space-y-4 text-sm">
          <label className="block">
            {t("GroupChat.roomTitle")}
            <Input
              autoFocus
              required
              name="title"
              value={title}
              onChange={(e) => setTitle(e.target.value)}
            />
          </label>
          <ProjectFolderSelector
            value={project}
            onChange={setProject}
            disabled={busy}
            allowNoProject
          />
          <div className="space-y-1">
            {workspacePath ? (
              <p className="text-xs text-muted-foreground">
                {t("GroupChat.wikiProjectHint")}
              </p>
            ) : (
              <>
                <label htmlFor={wikiPathId}>{t("GroupChat.wikiPath")}</label>
                <DirectoryPathInput
                  id={wikiPathId}
                  value={customWikiDir}
                  onValueChange={setCustomWikiDir}
                  placeholder={t("DirectoryBrowser.pathPlaceholder")}
                  browseLabel={t("GroupChat.chooseFolder")}
                  showBrowseLabel
                  disabled={busy}
                />
              </>
            )}
            {wikiBase ? (
              <div className="rounded-md border bg-muted/30 p-2 text-xs">
                <span className="block text-muted-foreground">
                  {t("GroupChat.wikiPathPreview")}
                </span>
                <code className="break-all">
                  {wikiPreview(wikiBase, title, t("GroupChat.shortRoomId"))}
                </code>
              </div>
            ) : (
              <p className="text-xs text-muted-foreground">
                {t("GroupChat.wikiLegacyHint")}
              </p>
            )}
          </div>
          <label className="block w-32">
            {t("GroupChat.maxRounds")}
            <Input
              name="rounds"
              type="number"
              min={1}
              max={8}
              required
              value={rounds}
              onChange={(e) => setRounds(e.target.value)}
            />
          </label>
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
                      value={roomPolicy}
                      onChange={(e) =>
                        setPolicy(e.target.value as SingleExecPolicy)
                      }
                    >
                      {["hybrid", "sub_acp", "in_session"].map((v) => (
                        <option
                          key={v}
                          disabled={v === "sub_acp" && !supportsDelegation}
                        >
                          {v}
                        </option>
                      ))}
                    </select>
                  </label>
                  {lead === "codex" && policy === "hybrid" && (
                    <p>
                      Codex 自动采用同会话 SOP（in_session），避免并发写锁。
                    </p>
                  )}
                  {!supportsDelegation && <p>{t("GroupChat.inSessionOnly")}</p>}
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
          {lead && (leadHandlesTools || delegationEnabled === false) && (
            <p className="rounded-md border bg-muted/30 p-2 text-sm">
              {t(
                leadHandlesTools
                  ? "GroupChat.hostToolsDelegationUnavailable"
                  : "GroupChat.delegationDisabled"
              )}{" "}
              {t("GroupChat.delegationAlternative")}
            </p>
          )}
          {roster.length > 0 && (
            <section
              className="space-y-2"
              aria-label={t("GroupChat.memberProfiles")}
            >
              {roster.map((member, index) => {
                const key = profileKey(member.id)
                return (
                  <GroupMemberProfileEditor
                    key={key}
                    member={member}
                    isLead={index === 0}
                    draft={profileDrafts[key]}
                    disabled={busy}
                    onChange={(patch) =>
                      setProfileDrafts((current) => ({
                        ...current,
                        [key]: { ...current[key], ...patch },
                      }))
                    }
                    onReset={() =>
                      setProfileDrafts((current) => ({ ...current, [key]: {} }))
                    }
                  />
                )
              })}
            </section>
          )}
          <details className="rounded-md border">
            <summary className="cursor-pointer p-2 font-medium">
              <span>{t("GroupChat.rules")}</span>
              <span className="block truncate ps-4 text-xs font-normal text-muted-foreground">
                {(rulesDraft?.trim() || defaultRules)
                  .split("\n", 1)[0]
                  .replace(/^-\s+/, "")}
              </span>
            </summary>
            <div className="space-y-2 border-t p-2">
              <Textarea
                aria-label={t("GroupChat.rules")}
                rows={8}
                className="field-sizing-fixed"
                value={rulesDraft ?? defaultRules}
                onChange={(e) => setRulesDraft(e.target.value)}
                disabled={busy}
              />
              <Button
                type="button"
                variant="ghost"
                size="xs"
                disabled={busy}
                onClick={() => setRulesDraft(null)}
              >
                {t("GroupChat.restoreDefaults")}
              </Button>
            </div>
          </details>
          <DelegationParallelControl
            showLabel
            singleOutput={
              team &&
              lead != null &&
              resolveEffectiveSinglePolicy({
                lead: { agentType: lead },
                singleExecPolicy: roomPolicy,
              }) === "in_session"
            }
          />
          {error && <p role="alert">{error}</p>}
          <Button
            type="submit"
            disabled={busy || !roster.length || !validRounds}
          >
            {t("Folder.common.create")}
          </Button>
        </form>
      </DialogContent>
    </Dialog>
  )
}
