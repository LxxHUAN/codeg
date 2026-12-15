"use client"

import {
  useCallback,
  useEffect,
  useEffectEvent,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react"
import { useTranslations } from "next-intl"
import { BookOpen, FolderOpen } from "lucide-react"
import { toast } from "sonner"
import { WorkBuddyDesktopRequiredBanner } from "@/components/chat/workbuddy-desktop-required-banner"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  groupChatCollect,
  groupChatContinueRound,
  groupChatRequestSummary,
  groupChatSend,
} from "@/lib/api"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import { blockingPrompts } from "@/lib/blocking-prompts"
import {
  resolveEffectiveSinglePolicy,
  resolveGroupChatMentions,
} from "@/lib/group-chat-prompt"
import {
  clearMessageInputDraft,
  loadGroupChatDraft,
  saveGroupChatDraft,
  type GroupChatDraft,
} from "@/lib/message-input-draft"
import { getTransport } from "@/lib/transport"
import type {
  GroupChatDeliveryReceipt,
  GroupChatFolderTarget,
  GroupChatRoom,
  GroupChatSendRequest,
  UpdateGroupChatRoomRequest,
} from "@/lib/types"
import { randomUUID } from "@/lib/utils"
import type { SourceTurnFocus } from "@/lib/workbench-focus"
import { CollabWikiPanel } from "./collab-wiki-panel"
import { GroupChatComposer } from "./group-chat-composer"
import { GroupChatDelegationReconnect } from "./group-chat-delegation-reconnect"
import { localizeGroupChatBindingError } from "./group-chat-binding-errors"
import {
  GroupChatMentionControls,
  GroupChatMentionLimitsDialog,
  useGroupChatMentionPolicy,
} from "./group-chat-mention-controls"
import { GroupChatMemberPrompts } from "./group-chat-member-prompts"
import {
  GroupChatRunControls,
  isGroupChatRunOpen,
} from "./group-chat-run-controls"
import { GroupChatTimeline } from "./group-chat-timeline"
import {
  GroupChatTodoControls,
  useGroupChatTodoPolicy,
} from "./group-chat-todo"
import type {
  GroupChatScope,
  GroupChatSubmission,
} from "./group-chat-submissions"
import { MemberBar, type MemberStatus } from "./member-bar"
import { RebindFolderDialog } from "./rebind-folder-dialog"
import { useGroupChatTimeline } from "./use-group-chat-timeline"

export interface GroupChatRoomView {
  saving?: boolean
  rebinding?: boolean
  rebindCommitted?: boolean
  deleting?: boolean
}

const NO_MEMBERS: string[] = []
const NO_DELIVERIES: readonly GroupChatDeliveryReceipt[] = []
const REJECTED = new Set([
  "ambiguous_member",
  "binding_rev_conflict",
  "blind_isolation_unavailable",
  "group_chat_not_sent",
  "group_chat_session_changed",
  "idempotency_conflict",
  "invalid_input",
  "not_found",
  "not_supported_in_team_mode",
  "permission_denied",
  "rate_limited",
  "room_budget_exhausted",
  "room_collecting",
  "room_deleting",
  "room_lock_timeout",
  "room_rebinding",
  "room_stopping",
  "room_task_owned",
  "session_busy",
  "state_rev_conflict",
  "workspace_lease_conflict",
])

export const groupChatDraftKey = (id: string) => "group-chat:" + id

function statusOf(receipt: GroupChatDeliveryReceipt): MemberStatus {
  switch (receipt.status) {
    case "queued":
      return "queued"
    case "reserved":
    case "sending":
    case "running":
      return "running"
    case "completed":
      return "completed"
    case "canceled":
    case "canceled_policy":
      return "idle"
    default:
      return "error"
  }
}

