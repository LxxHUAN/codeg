"use client"

import { useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { BookOpen, Plus, Trash2 } from "lucide-react"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
} from "@/components/ui/dialog"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { MessageListView } from "@/components/message/message-list-view"
import { useConnectionStateById } from "@/components/message/live-transcript-view"
import { ConnectionBlockingPrompts } from "@/components/chat/connection-blocking-prompts"
import {
  useAcpActions,
  useAcpEvent,
  useConnectionStore,
} from "@/contexts/acp-connections-context"
import { useConversationDetail } from "@/hooks/use-conversation-detail"
import {
  useConversationRuntimeStore,
  useConversationRuntimeActions,
  selectTimelineTurns,
} from "@/stores/conversation-runtime-store"
import { usePageHandoffName } from "@/lib/browser/use-page-handoff-name"
import { createMessageTurnAdapter } from "@/lib/adapters/ai-elements-adapter"
import { blockingPrompts } from "@/lib/blocking-prompts"
import {
  groupChatListRooms,
  groupChatDeleteRoom,
  groupChatSyncTask,
  groupChatUpdateRoom,
  createConversation,
  createChatConversation,
  getFolder,
  getFolderConversation,
  submitSessionFeedback,
} from "@/lib/api"
import {
  buildConvergeNowFeedback,
  buildGroupChatOrchestrationPrompt,
  extractRoundProjections,
  resolveEffectiveSinglePolicy,
} from "@/lib/group-chat-prompt"
import { randomUUID } from "@/lib/utils"
import type { GroupChatRoom } from "@/lib/types"
import { MemberBar } from "./member-bar"
import { RoundChainStrip } from "./round-chain-strip"
import { CollabWikiPanel } from "./collab-wiki-panel"
import { CreateGroupDialog } from "./create-group-dialog"

export function GroupChatPageTitle() {
  return <>{useTranslations("GroupChat")("title")}</>
}
export function GroupChatChromeActions() {
  return null
}

