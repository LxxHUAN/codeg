"use client"

import {
  useCallback,
  useEffect,
  useEffectEvent,
  useRef,
  useState,
  useSyncExternalStore,
} from "react"
import { useTranslations } from "next-intl"
import { Plus, Trash2 } from "lucide-react"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  groupChatDeleteRoom,
  groupChatListRooms,
  groupChatRebindFolder,
  groupChatUpdateRoom,
} from "@/lib/api"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import { normalizeSlashPath } from "@/lib/file-path-display"
import { clearMessageInputDraft } from "@/lib/message-input-draft"
import { onTransportReady, subscribe } from "@/lib/platform"
import {
  getActiveTransportGeneration,
  getTransport,
  onActiveTransportChange,
} from "@/lib/transport"
import type {
  GroupChatFolderTarget,
  GroupChatRoom,
  UpdateGroupChatRoomRequest,
} from "@/lib/types"
import { randomUUID } from "@/lib/utils"
import {
  clearGroupChatFocus,
  peekGroupChatFocus,
  subscribeTurnFocus,
  type GroupChatFocus,
} from "@/lib/workbench-focus"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { CreateGroupDialog } from "./create-group-dialog"
import { getGroupChatScope } from "./group-chat-submissions"
import {
  GroupChatWorkspace,
  groupChatDraftKey,
  type GroupChatRoomView,
} from "./group-chat-workspace"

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

function newerRoom(local: GroupChatRoom | undefined, incoming: GroupChatRoom) {
  if (!local) return incoming
  const bindingChange = BigInt(incoming.bindingRev) - BigInt(local.bindingRev)
  return bindingChange < 0n ||
    (bindingChange === 0n &&
      incoming.updatedAt.replace(/Z$/, "") < local.updatedAt.replace(/Z$/, ""))
    ? { ...local, deleting: incoming.deleting }
    : incoming
}

export function GroupChatPage() {
  const generation = useSyncExternalStore(
    onActiveTransportChange,
    getActiveTransportGeneration,
    () => 0
  )
  return <GroupChatPageContent key={generation} generation={generation} />
}