export function GroupChatWorkspace({
  room,
  sourceFocus,
  view,
  scope,
  refreshRoom,
  refreshRoomList,
  onSaveRoom,
  onRebindRoom,
}: {
  room: GroupChatRoom
  sourceFocus?: SourceTurnFocus
  view?: GroupChatRoomView
  scope: GroupChatScope
  refreshRoom: () => Promise<GroupChatRoom | undefined>
  refreshRoomList: (bindingRev?: string) => void
  onSaveRoom: (request: UpdateGroupChatRoomRequest) => Promise<boolean>
  onRebindRoom: (target: GroupChatFolderTarget) => Promise<boolean>
}) {
  const t = useTranslations()
  const key = groupChatDraftKey(room.id)
  const input = useRef<HTMLTextAreaElement>(null)
  const { bindingRev } = room
  const groupTodo = useGroupChatTodoPolicy(room.id, bindingRev)
  const {
    cacheEpoch,
    items,
    snapshot,
    mentionReceipts,
    error: timelineError,
    refresh,
  } = useGroupChatTimeline(room.id, bindingRev, refreshRoomList)
  const cacheKey = `${bindingRev}:${cacheEpoch}`
  const mentionPolicy = useGroupChatMentionPolicy(
    room.id,
    cacheKey,
    snapshot,
    refresh
  )
  const [mentionDialogOpen, setMentionDialogOpen] = useState(false)
  const [continuing, setContinuing] = useState<string | null>(null)
  const [mentionActionBusy, setMentionActionBusy] = useState(false)
  const mentionActionLock = useRef(false)
  const run = snapshot?.controlState ?? null
  const runId = run?.runId
  const stateRev = snapshot?.stateRev
  const [blindOverride, setBlindOverride] = useState<boolean | null>(null)
  const blind = blindOverride ?? room.blindDefault ?? false
  const [selected, setSelected] = useState<string | null>(null)
  const [selectedMemberIds, setSelectedMemberIds] = useState(
    () => loadGroupChatDraft(key)?.selectedMemberIds ?? NO_MEMBERS
  )
  const [ambiguous, setAmbiguous] = useState(false)
  const [wiki, setWiki] = useState(
    () => !window.matchMedia?.("(max-width: 1023px)").matches
  )
  const [tab, setTab] = useState("wiki")
  const [file, setFile] = useState<string | null>(null)
  const [projectFolderOpen, setProjectFolderOpen] = useState(false)
  const [admissionError, setAdmissionError] = useState("")
  const getSubmission = useCallback(
    () => scope.getSubmission(room.id),
    [room.id, scope]
  )
  const submission = useSyncExternalStore(
    scope.subscribe,
    getSubmission,
    () => undefined
  )
  const rejectedId =
    submission?.phase === "rejected"
      ? submission.request.clientMessageId
      : undefined
  const [restoredId, setRestoredId] = useState<string>()
  if (rejectedId && restoredId !== rejectedId) {
    setRestoredId(rejectedId)
    const draft = loadGroupChatDraft(key)
    if (draft) setSelectedMemberIds(draft.selectedMemberIds)
    setBlindOverride(submission?.request.blind ?? null)
  }
  const activeSubmission = submission && submission.phase !== "rejected"
  const localPendingTurn = activeSubmission
    ? {
        clientMessageId: submission.request.clientMessageId,
        text: submission.request.text,
        mentionMemberIds: submission.request.mentionMemberIds,
        checking: submission.phase === "unknown",
      }
    : null
  const deleting = Boolean(room.deleting || view?.deleting)
  const rebinding = view?.rebinding === true
  const blindPrivate = run?.blindState === "private"
  const disabled =
    deleting ||
    rebinding ||
    !snapshot ||
    Boolean(activeSubmission) ||
    isGroupChatRunOpen(run)

  const receiptResult = submission?.result
  const deliveries =
    run?.deliveries ??
    (receiptResult?.runId === runId ? receiptResult?.deliveries : undefined) ??
    NO_DELIVERIES

  async function performMentionAction(
    action: () => Promise<unknown>,
    budgetError: "roundsExhausted" | "roomLimit" = "roomLimit"
  ) {
    if (mentionActionLock.current) return
    if (getTransport() !== scope.transport) return
    mentionActionLock.current = true
    setMentionActionBusy(true)
    try {
      await action()
    } catch (cause) {
      setContinuing(null)
      toast.error(
        extractAppCommandError(cause)?.code === "room_budget_exhausted"
          ? t(`GroupChat.memberMentions.${budgetError}`)
          : toErrorMessage(cause)
      )
    } finally {
      mentionActionLock.current = false
      setMentionActionBusy(false)
      refresh()
    }
  }

  function sendNextRound(previousRunId: string, expectedStateRev: string) {
    return groupChatContinueRound({
      roomId: room.id,
      clientMessageId: randomUUID(),
      text: t("GroupChat.memberMentions.continuePrompt"),
      expectedBindingRev: bindingRev,
      previousRunId,
      expectedStateRev,
      blind: false,
    })
  }

  const finishContinuation = useEffectEvent(
    (nextRunId: string, revision: string, proceed: boolean) => {
      setContinuing(null)
      if (proceed)
        void performMentionAction(
          () => sendNextRound(nextRunId, revision),
          "roundsExhausted"
        )
    }
  )
  useEffect(() => {
    if (!continuing || !run || !stateRev || mentionActionBusy) return
    const proceed = run.runId === continuing && !deleting && !rebinding
    if (proceed && isGroupChatRunOpen(run)) return
    let current = true
    queueMicrotask(() => {
      if (current) finishContinuation(run.runId, stateRev, proceed)
    })
    return () => {
      current = false
    }
  }, [continuing, deleting, mentionActionBusy, rebinding, run, stateRev])

  function continueAfterMention() {
    if (!run || !stateRev || mentionActionLock.current || continuing) return
    if (isGroupChatRunOpen(run)) {
      setContinuing(run.runId)
      if (run.state === "active")
        void performMentionAction(() =>
          groupChatCollect({
            roomId: room.id,
            runId: run.runId,
            generation: run.generation,
            requestId: randomUUID(),
          })
        )
    } else {
      void performMentionAction(
        () => sendNextRound(run.runId, stateRev),
        "roundsExhausted"
      )
    }
  }

  function summarizeAfterMention() {
    if (!run) return
    void performMentionAction(() =>
      groupChatRequestSummary({
        roomId: room.id,
        runId: run.runId,
        generation: run.generation,
        requestId: randomUUID(),
      })
    )
  }
  const statuses = useMemo(() => {
    const statuses = new Map<string, MemberStatus>()
    for (const receipt of deliveries) {
      const status = statusOf(receipt)
      statuses.set(
        receipt.targetMemberId,
        (status === "running" || status === "queued") &&
          !isGroupChatRunOpen(run)
          ? "idle"
          : status
      )
    }
    for (const item of items) {
      if (
        item.runId === runId &&
        item.memberId &&
        (item.kind === "chat" || item.kind === "summary")
      ) {
        statuses.set(item.memberId, "completed")
      }
    }
    if (isGroupChatRunOpen(run)) {
      for (const receipt of deliveries) {
        if (!receipt.mentionSourceMessageId) continue
        const status = statusOf(receipt)
        if (
          status === "running" ||
          (status === "queued" &&
            statuses.get(receipt.targetMemberId) !== "running")
        )
          statuses.set(receipt.targetMemberId, status)
      }
    }
    return statuses
  }, [deliveries, items, run, runId])

  useEffect(() => {
    if (
      submission &&
      items.some(
        (item) =>
          item.senderKind === "user" &&
          item.clientMessageId === submission.request.clientMessageId
      )
    ) {
      scope.setSubmission(room.id, undefined)
    }
  }, [items, room.id, scope, submission])

  useEffect(() => {
    if (rejectedId && input.current)
      input.current.value = loadGroupChatDraft(key)?.text ?? ""
  }, [key, rejectedId])

  function recordDraft(draft: GroupChatDraft) {
    saveGroupChatDraft(key, draft)
    setSelectedMemberIds(draft.selectedMemberIds)
    setAmbiguous(false)
    setAdmissionError("")
  }

  function clearDraft() {
    clearMessageInputDraft(key)
    if (input.current) input.current.value = ""
    setSelectedMemberIds(NO_MEMBERS)
  }

  async function dispatch(current: GroupChatSubmission, checkRoster = false) {
    let request = current.request
    function isCurrent() {
      return (
        getSubmission()?.request.clientMessageId === request.clientMessageId
      )
    }
    function reject(message: string) {
      if (!isCurrent()) return
      if (!loadGroupChatDraft(key)) saveGroupChatDraft(key, current.draft)
      scope.setSubmission(room.id, {
        ...current,
        request,
        phase: "rejected",
        error: message,
      })
    }
    try {
      if (checkRoster) {
        const latest = await refreshRoom()
        if (!isCurrent()) return
        if (!latest || latest.bindingRev !== request.expectedBindingRev) {
          reject(t("GroupChat.bindingRevisionConflict"))
          return
        }
        const mentions = resolveGroupChatMentions(
          request.text,
          latest.members,
          NO_MEMBERS,
          latest.lead.name
        )
        setAmbiguous(mentions.ambiguous)
        request = { ...request }
        if (mentions.memberIds.length)
          request.mentionMemberIds = mentions.memberIds
        else delete request.mentionMemberIds
      }
      if (getTransport() !== scope.transport) {
        reject(t("GroupChat.bindingRevisionConflict"))
        return
      }
      const response = await ("previousRunId" in request
        ? groupChatContinueRound(request)
        : groupChatSend(request))
      if (isCurrent()) {
        scope.setSubmission(room.id, {
          ...current,
          request,
          phase: "accepted",
          result: response,
        })
      }
    } catch (cause) {
      if (!isCurrent()) return
      const commandError = extractAppCommandError(cause)
      const code = commandError?.code
      if (code && REJECTED.has(code)) {
        const localized =
          code === "blind_isolation_unavailable"
            ? t("GroupChat.blindUnavailable")
            : localizeGroupChatBindingError(commandError, t)
        reject(
          commandError.i18n_key === "GroupChat.mentionMembersRemoved"
            ? t("GroupChat.mentionMembersRemoved")
            : localized || toErrorMessage(cause)
        )
        if (
          code === "binding_rev_conflict" ||
          (code === "invalid_input" && request.mentionMemberIds?.length)
        )
          void refreshRoom().catch(() => {})
      } else if (checkRoster && request === current.request) {
        reject(toErrorMessage(cause))
      } else {
        scope.setSubmission(room.id, { ...current, request, phase: "unknown" })
      }
    } finally {
      refresh()
    }
  }

  async function send(draft: GroupChatDraft, continueRound: boolean) {
    const existing = getSubmission()
    if (disabled || (existing && existing.phase !== "rejected")) return
    if (continueRound && (!run || !stateRev || isGroupChatRunOpen(run))) return
    const text = draft.text.trim()
    if (!text) return
    if (
      draft.selectedMemberIds.some(
        (id) => !room.members.some((member) => member.id === id)
      )
    ) {
      setAdmissionError(t("GroupChat.mentionMembersRemoved"))
      return
    }
    const { memberIds, ambiguous } = resolveGroupChatMentions(
      text,
      room.members,
      draft.selectedMemberIds,
      room.lead.name
    )
    setAmbiguous(ambiguous)
    const request: GroupChatSendRequest = {
      roomId: room.id,
      clientMessageId: randomUUID(),
      text,
      expectedBindingRev: room.bindingRev,
      ...(memberIds.length > 0 ? { mentionMemberIds: memberIds } : {}),
      blind: blind && room.mode === "group",
    }
    const submitted: GroupChatSubmission = {
      draft,
      request:
        continueRound && run && stateRev
          ? { ...request, previousRunId: run.runId, expectedStateRev: stateRev }
          : request,
      phase: "sending",
    }
    scope.setSubmission(room.id, submitted)
    setBlindOverride(null)
    setAdmissionError("")
    clearDraft()
    await dispatch(
      submitted,
      !draft.selectedMemberIds.length && memberIds.length > 0
    )
  }

  const openFile = useCallback((path: string) => {
    setWiki(true)
    setTab("wiki")
    setFile(path)
  }, [])
  const error = admissionError || submission?.error
  const deliveryNotices = deliveries.filter(
    (receipt) =>
      statusOf(receipt) === "error" ||
      (receipt.status === "queued" &&
        receipt.reasonCode === "workspace_lease_conflict")
  )
  const roster = [room.lead, ...room.members]
  const showPrompts =
    !deleting && !rebinding && !blindPrivate && isGroupChatRunOpen(run)
  const mentionControls =
    room.mode === "group" ? (
      <GroupChatMentionControls
        control={mentionPolicy}
        disabled={deleting || rebinding}
        openSettings={() => setMentionDialogOpen(true)}
      />
    ) : null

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
              {room.mode === "team" &&
                `${resolveEffectiveSinglePolicy(room)} · `}
              {room.workspacePath ?? t("SystemSettings.none")}
            </p>
          </div>
          <div className="flex flex-wrap gap-1">
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={deleting || view?.saving}
              onClick={() => setProjectFolderOpen(true)}
            >
              <FolderOpen />
              {t("GroupChat.workspace")}
            </Button>
            <GroupChatRunControls
              key={`${cacheKey}:${runId ?? ""}:${run?.generation ?? ""}`}
              roomId={room.id}
              disabled={deleting || rebinding}
              run={run}
              refresh={refresh}
            />
            {mentionControls}
            <Button
              size="sm"
              variant="ghost"
              aria-expanded={wiki && !blindPrivate}
              disabled={blindPrivate}
              onClick={() => setWiki((value) => !value)}
            >
              <BookOpen />
              {t("GroupChat.wiki")}
            </Button>
          </div>
        </header>
        {groupTodo.policy?.enabled && groupTodo.policy.canTrack && (
          <GroupChatTodoControls
            key={`todo:${cacheKey}`}
            policy={groupTodo.policy}
            updatePolicy={groupTodo.updatePolicy}
            disabled={deleting || rebinding}
          />
        )}
        {view?.rebindCommitted && (
          <p role="status" className="px-4 py-1 text-xs text-muted-foreground">
            {t("GroupChat.rebindCommitted")}
          </p>
        )}
        <MemberBar
          key={`members:${cacheKey}`}
          room={room}
          statuses={statuses}
          selected={selected}
          onSelect={setSelected}
        />
        {showPrompts &&
          deliveries.map((receipt) => {
            const { blockingPrompts: wire, connectionId } = receipt
            const member = roster.find(
              ({ id }) => id === receipt.targetMemberId
            )
            if (
              !wire ||
              !connectionId ||
              !member ||
              receipt.runId !== runId ||
              receipt.bindingRev !== bindingRev
            )
              return null
            const prompts = blockingPrompts({
              pendingPermission: wire.pending_permission ?? null,
              pendingAskQuestion: wire.pending_question ?? null,
              pendingPlanApproval: wire.pending_plan_approval ?? null,
            })
            return (
              prompts && (
                <GroupChatMemberPrompts
                  key={JSON.stringify([
                    receipt.receiptId,
                    connectionId,
                    prompts.ids,
                  ])}
                  member={member}
                  connectionId={connectionId}
                  prompts={prompts}
                  refresh={refresh}
                />
              )
            )
          })}
        <GroupChatTimeline
          room={room}
          sourceFocus={sourceFocus}
          sourceHistoryReady={Boolean(
            (snapshot && !snapshot.hasMore) || timelineError
          )}
          todoEnabled={groupTodo.policy?.enabled === true}
          canAddTodo={
            groupTodo.policy?.canAddMessage === true && !deleting && !rebinding
          }
          lastPublicSeq={snapshot?.lastPublicSeq}
          items={items}
          deliveries={deliveries}
          mentionReceipts={mentionReceipts}
          mentionActions={
            room.mode === "group" &&
            run &&
            !blindPrivate &&
            !deleting &&
            !rebinding
              ? {
                  runId: run.runId,
                  continueRound: continueAfterMention,
                  summarize: summarizeAfterMention,
                  busy: mentionActionBusy || continuing != null,
                  canSummarize:
                    run.state !== "collecting" && run.state !== "stopping",
                }
              : undefined
          }
          legacy={snapshot?.legacyHistoryRef ?? null}
          pending={localPendingTurn}
          selected={selected}
          privateRound={!snapshot || blindPrivate || run?.blindState === "void"}
          cacheKey={cacheKey}
          runId={runId}
          onSelectWikiFile={openFile}
        />
        {timelineError && (
          <div
            role="alert"
            className="flex items-center gap-2 px-4 pb-2 text-sm text-destructive"
          >
            <span>{timelineError}</span>
            <Button size="xs" variant="outline" onClick={refresh}>
              {t("Folder.common.refresh")}
            </Button>
          </div>
        )}
        {deleting && (
          <p role="status" className="px-4 text-xs text-muted-foreground">
            {t("GroupChat.deletingRoom")}
          </p>
        )}
        {error && (
          <p role="alert" className="px-4 text-sm text-destructive">
            {error}
          </p>
        )}
        {deliveryNotices.some(
          (receipt) => receipt.reasonCode === "workbuddy_desktop_required"
        ) && (
          <div className="px-3 py-2">
            <WorkBuddyDesktopRequiredBanner />
          </div>
        )}
        {deliveryNotices.length > 0 && (
          <ul className="space-y-0.5 px-4 text-xs text-muted-foreground">
            {deliveryNotices.map((receipt) => (
              <li key={receipt.receiptId}>
                {t(
                  receipt.status === "delivery_unknown"
                    ? "GroupChat.memberDeliveryUnknown"
                    : receipt.status === "queued"
                      ? "GroupChat.memberDeliveryWorkspaceBusy"
                      : "GroupChat.memberDeliveryFailed",
                  {
                    member:
                      roster.find(
                        (member) => member.id === receipt.targetMemberId
                      )?.name ?? receipt.targetMemberId,
                  }
                )}
                {receipt.reasonCode === "session_busy" &&
                  roster.some(
                    (member) =>
                      member.id === receipt.targetMemberId &&
                      member.agentType === "codex"
                  ) &&
                  " " +
                    t(
                      "Folder.chat.acpConnections.backendErrors.sessionLoadBusyCodex"
                    )}
              </li>
            ))}
          </ul>
        )}
        {submission?.phase === "unknown" && (
          <div className="flex gap-2 px-4 pb-2">
            <Button type="button" size="xs" variant="outline" onClick={refresh}>
              {t("GroupChat.checkSendReceipt")}
            </Button>
            <Button
              type="button"
              size="xs"
              variant="outline"
              disabled={deleting || rebinding || !snapshot}
              onClick={() => {
                if (getSubmission()?.phase !== "unknown") return
                const retrying = { ...submission, phase: "sending" as const }
                scope.setSubmission(room.id, retrying)
                void dispatch(retrying)
              }}
            >
              {t("GroupChat.retrySend")}
            </Button>
          </div>
        )}
        {room.conversationId != null &&
          !blindPrivate &&
          !deleting &&
          !rebinding && (
            <GroupChatDelegationReconnect
              key={`delegation-reconnect:${cacheKey}`}
              conversationId={room.conversationId}
              agentType={room.lead.agentType}
              busy={disabled}
            />
          )}
        <GroupChatComposer
          room={room}
          onChooseWorkspace={
            deleting || rebinding ? undefined : () => setProjectFolderOpen(true)
          }
          ref={input}
          draftKey={key}
          selectedMemberIds={selectedMemberIds}
          ambiguous={ambiguous}
          disabled={disabled}
          preparing={Boolean(activeSubmission) && !deleting && !rebinding}
          onDraftChange={recordDraft}
          blind={blind}
          onBlindChange={setBlindOverride}
          canContinue={run != null && !isGroupChatRunOpen(run)}
          send={send}
        />
      </main>
      {wiki && !blindPrivate && (
        <CollabWikiPanel
          onClose={() => setWiki(false)}
          room={room}
          revision={`${bindingRev}:${run && !isGroupChatRunOpen(run) ? run.runId : ""}`}
          selected={file}
          onSelect={openFile}
          tab={tab}
          onTab={setTab}
          savingRoom={view?.saving === true}
          onSaveRoom={onSaveRoom}
          mentionSettings={mentionControls}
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
      {room.mode === "group" && mentionDialogOpen && (
        <GroupChatMentionLimitsDialog
          key={cacheKey}
          control={mentionPolicy}
          onClose={() => setMentionDialogOpen(false)}
        />
      )}
    </div>
  )
}
