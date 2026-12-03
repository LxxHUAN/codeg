"use client"

import {
  useCallback,
  useEffect,
  useEffectEvent,
  useMemo,
  useRef,
  useState,
} from "react"
import { flushSync } from "react-dom"
import { useTranslations } from "next-intl"
import { BookOpen, FolderOpen, Plus, Trash2 } from "lucide-react"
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
import { ComposerConnectionStatus } from "@/components/chat/composer-connection-status"
import { ComposerLoadErrorBanner } from "@/components/chat/composer-load-error-banner"
import { ComposerStatusStrips } from "@/components/chat/composer-status-strips"
import {
  useWorkBuddyDesktopRequired,
  WorkBuddyDesktopRequiredBanner,
} from "@/components/chat/workbuddy-desktop-required-banner"
import {
  useAcpActions,
  useAcpEvent,
  useConnectionStore,
  type ConnectionState,
  type ConnectionStoreApi,
  type LiveMessage,
} from "@/contexts/acp-connections-context"
import { useConversationDetail } from "@/hooks/use-conversation-detail"
import { useSessionFeedback } from "@/hooks/use-session-feedback"
import {
  useConversationRuntimeStore,
  useConversationRuntimeActions,
  selectTimelineTurns,
  getRuntimeSession,
  hasUnsettledTurn,
  registerRuntimeConsumer,
  GROUP_CHAT_TURN_PREFIX,
} from "@/stores/conversation-runtime-store"
import { usePageHandoffName } from "@/lib/browser/use-page-handoff-name"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import { blockingPrompts } from "@/lib/blocking-prompts"
import { normalizeSlashPath } from "@/lib/file-path-display"
import {
  groupChatListRooms,
  groupChatDeleteRoom,
  groupChatRebindFolder,
  groupChatUpdateRoom,
  ensureGroupChatBinding,
  getExistingGroupChatBinding,
  getGroupChatSendReceipt,
  getFolder,
  getFolderConversation,
  openSettingsWindow,
} from "@/lib/api"
import { getAgentLabel } from "@/lib/custom-agents"
import {
  buildConvergeNowFeedback,
  buildGroupChatInternalContext,
  resolveEffectiveSinglePolicy,
  resolveGroupChatMentions,
} from "@/lib/group-chat-prompt"
import {
  clearMessageInputDraft,
  loadGroupChatDraft,
  saveGroupChatDraft,
  type GroupChatDraft,
} from "@/lib/message-input-draft"
import {
  latestActiveTerminalFailure,
  type SessionFailureAction,
} from "@/lib/session-failures"
import { turnsTotalOf } from "@/lib/turn-window"
import { randomUUID } from "@/lib/utils"
import type {
  GroupChatBinding,
  GroupChatFolderTarget,
  GroupChatRebindFolderRequest,
  GroupChatRoom,
  UpdateGroupChatRoomRequest,
} from "@/lib/types"
import { MemberBar } from "./member-bar"
import { RoundChainStrip } from "./round-chain-strip"
import { CollabWikiPanel } from "./collab-wiki-panel"
import { GroupChatComposer } from "./group-chat-composer"
import { createGroupChatRoundCache } from "./group-chat-round-cache"
import { CreateGroupDialog } from "./create-group-dialog"
import { localizeGroupChatBindingError } from "./group-chat-binding-errors"
import { RebindFolderDialog } from "./rebind-folder-dialog"
import {
  GROUP_CHAT_CONNECTION_TIMEOUT_MS,
  isGroupChatConnectionReady,
  raceWithAbort,
  waitForGroupChatConnection,
} from "./group-chat-connection"

function roomKey(roomId: string) {
  return "group-chat:" + roomId
}

const EMPTY_DRAFT: GroupChatDraft = { text: "", selectedMemberIds: [] }

function retainsWikiOnDelete(room: GroupChatRoom) {
  if (
    room.wikiLocation === "project_team_wiki" ||
    room.wikiLocation === "custom_dir"
  )
    return true
  const internal = normalizeSlashPath(room.collabDir).endsWith(
    `/group-chats/${room.id}/collab`
  )
  return !internal && Boolean(room.wikiWorkspacePath || room.workspacePath)
}