export function GroupChatPage() {
  const t = useTranslations()
  const [rooms, setRooms] = useState<GroupChatRoom[]>([])
  const [selected, setSelected] = useState("")
  const [deleting, setDeleting] = useState<GroupChatRoom | null>(null)
  const [creating, setCreating] = useState(false)
  const [error, setError] = useState("")
  const [loading, setLoading] = useState(true)
  const [locked, setLocked] = useState(false)
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    let current = true
    groupChatListRooms()
      .then((list) => {
        if (current) setRooms(list)
      })
      .catch((e) => current && setError(String(e)))
      .finally(() => current && setLoading(false))
    return () => {
      current = false
    }
  }, [attempt])
  const room = rooms.find((r) => r.id === selected) ?? rooms[0]
  async function remove(id: string) {
    setLocked(true)
    try {
      await groupChatDeleteRoom(id)
      setDeleting(null)
      setRooms((list) => list.filter((r) => r.id !== id))
    } catch (e) {
      setDeleting(null)
      setError(String(e))
    } finally {
      setLocked(false)
    }
  }
  return (
    <div className="flex h-full min-h-0 overflow-hidden bg-background">
      <aside className="w-52 shrink-0 space-y-3 overflow-auto border-r bg-muted/30 p-3 max-md:w-36">
        <h2 className="text-xs font-semibold text-muted-foreground">
          {t("GroupChat.rooms")}
        </h2>
        <Button
          variant="outline"
          disabled={locked || loading}
          className="w-full"
          onClick={() => setCreating(true)}
        >
          <Plus />
          {t("GroupChat.newRoom")}
        </Button>
        {error && (
          <div role="alert">
            {error}
            <Button
              onClick={() => {
                setLoading(true)
                setError("")
                setAttempt((v) => v + 1)
              }}
            >
              {t("Folder.common.refresh")}
            </Button>
          </div>
        )}
        {rooms.map((r) => (
          <div
            key={r.id}
            className={`relative rounded-lg border ${room?.id === r.id ? "border-border bg-background shadow-sm" : "border-transparent"}`}
          >
            <button
              disabled={locked}
              aria-pressed={room?.id === r.id}
              onClick={() => setSelected(r.id)}
              className="w-full space-y-2 p-2 text-left"
            >
              <strong className="block truncate pr-6 text-sm">{r.title}</strong>
              <Badge variant="secondary">
                {t(`GroupChat.${r.mode}`)} · {r.mode === "group" ? "多" : "单"}{" "}
                Agent
              </Badge>
              <span className="flex items-center justify-between">
                <span className="flex -space-x-1">
                  {[r.lead, ...r.members].slice(0, 5).map((m) => (
                    <span
                      key={m.id}
                      title={m.name}
                      className="grid size-5 place-content-center rounded-full border bg-secondary text-[10px]"
                    >
                      {m.short || m.name[0]}
                    </span>
                  ))}
                </span>
                <small>
                  {t("GroupChat.maxRounds")} {r.maxRounds}
                </small>
              </span>
            </button>
            <button
              disabled={locked}
              aria-label={t("Folder.common.delete") + " " + r.title}
              onClick={() => setDeleting(r)}
              className="absolute right-2 top-2 text-muted-foreground hover:text-destructive"
            >
              <Trash2 size={14} />
            </button>
          </div>
        ))}
      </aside>
      {room ? (
        <RoomWorkspace
          key={room.id}
          room={room}
          onLock={setLocked}
          onBound={(updated) =>
            setRooms((list) =>
              list.map((r) => (r.id === updated.id ? updated : r))
            )
          }
        />
      ) : (
        <div className="m-auto text-sm text-muted-foreground">
          {loading ? "…" : t("GroupChat.newRoom")}
        </div>
      )}
      {deleting && (
        <Dialog
          open
          onOpenChange={(open) => !open && !locked && setDeleting(null)}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>
                {t("Folder.common.delete")} · {deleting.title}
              </DialogTitle>
              <DialogDescription className="break-all">
                房间及其中的协作 Wiki 文件将被删除。{deleting.collabDir}
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button
                variant="outline"
                disabled={locked}
                onClick={() => setDeleting(null)}
              >
                {t("LiveFeedback.cancel")}
              </Button>
              <Button
                variant="destructive"
                disabled={locked}
                onClick={() => void remove(deleting.id)}
              >
                {t("Folder.common.delete")}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
      {creating && (
        <CreateGroupDialog
          onClose={() => setCreating(false)}
          onCreated={(r) => {
            setRooms((list) => [r, ...list])
            setSelected(r.id)
            setCreating(false)
          }}
        />
      )}
    </div>
  )
}

interface Binding {
  id: number
  folderId: number
  cwd: string
  sessionId?: string
  first: boolean
}

async function loadBinding(
  id: number,
  workspacePath?: string | null
): Promise<Binding> {
  const history = await getFolderConversation(id, { tailTurns: 1 })
  const folderId = history.summary.folder_id
  return {
    id,
    folderId,
    cwd: workspacePath ?? (await getFolder(folderId)).path,
    sessionId: history.summary.external_id ?? undefined,
    first: !history.turns.length && !history.summary.message_count,
  }
}

function RoomWorkspace({
  room,
  onBound,
  onLock,
}: {
  room: GroupChatRoom
  onBound: (r: GroupChatRoom) => void
  onLock: (v: boolean) => void
}) {
  const t = useTranslations()
  const actions = useAcpActions()
  const store = useConnectionStore()
  const key = "group-chat:" + room.id
  const conn = useConnectionStateById(key)
  const running = conn?.status === "prompting"
  const id = room.conversationId ?? 0
  const { loading, error: detailError } = useConversationDetail(id, {
    enabled: false,
  })
  const runtime = useConversationRuntimeActions()
  const timeline = useConversationRuntimeStore((s) =>
    selectTimelineTurns(s, id)
  )
  const [adapter] = useState(createMessageTurnAdapter)
  const pageHandoffName = usePageHandoffName()
  const adapterText = useMemo(
    () => ({
      attachedResources: t("Folder.chat.shared.attachedResources"),
      toolCallFailed: t("Folder.chat.shared.toolCallFailed"),
      pageHandoffName,
    }),
    [t, pageHandoffName]
  )
  const rounds = useMemo(() => {
    const streaming = new Set<number>()
    const pending = new Map<number, Set<string>>()
    const turns = timeline.map((item, i) => {
      if (item.phase === "streaming") streaming.add(i)
      if (item.inProgressToolCallIds) pending.set(i, item.inProgressToolCallIds)
      return item.turn
    })
    return extractRoundProjections(
      adapter.adapt(turns, adapterText, streaming, pending),
      room
    )
  }, [timeline, room, adapter, adapterText])
  const [member, setMember] = useState<string | null>(null)
  const [wiki, setWiki] = useState(
    () =>
      typeof window.matchMedia !== "function" ||
      !window.matchMedia("(max-width: 1023px)").matches
  )
  const [tab, setTab] = useState("wiki")
  const [file, setFile] = useState<string | null>(null)
  const [revision, setRevision] = useState(0)
  const [error, setError] = useState("")
  const [busy, setBusy] = useState(false)
  const sending = useRef(false)
  const binding = useRef<Binding | null>(null)
  const initialId = useRef(id)
  const [connecting, setConnecting] = useState(Boolean(id))
  const [feedback, setFeedback] = useState("")
  const note = useRef<{ id: string; read: boolean } | null>(null)
  const submittingFeedback = useRef(false)
  const turnEnd = useRef<string | null>(null)
  const consumed = useRef(new Set<string>())
  useEffect(() => {
    if (!id) return
    let mounted = true
    // A turn may have completed while another room was visible.
    void runtime.refetchDetail(id, { preserveLive: true }).then(() => {
      if (mounted) void runtime.loadOlderTurnsThrough(id, 0)
    })
    const unregister = actions.registerLiveMessageSink(key, (live, active) =>
      runtime.setLiveMessage(id, live, active)
    )
    return () => {
      mounted = false
      unregister()
    }
  }, [id, key, actions, runtime])
  useEffect(() => {
    let current = true
    const existing = initialId.current
    if (existing) {
      async function resume() {
        const saved = await loadBinding(existing, room.workspacePath)
        if (!current) return
        binding.current = saved
        const { cwd, sessionId } = saved
        await actions.connect(
          key,
          room.lead.agentType,
          cwd,
          sessionId,
          existing
        )
      }
      void resume()
        .catch((e) => current && setError(String(e)))
        .finally(() => current && setConnecting(false))
    }
    actions.registerLiveSurfaceKeys(key, new Set([key]))
    return () => {
      current = false
      actions.registerLiveSurfaceKeys(key, new Set())
    }
  }, [actions, key, room.workspacePath, room.lead.agentType])
  useAcpEvent((event) => {
    if (event.connection_id !== store.getConnection(key)?.connectionId) return
    if (event.type === "feedback_consumed") {
      for (const item of event.ids) consumed.current.add(item)
      if (note.current && consumed.current.has(note.current.id)) {
        note.current = { ...note.current, read: true }
        setFeedback(t("LiveFeedback.delivered"))
      }
    }
    if (event.type === "turn_complete") {
      turnEnd.current = event.stop_reason
      const conversationId = binding.current?.id ?? id
      if (conversationId) {
        runtime.completeTurn(
          conversationId,
          store.getConnection(key)?.liveMessage
        )
        runtime.syncTurnMetadata(conversationId)
      }
      setRevision((n) => n + 1)
      if (note.current)
        setFeedback(
          note.current.read && event.stop_reason === "end_turn"
            ? t("GroupChat.converged")
            : t(
                note.current.read
                  ? "LiveFeedback.turnEnded"
                  : "LiveFeedback.turnEndedUnread"
              )
        )
    }
  })
  async function converge() {
    if (!conn || submittingFeedback.current || note.current) return
    submittingFeedback.current = true
    try {
      const item = await submitSessionFeedback(
        conn.connectionId,
        buildConvergeNowFeedback(room)
      )
      const read = item.status === "delivered" || consumed.current.has(item.id)
      note.current = { id: item.id, read }
      setFeedback(
        turnEnd.current
          ? read && turnEnd.current === "end_turn"
            ? t("GroupChat.converged")
            : t(
                read ? "LiveFeedback.turnEnded" : "LiveFeedback.turnEndedUnread"
              )
          : t(read ? "LiveFeedback.delivered" : "GroupChat.feedbackQueued")
      )
    } catch (e) {
      setError(String(e))
    } finally {
      submittingFeedback.current = false
    }
  }
  async function send(query: string, mentions: string[]) {
    if (sending.current || running || connecting) return false
    sending.current = true
    setBusy(true)
    onLock(true)
    setError("")
    try {
      let b = binding.current
      if (!b) {
        if (id) {
          b = await loadBinding(id, room.workspacePath)
        } else if (room.folderId != null) {
          const cwd =
            room.workspacePath ?? (await getFolder(room.folderId)).path
          b = {
            id: await createConversation(
              room.folderId,
              room.lead.agentType,
              room.title
            ),
            folderId: room.folderId,
            cwd,
            first: true,
          }
        } else {
          const chat = await createChatConversation(
            room.lead.agentType,
            room.title
          )
          b = {
            id: chat.conversationId,
            folderId: chat.folderId,
            cwd: chat.folder.path,
            first: true,
          }
        }
        binding.current = b
      }
      if (!id)
        onBound(await groupChatUpdateRoom(room.id, { conversationId: b.id }))
      const connection = store.getConnection(key)
      if (connection?.status !== "connected")
        await actions.connect(
          key,
          room.lead.agentType,
          b.cwd,
          connection?.sessionId ?? b.sessionId,
          b.id
        )
      const ready = store.getConnection(key)
      if (ready?.loadError) throw Error(ready.loadError)
      if (ready?.status === "prompting") return false
      await groupChatSyncTask({ roomId: room.id, userQuery: query })
      const prompt = buildGroupChatOrchestrationPrompt(room, query, {
        isFirstTurn: b.first,
        mentionMemberIds: mentions,
      })
      const token = "optimistic-" + randomUUID()
      runtime.appendOptimisticTurn(
        b.id,
        {
          id: token,
          role: "user",
          timestamp: new Date().toISOString(),
          blocks: [{ type: "text", text: query }],
        },
        token
      )
      turnEnd.current = null
      note.current = null
      consumed.current.clear()
      setFeedback("")
      try {
        if (
          !(await actions.sendPrompt(key, [{ type: "text", text: prompt }], {
            folderId: b.folderId,
            conversationId: b.id,
            clientMessageId: token,
          }))
        )
          throw Error(t("LiveFeedback.submitFailed"))
      } catch (e) {
        runtime.removeOptimisticTurn(b.id, token)
        throw e
      }
      binding.current = {
        ...b,
        first: false,
        sessionId: store.getConnection(key)?.sessionId ?? b.sessionId,
      }
      return true
    } catch (e) {
      setError(String(e))
      return false
    } finally {
      sending.current = false
      setBusy(false)
      onLock(false)
    }
  }
  const prompts = blockingPrompts(conn)
  function openFile(path: string) {
    setWiki(true)
    setTab("wiki")
    setFile(path)
  }
  return (
    <div className="relative flex min-w-0 flex-1">
      <main className="flex min-w-0 flex-1 flex-col">
        <header className="flex flex-wrap items-center justify-between gap-2 border-b p-3">
          <div className="min-w-0">
            <Badge variant="outline">{t(`GroupChat.${room.mode}`)}</Badge>
            <h2 className="truncate text-lg font-semibold">{room.title}</h2>
            <p
              className="truncate text-xs text-muted-foreground"
              title={room.workspacePath ?? room.collabDir}
            >
              {room.mode === "group"
                ? "DelegationBroker"
                : resolveEffectiveSinglePolicy(room)}{" "}
              ·{" "}
              {room.workspacePath ??
                conn?.workingDir ??
                t("SystemSettings.none")}
            </p>
          </div>
          <div className="flex flex-wrap gap-1">
            {running && (
              <>
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={Boolean(feedback)}
                  onClick={converge}
                >
                  {t("GroupChat.convergeNow")}
                </Button>
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() =>
                    void actions.cancel(key).catch((e) => setError(String(e)))
                  }
                >
                  {t("Folder.chat.asyncTasks.stop")}
                </Button>
              </>
            )}
            <Button
              size="sm"
              variant="ghost"
              aria-expanded={wiki}
              onClick={() => setWiki((v) => !v)}
            >
              <BookOpen />
              {t("GroupChat.wiki")}
            </Button>
          </div>
        </header>
        {feedback && (
          <p role="status" className="px-4 py-1 text-xs">
            {feedback}
            {feedback === t("GroupChat.feedbackQueued") && " · 待主 Agent 读取"}
          </p>
        )}
        <RoundChainStrip
          rounds={rounds}
          room={room}
          onSelectWikiFile={openFile}
        />
        <MemberBar
          room={room}
          selected={member}
          onSelect={setMember}
          rounds={rounds}
          running={running}
        />
        {conn && prompts && (
          <ConnectionBlockingPrompts
            connectionId={conn.connectionId}
            prompts={prompts}
            agentType={room.lead.agentType}
          />
        )}
        {!member && (
          <div className="min-h-0 flex-1">
            {id > 0 && (
              <MessageListView
                conversationId={id}
                imageRoot={conn?.workingDir ?? room.workspacePath}
                agentType={room.lead.agentType}
                availableCommands={conn?.availableCommands}
                connStatus={conn?.status}
                detailLoading={loading}
                detailError={detailError}
                acpLoadError={conn?.loadError}
              />
            )}
          </div>
        )}
        {error && (
          <p role="alert" className="px-4 text-sm text-destructive">
            {error}
          </p>
        )}
        <Composer
          room={room}
          disabled={busy || connecting || running}
          send={send}
        />
      </main>
      {wiki && (
        <CollabWikiPanel
          onClose={() => setWiki(false)}
          room={room}
          revision={revision}
          selected={file}
          onSelect={openFile}
          tab={tab}
          onTab={setTab}
        />
      )}
    </div>
  )
}