function GroupChatPageContent({ generation }: { generation: number }) {
  const t = useTranslations()
  const scope = getGroupChatScope(getTransport())
  const { deletingRooms, rebindRequests } = scope
  const [rooms, setRooms] = useState<GroupChatRoom[]>([])
  const requestedFocus = useSyncExternalStore(
    subscribeTurnFocus,
    peekGroupChatFocus,
    () => null
  )
  const [appliedFocus, setAppliedFocus] = useState<GroupChatFocus | null>(null)
  const [selected, setSelected] = useState("")
  if (
    requestedFocus &&
    requestedFocus !== appliedFocus &&
    (requestedFocus.generation == null ||
      requestedFocus.generation === generation)
  ) {
    setAppliedFocus(requestedFocus)
    setSelected(requestedFocus.roomId)
  }
  useEffect(() => clearGroupChatFocus(requestedFocus), [requestedFocus])
  const [deleting, setDeleting] = useState<GroupChatRoom | null>(null)
  const [creating, setCreating] = useState(false)
  const [error, setError] = useState("")
  const [loading, setLoading] = useState(true)
  const [locked, setLocked] = useState(false)
  const [attempt, setAttempt] = useState(0)
  const [roomViews, setRoomViews] = useState<Record<string, GroupChatRoomView>>(
    {}
  )
  const savingRooms = useRef(new Set<string>())
  const timelineBindingRevs = useRef(new Map<string, string>())
  const source =
    appliedFocus?.roomId === selected ? appliedFocus.source : undefined
  const room =
    rooms.find((candidate) => candidate.id === selected) ??
    (source ? undefined : rooms[0])

  const updateRoomView = useCallback(
    (roomId: string, patch: GroupChatRoomView) => {
      setRoomViews((current) => ({
        ...current,
        [roomId]: { ...current[roomId], ...patch },
      }))
    },
    []
  )

  function cleanupDeletedRoom(id: string) {
    deletingRooms.delete(id)
    rebindRequests.delete(id)
    scope.setSubmission(id, undefined)
    clearMessageInputDraft(groupChatDraftKey(id))
    setRoomViews((current) => {
      const next = { ...current }
      delete next[id]
      return next
    })
  }

  const mergeRooms = useEffectEvent(
    (
      list: GroupChatRoom[],
      observedBindingRevs: ReadonlyMap<string, string>
    ) => {
      for (const id of deletingRooms)
        if (!list.some((candidate) => candidate.id === id))
          cleanupDeletedRoom(id)
      for (const incoming of list) {
        const local = rooms.find((candidate) => candidate.id === incoming.id)
        const view = roomViews[incoming.id]
        if (
          local &&
          view?.rebindCommitted &&
          (observedBindingRevs.get(incoming.id) === incoming.bindingRev ||
            BigInt(incoming.bindingRev) >= BigInt(local.bindingRev))
        ) {
          if (!view.rebinding) rebindRequests.delete(incoming.id)
          updateRoomView(incoming.id, { rebindCommitted: false })
        }
      }
      setRooms((previous) =>
        list.map((incoming) => {
          // A timeline reset can confirm a restored revision below the local one.
          if (observedBindingRevs.get(incoming.id) === incoming.bindingRev)
            return incoming
          return newerRoom(
            previous.find((candidate) => candidate.id === incoming.id),
            incoming
          )
        })
      )
    }
  )

  const refreshRooms = useCallback(() => setAttempt((value) => value + 1), [])
  function refreshTimelineRoom(id: string, bindingRev?: string) {
    if (bindingRev !== undefined)
      timelineBindingRevs.current.set(id, bindingRev)
    refreshRooms()
  }

  useEffect(() => {
    let disposed = false
    let release: (() => void) | undefined
    const refreshVisible = () => {
      if (!document.hidden) refreshRooms()
    }
    void subscribe<null>("group-chat://rooms-changed", refreshVisible)
      .then((stop) => {
        if (disposed) stop()
        else release = stop
      })
      .catch(() => {})
    const ready = onTransportReady(refreshVisible)
    document.addEventListener("visibilitychange", refreshVisible)
    window.addEventListener("focus", refreshVisible)
    return () => {
      disposed = true
      release?.()
      ready?.()
      document.removeEventListener("visibilitychange", refreshVisible)
      window.removeEventListener("focus", refreshVisible)
    }
  }, [refreshRooms])

  useEffect(() => {
    let active = true
    const observedBindingRevs = new Map(timelineBindingRevs.current)
    let retry: ReturnType<typeof setTimeout> | undefined
    const cancelHiddenRetry = () => {
      if (document.hidden) clearTimeout(retry)
    }
    document.addEventListener("visibilitychange", cancelHiddenRetry)
    void groupChatListRooms()
      .then((list) => {
        if (!active) return
        for (const [id, revision] of observedBindingRevs)
          if (timelineBindingRevs.current.get(id) === revision)
            timelineBindingRevs.current.delete(id)
        mergeRooms(list, observedBindingRevs)
        setError("")
      })
      .catch((cause) => {
        if (!active) return
        if (deletingRooms.size && !document.hidden) {
          retry = setTimeout(() => {
            if (!document.hidden) refreshRooms()
          }, 2_000)
        } else setError(toErrorMessage(cause))
      })
      .finally(() => {
        if (active) setLoading(false)
      })
    return () => {
      active = false
      clearTimeout(retry)
      document.removeEventListener("visibilitychange", cancelHiddenRetry)
    }
  }, [attempt, deletingRooms, refreshRooms])

  function applyRoom(updated: GroupChatRoom) {
    setRooms((list) =>
      list.map((current) =>
        current.id === updated.id ? newerRoom(current, updated) : current
      )
    )
  }

  async function refreshRoom(id: string) {
    const latest = (await groupChatListRooms()).find(
      (candidate) => candidate.id === id
    )
    if (latest) applyRoom(latest)
    else refreshRooms()
    return latest
  }

  async function saveRoom(id: string, request: UpdateGroupChatRoomRequest) {
    if (savingRooms.current.has(id) || deletingRooms.has(id)) return false
    savingRooms.current.add(id)
    updateRoomView(id, { saving: true })
    try {
      applyRoom(await groupChatUpdateRoom(id, request))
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
    const { id, bindingRev } = current
    if (savingRooms.current.has(id) || deletingRooms.has(id)) return false
    const previous = rebindRequests.get(id)
    const request =
      previous &&
      (previous.expectedBindingRev === bindingRev ||
        roomViews[id]?.rebindCommitted) &&
      previous.target.folderId === target.folderId &&
      previous.target.path === target.path
        ? previous
        : {
            roomId: id,
            requestId: randomUUID(),
            expectedBindingRev: bindingRev,
            target,
          }
    rebindRequests.set(id, request)
    savingRooms.current.add(id)
    updateRoomView(id, { saving: true, rebinding: true })
    try {
      const result = await groupChatRebindFolder(request)
      const committed = result.status === "committed"
      if (!committed) rebindRequests.delete(id)
      applyRoom(result.room)
      updateRoomView(id, { rebindCommitted: committed })
      if (committed) refreshRooms()
      if (target.folderId == null && result.room.folderId != null)
        void useAppWorkspaceStore.getState().fetchFolders()
      return true
    } catch (cause) {
      const code = extractAppCommandError(cause)?.code
      if (code === "idempotency_conflict" || code === "binding_rev_conflict")
        rebindRequests.delete(id)
      if (code === "binding_rev_conflict") await refreshRoom(id).catch(() => {})
      throw cause
    } finally {
      savingRooms.current.delete(id)
      updateRoomView(id, { saving: false, rebinding: false })
    }
  }

  async function remove(id: string) {
    if (savingRooms.current.has(id) || deletingRooms.has(id)) return
    deletingRooms.add(id)
    updateRoomView(id, { deleting: true })
    setLocked(true)
    let pending = false
    try {
      await groupChatDeleteRoom(id)
      cleanupDeletedRoom(id)
      setDeleting(null)
      setRooms((list) => list.filter((candidate) => candidate.id !== id))
    } catch (cause) {
      setDeleting(null)
      pending = extractAppCommandError(cause)?.code === "room_deleting"
      if (!pending) {
        setError(toErrorMessage(cause))
        const latest = await refreshRoom(id).catch(() => undefined)
        pending = latest?.deleting === true
      }
      if (!pending) updateRoomView(id, { deleting: false })
      else refreshRooms()
    } finally {
      if (!pending) deletingRooms.delete(id)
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
          <Plus /> {t("GroupChat.newRoom")}
        </Button>
        {error && (
          <div role="alert">
            {error}
            <Button
              onClick={() => {
                setLoading(true)
                setError("")
                refreshRooms()
              }}
            >
              {t("Folder.common.refresh")}
            </Button>
          </div>
        )}
        {rooms.map((candidate) => (
          <div
            key={candidate.id}
            className={`relative rounded-lg border ${room?.id === candidate.id ? "border-border bg-background shadow-sm" : "border-transparent"}`}
          >
            <button
              disabled={locked}
              aria-pressed={room?.id === candidate.id}
              onClick={() => {
                setAppliedFocus(null)
                setSelected(candidate.id)
              }}
              className="w-full space-y-2 p-2 text-start"
            >
              <strong className="block truncate pe-6 text-sm">
                {candidate.title}
              </strong>
              <Badge variant="secondary">
                {t(`GroupChat.${candidate.mode}`)}
              </Badge>
              <span className="flex items-center justify-between">
                <span className="flex -space-x-1">
                  {[candidate.lead, ...candidate.members]
                    .slice(0, 5)
                    .map((member) => (
                      <span
                        key={member.id}
                        title={member.name}
                        className="grid size-5 place-content-center rounded-full border bg-secondary text-[10px]"
                      >
                        {member.short || member.name[0]}
                      </span>
                    ))}
                </span>
                <small>
                  {t("GroupChat.maxRounds")} {candidate.maxRounds}
                </small>
              </span>
            </button>
            <button
              disabled={
                locked ||
                roomViews[candidate.id]?.saving ||
                deletingRooms.has(candidate.id)
              }
              aria-label={t("Folder.common.delete") + " " + candidate.title}
              onClick={() => setDeleting(candidate)}
              className="absolute end-2 top-2 text-muted-foreground hover:text-destructive"
            >
              <Trash2 size={14} />
            </button>
          </div>
        ))}
      </aside>
      {room ? (
        <GroupChatWorkspace
          key={room.id}
          room={room}
          sourceFocus={source}
          view={{ ...roomViews[room.id], deleting: deletingRooms.has(room.id) }}
          scope={scope}
          onSaveRoom={(request) => saveRoom(room.id, request)}
          onRebindRoom={(target) => rebindRoom(room, target)}
          refreshRoom={() => refreshRoom(room.id)}
          refreshRoomList={(bindingRev) =>
            refreshTimelineRoom(room.id, bindingRev)
          }
        />
      ) : (
        <div className="m-auto text-sm text-muted-foreground">
          {loading
            ? "…"
            : source
              ? t("DelegationMonitor.locateTurn", { turnKey: source.turnKey })
              : t("GroupChat.newRoom")}
        </div>
      )}
      {deleting && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !locked) setDeleting(null)
          }}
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
          onCreated={(created) => {
            setRooms((list) => [
              created,
              ...list.filter((candidate) => candidate.id !== created.id),
            ])
            setAppliedFocus(null)
            setSelected(created.id)
            setCreating(false)
          }}
        />
      )}
    </div>
  )
}
