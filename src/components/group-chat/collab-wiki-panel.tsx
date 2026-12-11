import {
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react"
import { useTranslations } from "next-intl"
import { RefreshCw, X } from "lucide-react"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Switch } from "@/components/ui/switch"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { Textarea } from "@/components/ui/textarea"
import {
  groupChatListWiki,
  groupChatListWorkbuddyTeams,
  groupChatReadWikiFile,
} from "@/lib/api"
import {
  getDefaultGroupChatCollabRules,
  getDefaultMemberProfile,
  resolveEffectiveSinglePolicy,
} from "@/lib/group-chat-prompt"
import {
  getActiveRemoteConnectionId,
  onActiveTransportChange,
} from "@/lib/transport"
import type {
  CollabWikiEntry,
  CollabWikiFilePreview,
  GroupChatRoom,
  GroupMemberSpec,
  UpdateGroupChatRoomRequest,
} from "@/lib/types"
import {
  applyMemberProfileDraft,
  GroupMemberProfileEditor,
  type MemberProfileDraft,
} from "./group-member-profile-editor"
import { editWikiDraft, EMPTY_WIKI_DRAFT, useWikiDrafts } from "./wiki-drafts"

type SettingsTab = "members" | "rules"

export function CollabWikiPanel({
  room,
  onClose,
  revision,
  selected,
  onSelect,
  tab,
  onTab,
  savingRoom,
  onSaveRoom,
  onOpenProjectFolder,
  mentionSettings,
}: {
  onClose: () => void
  room: GroupChatRoom
  revision: string | number
  selected: string | null
  onSelect: (path: string) => void
  tab: string
  onTab: (tab: string) => void
  savingRoom: boolean
  onSaveRoom: (request: UpdateGroupChatRoomRequest) => Promise<boolean>
  onOpenProjectFolder?: () => void
  mentionSettings?: React.ReactNode
}) {
  const t = useTranslations()
  const [refresh, setRefresh] = useState(0)
  const [entries, setEntries] = useState<CollabWikiEntry[]>([])
  const [safe, setSafe] = useState(false)
  const [listError, setListError] = useState("")
  const remoteId = useSyncExternalStore(
    onActiveTransportChange,
    getActiveRemoteConnectionId,
    () => null
  )
  // Each visit or refresh gets a new request identity, even on A → B → A.
  const previewRequest = useMemo(
    () => ({ remoteId, roomId: room.id, selected, revision, refresh }),
    [remoteId, room.id, selected, revision, refresh]
  )
  const [previewResult, setPreviewResult] = useState<{
    request: typeof previewRequest
    preview?: CollabWikiFilePreview
    error?: string
  } | null>(null)
  const currentPreview =
    previewResult?.request === previewRequest ? previewResult : null
  const preview = currentPreview?.preview
  const fileError = currentPreview?.error
  const draftKey = JSON.stringify([remoteId, room.workspacePath, room.id])
  const draft = useWikiDrafts((drafts) => drafts[draftKey] ?? EMPTY_WIKI_DRAFT)
  const {
    profiles: profileDrafts,
    rules: rulesDraft,
    rounds: roundsDraft,
  } = draft
  const [working, setWorking] = useState(false)
  const workingRef = useRef(false)
  const saving = savingRoom || working
  const [notice, setNotice] = useState<{
    tab: SettingsTab
    error?: string
  } | null>(null)
  const roundsInput = roundsDraft?.text ?? String(room.maxRounds)
  const maxRounds = Number(roundsInput)
  const roundsPatch = maxRounds === room.maxRounds ? {} : { maxRounds }
  const validRounds =
    Number.isInteger(maxRounds) && maxRounds >= 1 && maxRounds <= 8
  const rules =
    rulesDraft?.text ??
    (room.collabRules?.trim() ||
      getDefaultGroupChatCollabRules(
        room.mode,
        resolveEffectiveSinglePolicy(room),
        validRounds ? maxRounds : room.maxRounds
      ))
  useEffect(() => {
    let current = true
    groupChatListWiki(room.id)
      .then((result) => {
        if (current) {
          setEntries(result)
          setListError("")
        }
      })
      .catch((e) => current && setListError(String(e)))
    return () => {
      current = false
    }
  }, [remoteId, room.id, revision, refresh])
  useEffect(() => {
    const { roomId, selected } = previewRequest
    if (!selected) return
    let current = true
    groupChatReadWikiFile(roomId, selected)
      .then((preview) => {
        if (current) {
          setPreviewResult({ request: previewRequest, preview })
          setSafe(false)
        }
      })
      .catch((error) => {
        if (current) {
          setPreviewResult({ request: previewRequest, error: String(error) })
        }
      })
    return () => {
      current = false
    }
  }, [previewRequest])

  function editProfile(member: GroupMemberSpec, patch: MemberProfileDraft) {
    editWikiDraft(draftKey, (current) => ({
      ...current,
      profiles: {
        ...current.profiles,
        [member.id]: { ...current.profiles[member.id], ...patch },
      },
    }))
  }

  function restoreProfile(member: GroupMemberSpec, isLead: boolean) {
    const defaults = getDefaultMemberProfile(member.agentType, isLead)
    if (room.mode === "group") {
      editProfile(member, defaults)
      return
    }
    void runSettingsAction("members", async () => {
      const templates = await groupChatListWorkbuddyTeams()
      const template = templates.find(({ id }) => id === room.workbuddyTeamId)
      const original = isLead
        ? template?.lead
        : template?.members.find(({ id }) => id === member.id)
      if (!original) throw new Error(t("GroupChat.profileDefaultsUnavailable"))
      editProfile(member, {
        strengths: original.strengths,
        persona: original.persona?.trim() || (isLead ? defaults.persona : ""),
      })
    })
  }

  async function runSettingsAction(
    section: SettingsTab,
    action: () => Promise<void>
  ) {
    if (savingRoom || workingRef.current) return
    workingRef.current = true
    setWorking(true)
    setNotice(null)
    try {
      await action()
    } catch (cause) {
      setNotice({
        tab: section,
        error: cause instanceof Error ? cause.message : String(cause),
      })
    } finally {
      workingRef.current = false
      setWorking(false)
    }
  }

  function saveSettings(
    section: SettingsTab,
    request: UpdateGroupChatRoomRequest
  ) {
    return runSettingsAction(section, async () => {
      if (!(await onSaveRoom(request))) return
      editWikiDraft(draftKey, (current) =>
        section === "members"
          ? {
              ...current,
              profiles: Object.fromEntries(
                Object.entries(current.profiles).filter(
                  ([id, value]) => value !== profileDrafts[id]
                )
              ),
            }
          : {
              ...current,
              rules: current.rules === rulesDraft ? null : current.rules,
              rounds: current.rounds === roundsDraft ? null : current.rounds,
            }
      )
      setNotice({ tab: section })
    })
  }

  return (
    <aside className="w-72 shrink-0 overflow-y-auto border-l bg-muted/20 p-3 max-xl:w-64 max-lg:absolute max-lg:inset-y-0 max-lg:right-0 max-lg:z-10 max-lg:bg-background max-lg:shadow-xl">
      <Button
        className="ms-auto flex lg:hidden"
        size="icon"
        variant="ghost"
        aria-label={t("LiveFeedback.cancel")}
        onClick={onClose}
      >
        <X />
      </Button>
      <Tabs value={tab} onValueChange={onTab}>
        <TabsList className="w-full">
          <TabsTrigger value="wiki">{t("GroupChat.wiki")}</TabsTrigger>
          <TabsTrigger value="members">{t("GroupChat.members")}</TabsTrigger>
          <TabsTrigger value="rules">{t("GroupChat.rules")}</TabsTrigger>
        </TabsList>
        <TabsContent value="wiki">
          <div className="flex items-center gap-1">
            <code className="min-w-0 flex-1 break-all text-xs">
              {room.collabDir}
            </code>
            <Button
              variant="ghost"
              size="icon"
              aria-label={t("Folder.common.refresh")}
              onClick={() => setRefresh((n) => n + 1)}
            >
              <RefreshCw />
            </Button>
          </div>
          {listError && <p role="alert">{listError}</p>}
          {["root", "outputs", "artifacts"].map((folder) => (
            <section className="my-3" key={folder}>
              <h4 className="font-mono text-xs text-muted-foreground">
                {folder}/
              </h4>
              {entries
                .filter((e) => e.folder === folder)
                .map((e) => (
                  <button
                    key={e.relativePath}
                    className="block w-full break-all rounded px-2 py-1 text-left text-sm hover:bg-muted aria-pressed:bg-muted"
                    aria-pressed={selected === e.relativePath}
                    onClick={() => onSelect(e.relativePath)}
                  >
                    {e.relativePath}
                  </button>
                ))}
            </section>
          ))}
          {fileError && <p role="alert">{fileError}</p>}
          {preview && preview.relativePath === selected && (
            <article className="space-y-2 border-t pt-3">
              <h4 className="break-all font-mono text-xs">
                {preview.relativePath}
              </h4>
              {preview.truncated && (
                <small>
                  {t("Folder.chat.contentParts.codexScript.truncated")}
                </small>
              )}
              {/\.html?$/i.test(preview.relativePath) && (
                <div className="flex gap-1">
                  {[false, true].map((mode) => (
                    <Button
                      key={String(mode)}
                      size="sm"
                      variant={safe === mode ? "secondary" : "ghost"}
                      aria-pressed={safe === mode}
                      onClick={() => setSafe(mode)}
                    >
                      {t(
                        mode
                          ? "HtmlCodePreview.preview"
                          : "HtmlCodePreview.code"
                      )}
                    </Button>
                  ))}
                </div>
              )}
              {safe ? (
                <iframe
                  title={preview.relativePath}
                  sandbox=""
                  referrerPolicy="no-referrer"
                  className="h-96 w-full rounded border bg-white"
                  srcDoc={`<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:; form-action 'none'; base-uri 'none'">${preview.content}`}
                />
              ) : (
                <pre className="overflow-auto whitespace-pre-wrap break-all rounded border bg-background p-2 text-xs">
                  {preview.content}
                </pre>
              )}
            </article>
          )}
        </TabsContent>
        <TabsContent value="members">
          <form
            className="space-y-2"
            onSubmit={(event) => {
              event.preventDefault()
              void saveSettings("members", {
                lead: applyMemberProfileDraft(
                  room.lead,
                  profileDrafts[room.lead.id]
                ),
                members: room.members.map((member) =>
                  applyMemberProfileDraft(member, profileDrafts[member.id])
                ),
              })
            }}
          >
            {[room.lead, ...room.members].map((member, index) => (
              <GroupMemberProfileEditor
                key={member.id}
                member={member}
                isLead={index === 0}
                draft={profileDrafts[member.id]}
                disabled={false}
                onChange={(patch) => editProfile(member, patch)}
                onReset={() => restoreProfile(member, index === 0)}
              />
            ))}
            <Button
              type="submit"
              size="sm"
              disabled={saving || !Object.keys(profileDrafts).length}
            >
              {t("GroupChat.saveProfiles")}
            </Button>
          </form>
        </TabsContent>
        <TabsContent value="rules">
          {onOpenProjectFolder && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="mb-2"
              disabled={saving}
              onClick={onOpenProjectFolder}
            >
              {t("GroupChat.workspace")}
            </Button>
          )}
          {room.mode === "group" && (
            <label className="mb-3 flex items-center justify-between gap-2 text-xs">
              <span>{t("GroupChat.blindModeDefault")}</span>
              <Switch
                checked={room.blindDefault ?? false}
                disabled={saving}
                onCheckedChange={(blindDefault) =>
                  void runSettingsAction("rules", async () => {
                    if (await onSaveRoom({ blindDefault })) {
                      setNotice({ tab: "rules" })
                    }
                  })
                }
              />
            </label>
          )}
          <form
            className="space-y-2"
            onSubmit={(event) => {
              event.preventDefault()
              if (!validRounds) return
              void saveSettings("rules", {
                ...roundsPatch,
                ...(rulesDraft !== null
                  ? { collabRules: rulesDraft.text.trim() }
                  : {}),
              })
            }}
          >
            <label className="block space-y-1 text-xs">
              <span>{t("GroupChat.maxRounds")}</span>
              <Input
                type="number"
                min={1}
                max={8}
                required
                value={roundsInput}
                onChange={(event) => {
                  const text = event.target.value
                  editWikiDraft(draftKey, (current) => ({
                    ...current,
                    rounds: { text },
                  }))
                }}
              />
            </label>
            <label className="block space-y-1 text-xs">
              <span>{t("GroupChat.rules")}</span>
              <Textarea
                rows={10}
                className="field-sizing-fixed"
                value={rules}
                onChange={(event) => {
                  const text = event.target.value
                  editWikiDraft(draftKey, (current) => ({
                    ...current,
                    rules: { text },
                  }))
                }}
              />
            </label>
            <div className="flex flex-wrap gap-1">
              <Button
                type="submit"
                size="sm"
                disabled={
                  saving ||
                  !validRounds ||
                  (rulesDraft === null && maxRounds === room.maxRounds)
                }
              >
                {t("GroupChat.saveRules")}
              </Button>
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={saving || !validRounds}
                onClick={() =>
                  void saveSettings("rules", {
                    ...roundsPatch,
                    collabRules: "",
                  })
                }
              >
                {t("GroupChat.restoreDefaults")}
              </Button>
            </div>
          </form>
          {mentionSettings && (
            <div className="mt-3 border-t pt-2">{mentionSettings}</div>
          )}
        </TabsContent>
        {notice?.tab === tab &&
          (notice.error ? (
            <p
              role="alert"
              className="mt-2 break-words text-xs text-destructive"
            >
              {notice.error}
            </p>
          ) : (
            <p role="status" className="mt-2 text-xs text-muted-foreground">
              {t(
                notice.tab === "members"
                  ? "GroupChat.profilesSaved"
                  : "GroupChat.rulesSaved"
              )}
            </p>
          ))}
      </Tabs>
    </aside>
  )
}