function Composer({
  room,
  disabled,
  send,
}: {
  room: GroupChatRoom
  disabled: boolean
  send: (query: string, mentions: string[]) => Promise<boolean>
}) {
  const ref = useRef<HTMLTextAreaElement>(null)
  const t = useTranslations()
  return (
    <form
      className="space-y-2 border-t p-3"
      onSubmit={async (e) => {
        e.preventDefault()
        const input = ref.current
        const query = input?.value.trim()
        if (!input || !query) return
        const mentions = room.members
          .filter(
            (m) =>
              query.includes("@" + m.name + " ") || query.endsWith("@" + m.name)
          )
          .map((m) => m.id)
        if (await send(query, mentions)) input.value = ""
      }}
    >
      <div className="flex gap-1 overflow-auto">
        {room.members.map((m) => (
          <Button
            key={m.id}
            type="button"
            disabled={disabled}
            size="sm"
            variant="ghost"
            onClick={() => {
              const input = ref.current
              if (input) {
                input.setRangeText(
                  "@" + m.name + " ",
                  input.selectionStart,
                  input.selectionEnd,
                  "end"
                )
                input.focus()
              }
            }}
          >
            @{m.name}
          </Button>
        ))}
      </div>
      <div className="flex items-end gap-2">
        <textarea
          ref={ref}
          rows={2}
          disabled={disabled}
          aria-label={t("GroupChat.title")}
          className="min-w-0 flex-1 resize-none rounded-lg border bg-background p-2 text-sm"
        />
        <Button disabled={disabled} type="submit">
          {t("LiveFeedback.send")}
        </Button>
      </div>
    </form>
  )
}