export function GroupChatPage() {
  const t = useTranslations()
  const actions = useAcpActions()
  const store = useConnectionStore()
  const { roomSessions, pendingTurns } = getGroupChatState(store)
  const [rooms, setRooms] = useState<GroupChatRoom[]>([])
  const [selected, setSelected] = useState("")
  const [deleting, setDeleting] = useState<GroupChatRoom | null>(null)
  const [creating, setCreating] = useState(false)
  const [error, setError] = useState("")
  const [loading, setLoading] = useState(true)
  const [locked, setLocked] = useState(false)
  const [attempt, setAttempt] = useState(0)
  const [roomViews, setRoomViews] = useState<Record<string, RoomView>>({})
  const savingRooms = useRef(new Set<string>())
  const deletingRooms = useRef(new Set<string>())
  const isDeleting = useCallback(
    (id: string) => deletingRooms.current.has(id),
    []
  )
  const updateRoomView = useCallback((roomId: string, patch: RoomView) => {
    setRoomViews((current) => ({
      ...current,
      [roomId]: { ...current[roomId], ...patch },
    }))
  }, [])
  const finishProjectedRebind = useEffectEvent((room: GroupChatRoom) => {
    const local = rooms.find((item) => item.id === room.id)
    if (!local || !roomViews[room.id]?.rebindCommitted) return
    if (BigInt(room.bindingRev ?? "0") >= BigInt(local.bindingRev ?? "0")) {
      const session = roomSessions.get(room.id)
      if (session && !session.rebinding) session.rebindRequest = undefined
      updateRoomView(room.id, { rebindCommitted: false })
    }
  })
  useEffect(() => {
    let current = true
    groupChatListRooms()
      .then((list) => {
        if (!current) return
        for (const room of list) finishProjectedRebind(room)
        setRooms((previous) =>
          list.map((room) => {
            const local = previous.find((item) => item.id === room.id)
            // A committed binding may be newer than the room registry.
            return local &&
              BigInt(local.bindingRev ?? "0") > BigInt(room.bindingRev ?? "0")
              ? local
              : room
          })
        )
      })
      .catch((e) => current && setError(String(e)))
      .finally(() => current && setLoading(false))
    return () => {
      current = false
    }
  }, [attempt])
  const room = rooms.find((r) => r.id === selected) ?? rooms[0]
  async function refreshRoomMembers(roomId: string, snapshot?: GroupChatRoom) {
    const latest =
      snapshot ?? (await groupChatListRooms()).find((r) => r.id === roomId)
    if (!latest) return
    setRooms((list) =>
      list.map((r) =>
        r.id === roomId &&
        latest.updatedAt.replace(/Z$/, "") >= r.updatedAt.replace(/Z$/, "")
          ? { ...r, members: latest.members, updatedAt: latest.updatedAt }
          : r
      )
    )
  }

  async function saveRoom(id: string, request: UpdateGroupChatRoomRequest) {
    if (savingRooms.current.has(id) || isDeleting(id)) return false
    savingRooms.current.add(id)
    updateRoomView(id, { saving: true })
    try {
      const updated = await groupChatUpdateRoom(id, request)
      setRooms((list) =>
        list.map((r) =>
          r.id === id
            ? {
                ...updated,
                conversationId: r.conversationId ?? updated.conversationId,
              }
            : r
        )
      )
      return true
    } finally {
      savingRooms.current.delete(id)
      updateRoomView(id, { saving: false })
    }
  }
  async function rebindRoom(
    current: GroupChatRoom,
    target: GroupChatFolderTarget
  ) {
    const { id } = current
    const session = getRoomSession(roomSessions, id)
    if (savingRooms.current.has(id) || isDeleting(id) || session.rebinding)
      return false

    const expectedBindingRev = current.bindingRev ?? "0"
    const previous = session.rebindRequest
    const request =
      previous &&
      (previous.expectedBindingRev === expectedBindingRev ||
        roomViews[id]?.rebindCommitted) &&
      previous.target.folderId === target.folderId &&
      previous.target.path === target.path
        ? previous
        : { roomId: id, requestId: randomUUID(), expectedBindingRev, target }
    session.rebindRequest = request
    session.rebinding = true
    savingRooms.current.add(id)
    updateRoomView(id, { saving: true, rebinding: true })
    session.invalidatePreparation?.(true)

    async function applyBinding(updated: GroupChatRoom) {
      if ((updated.bindingRev ?? "0") !== expectedBindingRev) {
        session.generation += 1
        session.binding = undefined
        session.stopReconnecting?.()
        await actions.disconnect(roomKey(id)).catch(() => false)
        updateRoomView(id, { error: undefined })
      }
      setRooms((list) => list.map((room) => (room.id === id ? updated : room)))
    }

    try {
      const result = await groupChatRebindFolder(request)
      const committed = result.status === "committed"
      session.rebindRequest = committed ? request : undefined
      await applyBinding(result.room)
      updateRoomView(id, { rebindCommitted: committed })
      if (committed) setAttempt((value) => value + 1)
      if (target.folderId == null && result.room.folderId != null)
        void useAppWorkspaceStore.getState().fetchFolders()
      return true
    } catch (cause) {
      const code = extractAppCommandError(cause)?.code
      if (code === "idempotency_conflict") session.rebindRequest = undefined
      if (code === "binding_rev_conflict") {
        const latest = (await groupChatListRooms().catch(() => [])).find(
          (room) => room.id === id
        )
        if (latest) await applyBinding(latest)
      }
      throw cause
    } finally {
      session.rebinding = false
      savingRooms.current.delete(id)
      updateRoomView(id, { saving: false, rebinding: false })
    }
  }
  async function remove(id: string) {
    if (savingRooms.current.has(id) || isDeleting(id)) return
    deletingRooms.current.add(id)
    updateRoomView(id, { deleting: true })
    setLocked(true)
    try {
      await groupChatDeleteRoom(id)
      const session = roomSessions.get(id)
      const bindingId =
        session?.binding?.id ??
        pendingTurns.get(id)?.conversationId ??
        rooms.find((r) => r.id === id)?.conversationId
      if (session) {
        session.generation += 1
        session.invalidatePreparation?.(false)
      }
      await actions.disconnect(roomKey(id)).catch(() => false)
      pendingTurns.delete(id)
      if (bindingId)
        useConversationRuntimeStore
          .getState()
          .actions.removeConversation(bindingId)
      roomSessions.delete(id)
      clearMessageInputDraft(roomKey(id))
      setDeleting(null)
      setRooms((list) => list.filter((r) => r.id !== id))
    } catch (e) {
      setDeleting(null)
      setError(toErrorMessage(e))
      const deleting =
        extractAppCommandError(e)?.code === "room_deleting" ||
        (await groupChatListRooms().catch(() => [])).find((r) => r.id === id)
          ?.deleting
      if (deleting)
        setRooms((list) =>
          list.map((r) => (r.id === id ? { ...r, deleting } : r))
        )
    } finally {
      deletingRooms.current.delete(id)
      updateRoomView(id, { deleting: false })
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
              onClick={() => {
                if (room && room.id !== r.id)
                  roomSessions.get(room.id)?.invalidatePreparation?.(true)
                setSelected(r.id)
              }}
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
              disabled={locked || roomViews[r.id]?.saving}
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
        // Keep the controllers of in-flight turns alive across room switches.
        // Only the selected room renders its transcript, composer and Wiki.
        rooms
          .filter((r) => r.id === room.id || pendingTurns.has(r.id))
          .map((r) => (
            <RoomWorkspace
              key={r.id}
              room={r}
              active={r.id === room.id}
              view={roomViews[r.id]}
              roomSessions={roomSessions}
              pendingTurns={pendingTurns}
              updateRoomView={updateRoomView}
              isDeleting={isDeleting}
              onBound={(updated) =>
                setRooms((list) =>
                  list.map((r) =>
                    r.id === updated.id &&
                    BigInt(updated.bindingRev ?? "0") >=
                      BigInt(r.bindingRev ?? "0")
                      ? {
                          ...r,
                          conversationId: updated.conversationId,
                          folderId: updated.folderId,
                          workspacePath: updated.workspacePath,
                          bindingRev: updated.bindingRev,
                          wikiWorkspacePath: updated.wikiWorkspacePath,
                        }
                      : r
                  )
                )
              }
              onSaveRoom={(request) => saveRoom(r.id, request)}
              onRebindRoom={(target) => rebindRoom(r, target)}
              refreshRoomMembers={refreshRoomMembers}
            />
          ))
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
                {t("GroupChat.deleteConversationHistory")}{" "}
                {t(
                  retainsWikiOnDelete(deleting)
                    ? "GroupChat.deleteExternalWiki"
                    : "GroupChat.deleteLegacyWiki",
                  { path: deleting.collabDir }
                )}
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
                disabled={locked || roomViews[deleting.id]?.saving}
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
  bindingRev: string
  sessionId?: string
  first: boolean
  historyTurnCount: number
}

interface RoomError {
  message: string
  connection?: boolean
}

interface RoomSession {
  generation: number
  draftVersion: number
  invalidatePreparation?: (restore: boolean) => void
  stopReconnecting?: () => void
  binding?: Binding
  rebinding?: boolean
  rebindRequest?: GroupChatRebindFolderRequest
  lastAttempt?: GroupChatDraft
  refreshBinding?: boolean
  settledLiveMessageId?: string
  settlePendingTurn?: (
    turn: PendingTurn,
    stopReason: string,
    settlement: TurnSettlement,
    error?: RoomError
  ) => void
}

interface RoomView {
  error?: RoomError
  pending?: boolean
  saving?: boolean
  rebinding?: boolean
  rebindCommitted?: boolean
  receiptUncertain?: boolean
  deleting?: boolean
}

interface PendingTurn extends GroupChatDraft {
  draftVersion: number
  roomId: string
  conversationId: number
  connectionId: string
  token: string
  first: boolean
  acknowledged: boolean
  sawPrompting: boolean
  hadOutput: boolean
  historyTurnCount: number
  previousMessageId?: string
  liveMessage?: LiveMessage
  receiptCheck?: number
  completion?: { reason: string; error?: RoomError }
  dispatchError?: RoomError
}

type TurnSettlement = "live" | "persisted" | "rollback"

interface ConnectionWatch {
  signal: AbortSignal
  reconciling?: PendingTurn
}

interface SendAttempt {
  controller: AbortController
  preparation: LocalPendingTurn
  turn?: PendingTurn
  release: () => void
}

interface LocalPendingTurn extends GroupChatDraft {
  clientMessageId: string
  roomId: string
  generation: number
  draftVersion: number
  phase: "binding" | "connecting"
}

// The connection provider outlives this route. Keep each provider's room
// bindings and unsettled sends across navigation, including hidden rooms.
const groupChatState = new WeakMap<
  ConnectionStoreApi,
  {
    roomSessions: Map<string, RoomSession>
    pendingTurns: Map<string, PendingTurn>
  }
>()

function getGroupChatState(store: ConnectionStoreApi) {
  let state = groupChatState.get(store)
  if (!state) {
    state = { roomSessions: new Map(), pendingTurns: new Map() }
    groupChatState.set(store, state)
  }
  return state
}

function getRoomSession(
  roomSessions: Map<string, RoomSession>,
  roomId: string
) {
  let session = roomSessions.get(roomId)
  if (!session) {
    session = { generation: 0, draftVersion: 0 }
    roomSessions.set(roomId, session)
  }
  return session
}

function hasRealAssistantOutput(live: LiveMessage | null | undefined) {
  return (
    live?.content.some((block) => {
      switch (block.type) {
        case "text":
        case "thinking":
          return block.text.trim().length > 0
        case "plan":
          return block.entries.length > 0
        case "tool_call":
          return true
        case "steering":
        case "turn_error":
          return false
      }
    }) ?? false
  )
}

function connectionFailure(conn: ConnectionState | undefined) {
  return conn?.loadError || (conn?.errorLevel !== "warning" && conn?.error)
}

function hasOptimisticTurn(turn: PendingTurn) {
  return getRuntimeSession(turn.conversationId)?.optimisticTurns.some(
    ({ id }) => id === turn.token
  )
}

function wasPromptAccepted(turn: PendingTurn) {
  const session = getRuntimeSession(turn.conversationId)
  return (
    turn.acknowledged ||
    session?.detail?.turns.some(({ id }) => id === turn.token) ||
    session?.localTurns.some(({ id }) => id === turn.token)
  )
}

function fromRoomBinding(saved: GroupChatBinding): Binding {
  return {
    id: saved.conversationId,
    folderId: saved.folderId,
    cwd: saved.workingDir,
    bindingRev: saved.room.bindingRev ?? "0",
    sessionId: saved.sessionId ?? undefined,
    first: saved.firstTurn,
    historyTurnCount: 0,
  }
}

function isSameBinding(current: Binding, saved: GroupChatBinding) {
  return (
    current.id === saved.conversationId &&
    current.folderId === saved.folderId &&
    current.cwd === saved.workingDir &&
    current.bindingRev === (saved.room.bindingRev ?? "0")
  )
}

async function loadBinding(
  id: number,
  room: GroupChatRoom,
  signal?: AbortSignal
): Promise<Binding | null> {
  let history
  try {
    history = await getFolderConversation(id, { tailTurns: 1 })
  } catch (cause) {
    signal?.throwIfAborted()
    // The server distinguishes a gone conversation from an actual DB error.
    const saved = await getExistingGroupChatBinding(room.id)
    signal?.throwIfAborted()
    if (!saved) return null
    if (saved.conversationId === id) throw cause
    return fromRoomBinding(saved)
  }
  signal?.throwIfAborted()
  const folderId = history.summary.folder_id
  return {
    id,
    folderId,
    cwd:
      (room.folderId === folderId ? room.workspacePath : null) ??
      (await getFolder(folderId)).path,
    bindingRev: room.bindingRev ?? "0",
    sessionId: history.summary.external_id ?? undefined,
    first: !history.turns.length && !history.summary.message_count,
    historyTurnCount: turnsTotalOf(history),
  }
}

function RoomWorkspace({
  room,
  active,
  view,
  roomSessions,
  pendingTurns,
  updateRoomView,
  onBound,
  onSaveRoom,
  onRebindRoom,
  refreshRoomMembers,
  isDeleting,
}: {
  room: GroupChatRoom
  active: boolean
  view: RoomView | undefined
  roomSessions: Map<string, RoomSession>
  pendingTurns: Map<string, PendingTurn>
  updateRoomView: (roomId: string, patch: RoomView) => void
  onBound: (r: GroupChatRoom) => void
  onSaveRoom: (request: UpdateGroupChatRoomRequest) => Promise<boolean>
  onRebindRoom: (target: GroupChatFolderTarget) => Promise<boolean>
  refreshRoomMembers: (
    roomId: string,
    snapshot?: GroupChatRoom
  ) => Promise<void>
  isDeleting: (roomId: string) => boolean
}) {
  const t = useTranslations()
  const actions = useAcpActions()
  const store = useConnectionStore()
  const key = roomKey(room.id)
  const conn = useConnectionStateById(active ? key : null)
  const workBuddyDesktopRequired = useWorkBuddyDesktopRequired(store, key)
  const running = conn?.status === "prompting" && !connectionFailure(conn)
  const sessionFeedback = useSessionFeedback({
    connectionId:
      conn?.selectorsReady && !conn.isViewer && !connectionFailure(conn)
        ? conn.connectionId
        : null,
    connStatus: conn?.status ?? null,
    enabled: true,
    watchCapabilityChanges: true,
  })
  const id = room.conversationId ?? 0
  const { loading, error: detailError } = useConversationDetail(id, {
    enabled: false,
  })
  const runtime = useConversationRuntimeActions()
  const timeline = useConversationRuntimeStore((s) =>
    selectTimelineTurns(s, active ? id : 0)
  )
  const [roundCache] = useState(createGroupChatRoundCache)
  const pageHandoffName = usePageHandoffName()
  const adapterText = useMemo(
    () => ({
      attachedResources: t("Folder.chat.shared.attachedResources"),
      toolCallFailed: t("Folder.chat.shared.toolCallFailed"),
      pageHandoffName,
    }),
    [t, pageHandoffName]
  )
  const rounds = useMemo(
    () => roundCache.project(timeline, adapterText, room),
    [timeline, room, roundCache, adapterText]
  )
  const [member, setMember] = useState<string | null>(null)
  const [wiki, setWiki] = useState(
    () =>
      typeof window.matchMedia !== "function" ||
      !window.matchMedia("(max-width: 1023px)").matches
  )
  const [tab, setTab] = useState("wiki")
  const [file, setFile] = useState<string | null>(null)
  const [revision, setRevision] = useState(0)
  const [historyRetry, setHistoryRetry] = useState(0)
  const [projectFolderOpen, setProjectFolderOpen] = useState(false)
  const error = view?.error
  const deleting = room.deleting || view?.deleting
  const rebinding = view?.rebinding === true
  const input = useRef<HTMLTextAreaElement>(null)
  const [selectedMemberIds, setSelectedMemberIds] = useState(
    () =>
      loadGroupChatDraft(key)?.selectedMemberIds ??
      EMPTY_DRAFT.selectedMemberIds
  )
  const [ambiguousMention, setAmbiguousMention] = useState(false)
  const [localPendingTurn, setLocalPendingTurn] =
    useState<LocalPendingTurn | null>(null)
  const sending = useRef<SendAttempt | null>(null)
  const initialId = useRef(id)
  const [connecting, setConnecting] = useState(Boolean(id))
  const [blockingReconnect, setBlockingReconnect] = useState(false)
  const reconnecting = useRef<AbortController | null>(null)
  const stalledConnect = useRef(false)
  const [feedback, setFeedback] = useState("")
  const note = useRef<{ id: string; read: boolean } | null>(null)
  const turnGeneration = useRef(0)
  const submittingFeedback = useRef<number | null>(null)
  const promptingConnectionId = useRef<string | null>(null)
  const turnEnd = useRef<string | null>(null)
  const consumed = useRef(new Set<string>())
  const agentType = room.lead.agentType
  const agentLabel = getAgentLabel(agentType)
  const connectionError = t("Folder.chat.acpConnections.connectFailedTitle", {
    agent: agentLabel,
  })
  const connectionTimeout = t(
    "Folder.chat.acpConnections.backendErrors.initializeTimeout",
    { agent: agentLabel }
  )
  const loadError = conn?.loadError ?? null

  function reportError(cause?: unknown, connection = false) {
    const next =
      cause == null
        ? undefined
        : {
            message:
              localizeGroupChatBindingError(extractAppCommandError(cause), t) ??
              toErrorMessage(cause),
            connection,
          }
    updateRoomView(room.id, { error: next })
  }

  function readDraft(): GroupChatDraft {
    const saved = loadGroupChatDraft(key) ?? EMPTY_DRAFT
    return { ...saved, text: input.current?.value ?? saved.text }
  }

  function saveDraft(draft: GroupChatDraft) {
    saveGroupChatDraft(key, draft)
    setSelectedMemberIds(draft.selectedMemberIds)
  }

  function writeDraft(draft: GroupChatDraft) {
    if (input.current) input.current.value = draft.text
    saveDraft(draft)
  }

  function restoreDraft(draft: GroupChatDraft, version: number) {
    const session = roomSessions.get(room.id)
    if (session?.draftVersion !== version) return
    const saved = loadGroupChatDraft(key)
    if (
      !input.current?.value &&
      !saved?.text &&
      !saved?.selectedMemberIds.length
    )
      writeDraft(draft)
  }

  function recordDraft(draft: GroupChatDraft) {
    const session = getRoomSession(roomSessions, room.id)
    session.draftVersion += 1
    if (draft.selectedMemberIds !== selectedMemberIds) {
      // An explicit selection edit also revokes the old retry target.
      delete session.lastAttempt
    }
    if (ambiguousMention) setAmbiguousMention(false)
    saveDraft(draft)
  }

  function invalidatePreparation(restore: boolean) {
    const attempt = sending.current
    if (!attempt || attempt.turn) return
    getRoomSession(roomSessions, room.id).generation += 1
    attempt.controller.abort()
    if (restore)
      restoreDraft(attempt.preparation, attempt.preparation.draftVersion)
    attempt.release()
  }

  function connect(saved: Binding, force = false) {
    const current = store.getConnection(key)
    const sameTarget =
      current?.agentType === agentType &&
      current.workingDir === saved.cwd &&
      (!saved.sessionId || current.sessionId === saved.sessionId)
    const reconnectInfo = force ? actions.getReconnectInfo(key) : null
    if (
      (sameTarget || (!current && store.getConnectPending(key))) &&
      reconnectInfo?.workingDir === saved.cwd &&
      reconnectInfo.agentType === agentType
    ) {
      return actions.reconnect(key).then((reconnected) => {
        if (!reconnected) throw new Error(connectionError)
      })
    }
    return actions.connect(
      key,
      agentType,
      saved.cwd,
      (sameTarget ? current.sessionId : null) ?? saved.sessionId,
      saved.id
    )
  }

  function waitForConnection(
    saved: Binding,
    signal: AbortSignal,
    force = false,
    timeout?: string
  ) {
    const current = store.getConnection(key)
    const pending = store.getConnectPending(key)
    if (
      !force &&
      !pending &&
      isGroupChatConnectionReady(current, saved.cwd, agentType)
    )
      return Promise.resolve({ connection: current, waited: false })
    const bypassStalledPending = force && stalledConnect.current
    const join =
      !bypassStalledPending &&
      ((pending?.workingDir === saved.cwd && pending.agentType === agentType) ||
        (!force &&
          !connectionFailure(current) &&
          current?.agentType === agentType &&
          current.workingDir === saved.cwd &&
          (current.status === "connecting" || current.status === "connected")))
    if (bypassStalledPending) stalledConnect.current = false
    return waitForGroupChatConnection(
      store,
      key,
      saved.cwd,
      agentType,
      { failed: connectionError, timeout },
      join ? undefined : () => connect(saved, force || Boolean(current?.error)),
      signal
    ).then((ready) => {
      stalledConnect.current = false
      return { connection: ready, waited: true }
    })
  }

  async function reloadHistory(conversationId: number, signal?: AbortSignal) {
    await runtime.refetchDetail(conversationId, {
      preserveLive: true,
      reconcileGroupChat: true,
    })
    signal?.throwIfAborted()
    await runtime.loadOlderTurnsThrough(conversationId, 0)
  }

  async function recoverConnection(reload = false, force = true) {
    if (
      !id ||
      deleting ||
      isDeleting(room.id) ||
      roomSessions.get(room.id)?.rebinding ||
      sending.current ||
      reconnecting.current
    )
      return
    const controller = new AbortController()
    const { signal } = controller
    reconnecting.current = controller
    let timeoutMessage = t("Folder.workspaceContext.reloadRequestTimedOut")
    let handshakeTimedOut = false
    const timer = setTimeout(() => {
      if (timeoutMessage === connectionTimeout) handshakeTimedOut = true
      controller.abort(new Error(timeoutMessage))
    }, GROUP_CHAT_CONNECTION_TIMEOUT_MS)
    setConnecting(true)
    setBlockingReconnect(force)
    reportError()
    try {
      const session = getRoomSession(roomSessions, room.id)
      const refreshBinding = session.refreshBinding === true
      if (session.binding && !refreshBinding && !pendingTurns.has(room.id)) {
        const existing = await raceWithAbort(
          getExistingGroupChatBinding(room.id),
          signal
        )
        signal.throwIfAborted()
        if (!existing || !isSameBinding(session.binding, existing)) {
          await raceWithAbort(actions.disconnect(key), signal)
          signal.throwIfAborted()
          session.binding = existing ? fromRoomBinding(existing) : undefined
          onBound(existing?.room ?? { ...room, conversationId: null })
          if (!existing) return
        }
      }
      if (refreshBinding || !session.binding) {
        const binding = await raceWithAbort(
          loadBinding(id, room, signal),
          signal
        )
        signal.throwIfAborted()
        if (!binding) {
          session.binding = undefined
          onBound({ ...room, conversationId: null })
          return
        }
        if (binding.id !== id) onBound({ ...room, conversationId: binding.id })
        if (refreshBinding) session.binding = binding
        else session.binding ??= binding
      }
      const saved = session.binding
      if (!saved) return
      signal.throwIfAborted()
      if (reload) {
        actions.clearAcpLoadError(key)
        runtime.setAcpLoadError(id, null)
        await raceWithAbort(reloadHistory(id, signal), signal)
      }
      signal.throwIfAborted()
      const current = store.getConnection(key)
      if (
        !force &&
        !refreshBinding &&
        current?.status === "prompting" &&
        !connectionFailure(current) &&
        current.agentType === agentType &&
        current.workingDir === saved.cwd
      )
        return
      timeoutMessage = connectionTimeout
      await waitForConnection(saved, signal, force || refreshBinding)
      session.refreshBinding = false
    } catch (cause) {
      if (handshakeTimedOut) stalledConnect.current = true
      if (reconnecting.current === controller) {
        reportError(signal.aborted ? signal.reason : cause, true)
      }
    } finally {
      clearTimeout(timer)
      if (reconnecting.current === controller) {
        reconnecting.current = null
        setConnecting(false)
        setBlockingReconnect(false)
      }
    }
  }

  const resume = useEffectEvent(() => recoverConnection(false, false))
  const invalidateCurrentPreparation = useEffectEvent(invalidatePreparation)
  const stopBindingReconnect = useEffectEvent(() => {
    reconnecting.current?.abort()
    reconnecting.current = null
    stalledConnect.current = false
    setConnecting(false)
    setBlockingReconnect(false)
  })
  useEffect(() => {
    const session = getRoomSession(roomSessions, room.id)
    const invalidate = (restore: boolean) =>
      invalidateCurrentPreparation(restore)
    const stop = () => stopBindingReconnect()
    session.invalidatePreparation = invalidate
    session.stopReconnecting = stop
    if (initialId.current) void resume()
    return () => {
      reconnecting.current?.abort()
      reconnecting.current = null
      invalidate(true)
      if (session.invalidatePreparation === invalidate)
        delete session.invalidatePreparation
      if (session.stopReconnecting === stop) delete session.stopReconnecting
    }
  }, [key, room.id, roomSessions])

  const loadHistory = useEffectEvent((conversationId: number) => {
    void reloadHistory(conversationId)
  })

  useEffect(() => {
    if (id) return registerRuntimeConsumer(id)
  }, [id])

  useEffect(() => {
    if (active && id) runtime.setAcpLoadError(id, loadError)
  }, [active, id, loadError, runtime])

  useEffect(() => {
    actions.registerLiveSurfaceKeys(key, new Set([key]))
    return () => actions.registerLiveSurfaceKeys(key, new Set())
  }, [actions, key])

  function recordLive(turn: PendingTurn, live: LiveMessage | null | undefined) {
    if (
      !live ||
      live.id === turn.previousMessageId ||
      live.id === roomSessions.get(turn.roomId)?.settledLiveMessageId
    )
      return
    turn.liveMessage = live
    turn.hadOutput ||= hasRealAssistantOutput(live)
  }

  const mirrorLive = useEffectEvent((live: LiveMessage, isLive: boolean) => {
    const turn = pendingTurns.get(room.id)
    const session = roomSessions.get(room.id)
    if (live.id === session?.settledLiveMessageId) return
    const connectionId = store.getConnection(key)?.connectionId
    if (turn) {
      if (
        connectionId !== turn.connectionId ||
        live.id === turn.previousMessageId
      )
        return
      recordLive(turn, live)
    } else if (
      turnEnd.current &&
      promptingConnectionId.current === connectionId
    ) {
      // An error can settle the turn before ACP leaves prompting.
      return
    }
    const conversationId = turn?.conversationId ?? session?.binding?.id ?? id
    if (conversationId && (isLive || turn?.liveMessage === live)) {
      runtime.setLiveMessage(conversationId, live, isLive)
    }
  })
  useEffect(
    () =>
      actions.registerLiveMessageSink(
        key,
        (live, isLive) => mirrorLive(live, isLive),
        { handlesTurnComplete: true }
      ),
    [actions, key]
  )

  function resetTurnFeedback() {
    turnGeneration.current += 1
    turnEnd.current = null
    note.current = null
    consumed.current.clear()
    setFeedback("")
  }

  function updateFeedback(read: boolean) {
    if (!turnEnd.current) {
      setFeedback(
        t(read ? "LiveFeedback.delivered" : "GroupChat.feedbackQueued")
      )
    } else if (read && turnEnd.current === "end_turn") {
      setFeedback(t("GroupChat.converged"))
    } else {
      setFeedback(
        t(read ? "LiveFeedback.turnEnded" : "LiveFeedback.turnEndedUnread")
      )
    }
  }

  function reportTurnEnd(stopReason: string) {
    turnEnd.current = stopReason
    setRevision((n) => n + 1)
    if (note.current) updateFeedback(note.current.read)
  }

  function completeTurn(
    conversationId: number,
    live?: LiveMessage,
    stopReason?: string
  ) {
    const current = getRuntimeSession(conversationId)
    if (current && hasUnsettledTurn(current)) {
      const liveId = (live ?? current.liveMessage)?.id
      if (liveId)
        getRoomSession(roomSessions, room.id).settledLiveMessageId = liveId
      runtime.completeTurn(conversationId, live, {
        reconcileGroupChat:
          stopReason === "end_turn" || stopReason === "unseen",
        groupChatUnseen: stopReason === "unseen",
      })
    }
    runtime.syncTurnMetadata(conversationId)
  }

  function settleTurn(
    turn: PendingTurn,
    stopReason: string,
    settlement: TurnSettlement,
    error?: RoomError
  ) {
    if (pendingTurns.get(turn.roomId) !== turn) return
    pendingTurns.delete(turn.roomId)
    const session = getRoomSession(roomSessions, turn.roomId)
    const runtimeSession = getRuntimeSession(turn.conversationId)
    const currentLive = runtimeSession?.liveMessage
    const settledLive =
      turn.liveMessage ??
      (runtimeSession?.activeTurnToken === turn.token ? currentLive : undefined)
    if (settledLive) session.settledLiveMessageId = settledLive.id
    if (settlement === "live") {
      completeTurn(turn.conversationId, settledLive ?? undefined, stopReason)
    } else {
      // Once history contains the reply, publishing the optimistic prompt
      // as a local turn would duplicate its persisted copy.
      if (currentLive && currentLive.id === settledLive?.id)
        runtime.setLiveMessage(turn.conversationId, null)
      if (hasOptimisticTurn(turn))
        runtime.removeOptimisticTurn(turn.conversationId, turn.token)
    }
    if (settlement === "rollback") {
      const binding = session.binding
      if (binding?.id === turn.conversationId) {
        binding.first = turn.first
      }
      restoreDraft(turn, turn.draftVersion)
    }
    reportTurnEnd(stopReason)
    updateRoomView(turn.roomId, {
      pending: false,
      receiptUncertain: false,
      error,
    })
    const attempt = sending.current
    if (attempt?.turn === turn) attempt.release()
  }

  const settleCurrentTurn = useEffectEvent(settleTurn)
  useEffect(() => {
    const session = getRoomSession(roomSessions, room.id)
    // A send can reject after its workspace was replaced. Settle it through
    // the workspace that now owns the composer, if it has mounted again.
    const settle: NonNullable<RoomSession["settlePendingTurn"]> = (
      turn,
      reason,
      settlement,
      error
    ) => settleCurrentTurn(turn, reason, settlement, error)
    session.settlePendingTurn = settle
    return () => {
      if (session.settlePendingTurn === settle) delete session.settlePendingTurn
    }
  }, [roomSessions, room.id])

  async function checkSendReceipt(turn: PendingTurn) {
    if (pendingTurns.get(turn.roomId) !== turn) return
    const check = (turn.receiptCheck ?? 0) + 1
    turn.receiptCheck = check
    const receipt = await getGroupChatSendReceipt(
      turn.roomId,
      turn.token
    ).catch(() => null)
    if (pendingTurns.get(turn.roomId) !== turn || turn.receiptCheck !== check)
      return

    const settle =
      roomSessions.get(turn.roomId)?.settlePendingTurn ?? settleTurn
    const completion = turn.completion
    const status =
      receipt?.conversationId === turn.conversationId &&
      receipt.connectionId === turn.connectionId
        ? receipt.status
        : null
    if (status === "not_sent" || status === "rejected") {
      const error = completion?.error ?? turn.dispatchError
      settle(turn, completion?.reason ?? "rejected", "rollback", {
        message:
          receipt?.message ||
          error?.message ||
          t(
            status === "rejected"
              ? "GroupChat.sendRejected"
              : "LiveFeedback.submitFailed"
          ),
        connection: error?.connection,
      })
      return
    }
    if (status === "received" && completion) {
      settle(
        turn,
        completion.reason,
        hasOptimisticTurn(turn) ? "live" : "persisted",
        completion.error
      )
      return
    }
    if (status === "received") {
      if (turn.dispatchError) {
        delete turn.dispatchError
        updateRoomView(turn.roomId, {
          receiptUncertain: false,
          error: undefined,
        })
      }
      return
    }
    if (
      status === "delivery_unknown" ||
      (status === "attempted" && completion?.reason === "cancelled")
    ) {
      const session = getRoomSession(roomSessions, turn.roomId)
      session.lastAttempt = undefined
      settle(
        turn,
        completion?.reason === "cancelled" ? "cancelled" : "unseen",
        "live",
        {
          message: t("GroupChat.sendDeliveryUnknown"),
        }
      )
      return
    }
    if (completion || turn.dispatchError) {
      // A lost response to acp_prompt can mean the command is already queued.
      // Leave the turn tracked so a later lookup can still restore its draft.
      updateRoomView(turn.roomId, {
        receiptUncertain: true,
        error: { message: t("GroupChat.sendDeliveryUnknown") },
      })
    }
  }

  async function reconcilePendingHistory(
    turn: PendingTurn,
    watch: ConnectionWatch,
    settleFromConnection: () => void
  ) {
    const { conversationId } = turn
    const { signal } = watch
    try {
      await raceWithAbort(
        runtime.refetchDetail(conversationId, {
          preserveLive: true,
          reconcileGroupChat: true,
          recoverGroupChatTurnId: turn.token,
        }),
        signal
      )
    } catch (cause) {
      if (!signal.aborted && pendingTurns.get(turn.roomId) === turn)
        reportError(cause)
    } finally {
      if (watch.reconciling === turn) watch.reconciling = undefined
    }
    if (signal.aborted) return
    if (pendingTurns.get(turn.roomId) === turn) {
      const current = store.getConnection(key)
      const stillPrompting =
        current?.connectionId === turn.connectionId &&
        current.status === "prompting" &&
        !connectionFailure(current)
      if (!hasOptimisticTurn(turn)) {
        settleTurn(turn, "end_turn", "persisted")
      } else if (!stillPrompting) {
        settleFromConnection()
      }
    }
    if (active) void runtime.loadOlderTurnsThrough(conversationId, 0)
  }

  async function reconcileRuntime(conversationId: number, signal: AbortSignal) {
    const session = getRuntimeSession(conversationId)
    if (!session || !hasUnsettledTurn(session)) return
    // The runtime is shared with conversation tabs. Roll back only optimistic
    // messages that the group chat admitted.
    if (
      session.optimisticTurns.some(
        ({ id }) => !id.startsWith(GROUP_CHAT_TURN_PREFIX)
      )
    )
      return
    if (hasRealAssistantOutput(session.liveMessage)) {
      completeTurn(conversationId, undefined, "unseen")
      return
    }
    const last = session.optimisticTurns[session.optimisticTurns.length - 1]
    if (last) {
      const receipt = await getGroupChatSendReceipt(room.id, last.id).catch(
        () => null
      )
      if (
        signal.aborted ||
        pendingTurns.has(room.id) ||
        !getRuntimeSession(conversationId)?.optimisticTurns.some(
          ({ id }) => id === last.id
        )
      )
        return
      const status =
        receipt?.conversationId === conversationId ? receipt.status : null
      if (status !== "not_sent" && status !== "rejected") {
        completeTurn(conversationId, undefined, "unseen")
        if (status !== "received")
          reportError(t("GroupChat.sendDeliveryUnknown"))
        return
      }
    }
    for (const turn of session.optimisticTurns)
      runtime.removeOptimisticTurn(conversationId, turn.id)
    runtime.setLiveMessage(conversationId, null)
    runtime.setSyncState(conversationId, "idle")
  }

  function inspectConnection(watch: ConnectionWatch, initial = false) {
    const current = store.getConnection(key)
    const roomSession = roomSessions.get(room.id)
    const binding = roomSession?.binding
    if (
      binding &&
      !roomSession?.refreshBinding &&
      current?.sessionId &&
      current.agentType === agentType &&
      current.workingDir === binding.cwd
    ) {
      binding.sessionId = current.sessionId
    }
    const turn = pendingTurns.get(room.id)
    const prompting =
      current?.status === "prompting" ? current.connectionId : null
    if (!turn && prompting && prompting !== promptingConnectionId.current) {
      resetTurnFeedback()
    }
    promptingConnectionId.current = prompting
    if (!turn) {
      if (initial && id && (!prompting || connectionFailure(current))) {
        void reconcileRuntime(id, watch.signal)
      }
      return
    }
    const matching =
      current?.connectionId === turn.connectionId ? current : undefined
    if (initial && !hasOptimisticTurn(turn)) {
      queueMicrotask(() => {
        if (!watch.signal.aborted) settleTurn(turn, "end_turn", "persisted")
      })
      return
    }
    if (matching?.status === "prompting") {
      turn.sawPrompting = true
    }
    const session = getRuntimeSession(turn.conversationId)
    if (!turn.liveMessage && session?.activeTurnToken === turn.token)
      recordLive(turn, session.liveMessage)
    recordLive(turn, matching?.liveMessage)
    const failure = connectionFailure(matching)
    const explicitFailure = matching?.status === "error" || Boolean(failure)
    const lost = !matching || matching.status === "disconnected"
    const connected = matching?.status === "connected"
    if (!explicitFailure) {
      // Reconnecting can publish a replacement before the read returns.
      if (watch.reconciling === turn) return
      if (initial && (lost || connected)) {
        watch.reconciling = turn
        void reconcilePendingHistory(turn, watch, () =>
          inspectConnection(watch)
        )
        return
      }
    }
    const failed = lost || explicitFailure
    const ended =
      connected &&
      (turn.acknowledged || turn.sawPrompting || turn.liveMessage != null)
    if (!failed && !ended) return
    // The ACP reducer publishes the store update before fanning out the
    // envelope. Give a turn_complete from that dispatch first refusal.
    queueMicrotask(() => {
      if (watch.signal.aborted) return
      if (!hasOptimisticTurn(turn)) {
        settleTurn(turn, "end_turn", "persisted")
        return
      }
      if (turn.completion && !initial) return
      turn.completion ??= {
        reason: "unseen",
        error: explicitFailure
          ? { message: failure || connectionError, connection: true }
          : undefined,
      }
      void checkSendReceipt(turn)
    })
  }
  const watchConnection = useEffectEvent(inspectConnection)
  useEffect(() => {
    const controller = new AbortController()
    const watch: ConnectionWatch = { signal: controller.signal }
    const unsubscribe = store.subscribeKey(key, () => {
      watchConnection(watch)
    })
    watchConnection(watch, true)
    if (active && id && !watch.reconciling) loadHistory(id)
    return () => {
      controller.abort()
      unsubscribe()
    }
  }, [store, key, active, id, historyRetry])

  useAcpEvent((event) => {
    const current = store.getConnection(key)
    const turn = pendingTurns.get(room.id)
    if (event.connection_id !== (turn?.connectionId ?? current?.connectionId))
      return
    if (
      turn &&
      event.type === "user_message" &&
      event.message_id === turn.token
    )
      turn.acknowledged = true
    if (event.type === "feedback_consumed") {
      for (const item of event.ids) consumed.current.add(item)
      if (note.current && consumed.current.has(note.current.id)) {
        note.current = { ...note.current, read: true }
        updateFeedback(true)
      }
    }
    if (event.type === "turn_complete" && !turnEnd.current) {
      const stopReason =
        event.stop_reason === "end_turn" &&
        latestActiveTerminalFailure(current?.sessionFailures ?? [])
          ? "error"
          : event.stop_reason
      if (turn) {
        if (current?.connectionId === turn.connectionId)
          recordLive(turn, current.liveMessage)
        // A cancel can emit a second completion after the next send queues.
        if (
          stopReason === "cancelled" &&
          !turn.acknowledged &&
          !turn.sawPrompting &&
          !turn.hadOutput
        )
          return
        turn.completion = {
          reason: stopReason,
          error:
            stopReason === "auth_required"
              ? {
                  message:
                    current?.error ||
                    t(
                      "Folder.chat.acpConnections.backendErrors.turnFailedAuthRequired",
                      {
                        agent: agentLabel,
                      }
                    ),
                  connection: true,
                }
              : undefined,
        }
        void checkSendReceipt(turn)
      } else {
        const conversationId = roomSessions.get(room.id)?.binding?.id ?? id
        if (conversationId) completeTurn(conversationId, undefined, stopReason)
        reportTurnEnd(stopReason)
      }
      if (stopReason === "auth_required") {
        reportError(
          current?.error ||
            t(
              "Folder.chat.acpConnections.backendErrors.turnFailedAuthRequired",
              { agent: agentLabel }
            ),
          true
        )
      }
    }
    if (event.type === "error" && event.code === "agent_auth_required")
      reportError(current?.error || event.message, true)
  })
  async function converge() {
    const generation = turnGeneration.current
    if (
      !conn ||
      !sessionFeedback.canSubmit ||
      store.getConnection(key)?.connectionId !== conn.connectionId ||
      submittingFeedback.current === generation ||
      note.current
    )
      return
    submittingFeedback.current = generation
    try {
      const item = await sessionFeedback.steer(buildConvergeNowFeedback(room))
      if (turnGeneration.current !== generation) return
      const read = item.status === "delivered" || consumed.current.has(item.id)
      note.current = { id: item.id, read }
      updateFeedback(read)
    } catch (e) {
      if (turnGeneration.current === generation) reportError(e)
    } finally {
      if (submittingFeedback.current === generation)
        submittingFeedback.current = null
    }
  }
  async function send(draft: GroupChatDraft) {
    const query = draft.text.trim()
    const current = store.getConnection(key)
    if (
      !query ||
      deleting ||
      isDeleting(room.id) ||
      roomSessions.get(room.id)?.rebinding ||
      sending.current ||
      pendingTurns.has(room.id) ||
      blockingReconnect ||
      current?.loadError ||
      (current?.status === "prompting" && !connectionFailure(current))
    )
      return
    if (
      draft.selectedMemberIds.some(
        (id) => !room.members.some((member) => member.id === id)
      )
    ) {
      reportError(t("GroupChat.mentionMembersRemoved"))
      return
    }
    reconnecting.current?.abort()
    reconnecting.current = null
    setConnecting(false)
    const session = getRoomSession(roomSessions, room.id)
    const controller = new AbortController()
    const { signal } = controller
    const preparation: LocalPendingTurn = {
      clientMessageId: GROUP_CHAT_TURN_PREFIX + randomUUID(),
      roomId: room.id,
      generation: ++session.generation,
      draftVersion: session.draftVersion,
      text: draft.text,
      selectedMemberIds: draft.selectedMemberIds,
      phase: "binding",
    }
    const attempt: SendAttempt = {
      controller,
      preparation,
      release: releaseSend,
    }
    function releaseSend() {
      if (sending.current !== attempt) return
      sending.current = null
      setLocalPendingTurn(null)
    }
    function confirmPreparation() {
      signal.throwIfAborted()
      if (
        roomSessions.get(preparation.roomId) !== session ||
        session.generation !== preparation.generation ||
        sending.current !== attempt ||
        isDeleting(preparation.roomId) ||
        session.rebinding
      )
        throw new Error(t("LiveFeedback.submitFailed"))
    }
    sending.current = attempt
    setLocalPendingTurn(preparation)
    setAmbiguousMention(false)
    reportError()
    session.lastAttempt = draft
    const currentDraft = readDraft()
    if (
      currentDraft.text === draft.text &&
      currentDraft.selectedMemberIds.length ===
        draft.selectedMemberIds.length &&
      currentDraft.selectedMemberIds.every(
        (id, index) => id === draft.selectedMemberIds[index]
      )
    )
      writeDraft(EMPTY_DRAFT)
    const bindingTimer = setTimeout(() => {
      controller.abort(
        new Error(t("Folder.workspaceContext.reloadRequestTimedOut"))
      )
    }, GROUP_CHAT_CONNECTION_TIMEOUT_MS)
    let connectingForSend = false
    try {
      const refreshBinding = session.refreshBinding === true
      let b = refreshBinding ? undefined : session.binding
      let promptRoom = room
      let rosterRoom = room
      if (id) {
        // Relocating a project keeps the conversation ID. Check its current
        // binding even if this window has no connection on that conversation.
        const existing = await raceWithAbort(
          getExistingGroupChatBinding(room.id),
          signal
        )
        confirmPreparation()
        rosterRoom = existing?.room ?? room
        const changed = existing
          ? b
            ? !isSameBinding(b, existing)
            : existing.conversationId !== id ||
              (existing.room.bindingRev ?? "0") !== (room.bindingRev ?? "0")
          : true
        if (changed) {
          if (store.getConnection(key) || store.getConnectPending(key)) {
            await raceWithAbort(actions.disconnect(key), signal)
            confirmPreparation()
          }
          b = existing ? fromRoomBinding(existing) : undefined
          promptRoom = existing?.room ?? room
          onBound({ ...promptRoom, conversationId: b?.id ?? null })
        } else if (existing && (!b || !current)) {
          const loaded = await raceWithAbort(
            loadBinding(id, room, signal),
            signal
          )
          confirmPreparation()
          b =
            loaded && isSameBinding(loaded, existing)
              ? loaded
              : fromRoomBinding(existing)
        }
      }
      if (!b) {
        const result = await raceWithAbort(
          ensureGroupChatBinding(room.id),
          signal
        )
        confirmPreparation()
        b = fromRoomBinding(result)
        promptRoom = result.room
        rosterRoom = result.room
        onBound(result.room)
      }
      const saved = b
      if (saved.id <= 0) throw new Error(t("LiveFeedback.submitFailed"))
      session.binding = saved
      confirmPreparation()
      clearTimeout(bindingTimer)
      connectingForSend = true
      setLocalPendingTurn({ ...preparation, phase: "connecting" })
      const { connection: ready, waited } = await waitForConnection(
        saved,
        signal,
        refreshBinding || stalledConnect.current,
        connectionTimeout
      )
      confirmPreparation()
      if (waited && !draft.selectedMemberIds.length && query.includes("@")) {
        const existing = await raceWithAbort(
          getExistingGroupChatBinding(room.id),
          signal
        )
        confirmPreparation()
        if (!existing) throw new Error(t("LiveFeedback.submitFailed"))
        rosterRoom = existing.room
      }
      const latest = store.getConnection(key)
      if (
        latest?.connectionId !== ready.connectionId ||
        !isGroupChatConnectionReady(latest, saved.cwd, agentType)
      )
        throw new Error(latest?.loadError || latest?.error || connectionError)
      session.refreshBinding = false
      connectingForSend = false
      // Bare names use the latest roster. The server validates explicit IDs.
      const { memberIds, ambiguous } = resolveGroupChatMentions(
        query,
        rosterRoom.members,
        draft.selectedMemberIds,
        rosterRoom.lead.name
      )
      setAmbiguousMention(ambiguous)
      if (ambiguous && rosterRoom !== room)
        void refreshRoomMembers(room.id, rosterRoom)
      const internalContext = buildGroupChatInternalContext(
        { ...promptRoom, members: rosterRoom.members },
        { isFirstTurn: saved.first, mentionMemberIds: memberIds }
      )
      const token = preparation.clientMessageId
      const blocks = [{ type: "text" as const, text: query }]
      const history = getRuntimeSession(saved.id)?.detail ?? null
      const turn: PendingTurn = {
        ...draft,
        draftVersion: preparation.draftVersion,
        roomId: room.id,
        conversationId: saved.id,
        connectionId: latest.connectionId,
        token,
        first: saved.first,
        acknowledged: false,
        sawPrompting: false,
        hadOutput: false,
        historyTurnCount: Math.max(
          saved.historyTurnCount,
          turnsTotalOf(history)
        ),
        previousMessageId: latest.liveMessage?.id,
      }
      pendingTurns.set(room.id, turn)
      attempt.turn = turn
      updateRoomView(room.id, { pending: true })
      saved.first = false
      saved.sessionId = latest.sessionId ?? saved.sessionId
      resetTurnFeedback()
      // The runtime store notifies useSyncExternalStore synchronously. Flush the
      // local removal and that store update as one render before dispatching.
      flushSync(() => {
        setMember(null)
        setLocalPendingTurn(null)
        runtime.appendOptimisticTurn(
          saved.id,
          {
            id: token,
            role: "user",
            timestamp: new Date().toISOString(),
            blocks,
          },
          token,
          turn.historyTurnCount
        )
      })
      const admitted = await actions.sendPrompt(key, blocks, {
        folderId: saved.folderId,
        conversationId: saved.id,
        clientMessageId: token,
        expectedConnectionId: latest.connectionId,
        internalContext,
        groupChatContext: {
          roomId: room.id,
          taskContent: query,
          expectedBindingRev: saved.bindingRev,
          ...(memberIds.length > 0 ? { mentionMemberIds: memberIds } : {}),
        },
        trackTodoGoal: false,
      })
      if (admitted || wasPromptAccepted(turn)) {
        void checkSendReceipt(turn)
      } else {
        const settle = session.settlePendingTurn ?? settleTurn
        settle(turn, "error", "rollback", {
          message: t("LiveFeedback.submitFailed"),
        })
      }
    } catch (cause) {
      const turn = attempt.turn
      if (turn) {
        const commandError = extractAppCommandError(cause)
        const code = commandError?.code
        const bindingError = localizeGroupChatBindingError(commandError, t)
        const invalidMention =
          code === "invalid_input" &&
          commandError?.i18n_key === "GroupChat.mentionMembersRemoved"
        if (
          (invalidMention ||
            bindingError ||
            code === "group_chat_not_sent" ||
            code === "group_chat_session_changed" ||
            code === "room_deleting" ||
            code === "room_lock_timeout") &&
          !wasPromptAccepted(turn)
        ) {
          if (
            code === "group_chat_session_changed" ||
            code === "binding_rev_conflict"
          )
            session.refreshBinding = true
          const settle = session.settlePendingTurn ?? settleTurn
          settle(turn, "rejected", "rollback", {
            message: invalidMention
              ? t("GroupChat.mentionMembersRemoved")
              : (bindingError ?? toErrorMessage(cause)),
          })
          if (invalidMention) void refreshRoomMembers(room.id).catch(() => {})
          return
        }
        turn.dispatchError = {
          message: toErrorMessage(cause),
          connection: connectingForSend,
        }
        void checkSendReceipt(turn)
      } else if (sending.current === attempt) {
        if (connectingForSend && toErrorMessage(cause) === connectionTimeout)
          stalledConnect.current = true
        reportError(cause, connectingForSend)
        invalidatePreparation(true)
      }
    } finally {
      clearTimeout(bindingTimer)
      releaseSend()
    }
  }

  function openAgentSettings() {
    void openSettingsWindow("agents", { agentType }).catch(reportError)
  }

  const handleSessionFailure = useEffectEvent(
    (action: SessionFailureAction) => {
      if (action === "login") openAgentSettings()
      if (action === "retry") {
        const lastAttempt = roomSessions.get(room.id)?.lastAttempt
        if (lastAttempt) void send(lastAttempt)
        else reportError(t("Folder.chat.sessionFailure.retryUnavailable"))
      }
    }
  )
  const canRecoverSession = active && !!conn && !conn.isViewer
  useEffect(() => {
    if (!canRecoverSession) return
    return actions.registerSessionFailureActions(
      key,
      (action) => handleSessionFailure(action),
      ["login", "retry"]
    )
  }, [actions, canRecoverSession, key])

  const prompts = blockingPrompts(conn)
  function openFile(path: string) {
    setWiki(true)
    setTab("wiki")
    setFile(path)
  }
  if (!active) return null
  return (
    <div className="relative flex min-w-0 flex-1">
      <main className="flex min-w-0 flex-1 flex-col">
        <header className="flex flex-wrap items-center justify-between gap-2 border-b p-3">
          <div className="min-w-0">
            <Badge variant="outline">{t(`GroupChat.${room.mode}`)}</Badge>
            <h2 className="truncate text-lg font-semibold">{room.title}</h2>
            <p
              className="truncate text-xs text-muted-foreground"
              title={room.workspacePath ?? undefined}
            >
              {room.mode === "group"
                ? "DelegationBroker"
                : resolveEffectiveSinglePolicy(room)}{" "}
              · {room.workspacePath ?? t("SystemSettings.none")}
            </p>
          </div>
          <div className="flex flex-wrap gap-1">
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={Boolean(deleting || view?.saving)}
              onClick={() => setProjectFolderOpen(true)}
            >
              <FolderOpen />
              {t("GroupChat.workspace")}
            </Button>
            {running && sessionFeedback.canSubmit && (
              <Button
                variant="secondary"
                size="sm"
                disabled={Boolean(feedback)}
                onClick={converge}
              >
                {t("GroupChat.convergeNow")}
              </Button>
            )}
            {running && (
              <Button
                variant="outline"
                size="sm"
                onClick={() => void actions.cancel(key).catch(reportError)}
              >
                {t("Folder.chat.asyncTasks.stop")}
              </Button>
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
        {view?.rebindCommitted && (
          <p role="status" className="px-4 py-1 text-xs text-muted-foreground">
            {t("GroupChat.rebindCommitted")}
          </p>
        )}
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
                connStatus={
                  conn?.status === "prompting" && !running
                    ? "error"
                    : conn?.status
                }
                detailLoading={loading}
                detailError={detailError}
                acpLoadError={loadError}
                onReload={() => {
                  if (loadError) void recoverConnection(true)
                  else if (pendingTurns.has(room.id))
                    setHistoryRetry((attempt) => attempt + 1)
                  else void reloadHistory(id)
                }}
              />
            )}
          </div>
        )}
        {localPendingTurn && (
          <div className="space-y-1 px-4 pb-3">
            <div className="ml-auto w-fit max-w-[85%] rounded-2xl bg-muted px-4 py-2 text-sm break-words whitespace-pre-wrap">
              {localPendingTurn.text.trim()}
            </div>
            <div className="flex items-center justify-end gap-2">
              <span role="status" className="text-xs text-muted-foreground">
                {t(
                  `GroupChat.${localPendingTurn.phase === "binding" ? "preparingMessage" : "connectingMessage"}`
                )}
              </span>
              <Button
                type="button"
                size="xs"
                variant="ghost"
                onClick={() => invalidatePreparation(true)}
              >
                {t("LiveFeedback.cancel")}
              </Button>
            </div>
          </div>
        )}
        {deleting && (
          <p role="status" className="px-4 text-xs text-muted-foreground">
            {t("GroupChat.deletingRoom")}
          </p>
        )}
        {loadError && (
          <div className="px-3 py-2">
            <ComposerLoadErrorBanner
              message={loadError}
              recoveryCommand={conn?.loadErrorCommand}
              reloading={connecting || loading}
              onReload={() => void recoverConnection(true)}
            />
          </div>
        )}
        {workBuddyDesktopRequired && (
          <div className="px-3 py-2">
            <WorkBuddyDesktopRequiredBanner />
          </div>
        )}
        {error &&
          error.message !== loadError &&
          !(workBuddyDesktopRequired && error.connection) && (
            <div
              role="alert"
              className="flex flex-wrap items-center gap-2 px-4 text-sm text-destructive"
            >
              <span>{error.message}</span>
              {error.connection && (
                <Button size="xs" variant="outline" onClick={openAgentSettings}>
                  {t("Folder.chat.acpConnections.actions.openAgentsSettings")}
                </Button>
              )}
              {view?.receiptUncertain && (
                <Button
                  size="xs"
                  variant="outline"
                  onClick={() => {
                    const turn = pendingTurns.get(room.id)
                    if (turn) void checkSendReceipt(turn)
                  }}
                >
                  {t("GroupChat.checkSendReceipt")}
                </Button>
              )}
            </div>
          )}
        <GroupChatComposer
          room={room}
          ref={input}
          draftKey={key}
          selectedMemberIds={selectedMemberIds}
          ambiguous={ambiguousMention}
          disabled={
            Boolean(deleting) ||
            rebinding ||
            Boolean(localPendingTurn) ||
            blockingReconnect ||
            Boolean(view?.pending) ||
            pendingTurns.has(room.id) ||
            running ||
            Boolean(loadError)
          }
          preparing={!!localPendingTurn && !deleting}
          onDraftChange={recordDraft}
          send={send}
          connectionStatus={
            <ComposerConnectionStatus
              tabId={key}
              localError={error?.connection ? error.message : undefined}
              onReconnect={
                id
                  ? () => recoverConnection(Boolean(loadError) || loading)
                  : undefined
              }
            />
          }
        />
        <ComposerStatusStrips
          status={
            conn?.status === "prompting" && !running
              ? "error"
              : (conn?.status ?? null)
          }
          claudeApiRetry={running ? (conn?.claudeApiRetry ?? null) : null}
          sessionFailures={conn?.sessionFailures}
          onSessionFailureDismiss={(ids) =>
            actions.dismissSessionFailures(key, ids)
          }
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
          savingRoom={view?.saving === true}
          onSaveRoom={onSaveRoom}
          onOpenProjectFolder={
            deleting ? undefined : () => setProjectFolderOpen(true)
          }
        />
      )}
      {projectFolderOpen && (
        <RebindFolderDialog
          currentPath={room.workspacePath}
          busy={rebinding}
          onClose={() => setProjectFolderOpen(false)}
          onRebind={onRebindRoom}
        />
      )}
    </div>
  )
}
