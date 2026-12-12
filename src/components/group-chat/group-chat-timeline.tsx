"use client"

import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { MessageResponse } from "@/components/ai-elements/message"
import { MessageListView } from "@/components/message/message-list-view"
import { SubAgentSessionDialog } from "@/components/message/sub-agent-session-dialog"
import { AddMessageToTodo } from "@/components/todo/add-message-to-todo"
import {
  TodoSuggestionCard,
  useTodoSuggestions,
} from "@/components/todo/todo-suggestions"
import { Button } from "@/components/ui/button"
import { createMessageTurnAdapter } from "@/lib/adapters/ai-elements-adapter"
import {
  groupChatReadLegacyHistory,
  groupChatReadMessageSession,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { usePageHandoffName } from "@/lib/browser/use-page-handoff-name"
import { extractRoundProjections, roleSections } from "@/lib/group-chat-prompt"
import { snapshotImageRoot } from "@/lib/markdown-local-image"
import { subscribe } from "@/lib/platform"
import type {
  DbConversationDetail,
  GroupChatDeliveryReceipt,
  GroupChatLegacyHistoryRef,
  GroupChatMessage,
  GroupChatPreview,
  GroupChatRoom,
  TodoSuggestion,
} from "@/lib/types"
import { cn } from "@/lib/utils"
import type { SourceTurnFocus } from "@/lib/workbench-focus"
import { RoundChainStrip } from "./round-chain-strip"

const PROGRESS_WINDOW_MS = 8_000
const EMPTY_PREVIEWS: ReadonlyMap<string, GroupChatPreview | null> = new Map()
const NO_MENTION_RECEIPTS: ReadonlyMap<string, GroupChatDeliveryReceipt> =
  new Map()
const mentionReasonKeys = {
  mention_disabled: "disabled",
  not_supported_in_team_mode: "disabled",
  mention_duplicate: "duplicate",
  mention_invalid_target: "invalidTarget",
  mention_pair_used: "pairUsed",
  mention_cycle: "cycle",
  mention_hop_limit: "hopLimit",
  mention_post_limit: "postLimit",
  mention_round_limit: "roundLimit",
  mention_run_limit: "runLimit",
  mention_lead_already_requested: "leadUsed",
  room_budget_exhausted: "roomLimit",
} as const

function mentionReason(code: string) {
  return mentionReasonKeys[code as keyof typeof mentionReasonKeys] ?? "blocked"
}

function mentionCancellationLabel(receipt: GroupChatDeliveryReceipt) {
  if (receipt.mentionFreeSummary) return "summaryCanceled"
  return receipt.status === "canceled_policy" ? "canceled" : "stopped"
}

type MentionActions = {
  runId: string
  continueRound: () => void
  summarize: () => void
  canSummarize: boolean
  busy: boolean
}

export interface LocalPendingTurn {
  clientMessageId: string
  text: string
  mentionMemberIds?: string[]
  checking: boolean
}

function turnKey(memberId: string, sourceTurnKey: string) {
  return JSON.stringify([memberId, sourceTurnKey])
}

function messageTurnKey(message: GroupChatMessage) {
  return message.memberId &&
    !message.postId &&
    message.sourceTurnKey &&
    (message.kind === "chat" || message.kind === "summary")
    ? turnKey(message.memberId, message.sourceTurnKey)
    : null
}

function messageKey(message: GroupChatMessage) {
  if (message.senderKind === "user" && message.clientMessageId)
    return `user:${message.clientMessageId}`
  return messageTurnKey(message) ?? `message:${message.messageId}`
}

function canGroupProgress(previous: GroupChatMessage, next: GroupChatMessage) {
  const elapsed =
    Date.parse(next.publishedAt ?? next.createdAt) -
    Date.parse(previous.publishedAt ?? previous.createdAt)
  return (
    previous.kind === "progress" &&
    next.kind === "progress" &&
    !previous.mentionRejections?.length &&
    !next.mentionRejections?.length &&
    !previous.mentionDeliveries?.length &&
    !next.mentionDeliveries?.length &&
    previous.memberId != null &&
    previous.memberId === next.memberId &&
    previous.runId === next.runId &&
    previous.roundNo === next.roundNo &&
    elapsed >= 0 &&
    elapsed <= PROGRESS_WINDOW_MS
  )
}

type TimelineRow = {
  message?: GroupChatMessage
  preview?: GroupChatPreview
  pending?: LocalPendingTurn
}

export const GroupChatTimeline = memo(function GroupChatTimeline({
  room,
  sourceFocus,
  sourceHistoryReady = false,
  todoEnabled,
  canAddTodo,
  lastPublicSeq,
  items,
  deliveries,
  mentionReceipts = NO_MENTION_RECEIPTS,
  mentionActions,
  legacy,
  pending,
  selected,
  privateRound,
  cacheKey,
  runId,
  onSelectWikiFile,
}: {
  room: GroupChatRoom
  sourceFocus?: SourceTurnFocus
  sourceHistoryReady?: boolean
  todoEnabled?: boolean
  canAddTodo?: boolean
  lastPublicSeq?: string
  items: readonly GroupChatMessage[]
  deliveries: readonly GroupChatDeliveryReceipt[]
  mentionReceipts?: ReadonlyMap<string, GroupChatDeliveryReceipt>
  mentionActions?: MentionActions
  legacy: GroupChatLegacyHistoryRef | null
  pending: LocalPendingTurn | null
  selected: string | null
  privateRound: boolean
  cacheKey: string
  runId: string | undefined
  onSelectWikiFile: (path: string) => void
}) {
  const t = useTranslations()
  const mt = useTranslations("GroupChat.memberMentions")
  const { items: suggestions, onResolved } = useTodoSuggestions(
    todoEnabled === true,
    { roomId: room.id },
    lastPublicSeq
  )
  const suggestionBySource = useMemo(
    () =>
      new Map(
        suggestions.map((item) => [
          JSON.stringify([item.conversationId, item.turnKey]),
          item,
        ])
      ),
    [suggestions]
  )
  const [previews, setPreviews] = useState(EMPTY_PREVIEWS)
  const [previousView, setPreviousView] = useState({
    cacheKey,
    privateRound,
    runId,
  })
  const cacheChanged = previousView.cacheKey !== cacheKey
  const runChanged = previousView.runId !== runId
  const becamePrivate = privateRound && !previousView.privateRound
  if (cacheChanged || runChanged || previousView.privateRound !== privateRound)
    setPreviousView({ cacheKey, privateRound, runId })
  const clearOlderPreviews =
    cacheChanged || (runChanged && previousView.runId !== undefined)
  const settledKeys = useMemo(() => {
    const keys: string[] = []
    for (const receipt of deliveries) {
      const recoverableUnknown =
        receipt.status === "delivery_unknown" &&
        (receipt.reasonCode === "ack_timeout" ||
          receipt.reasonCode === "response_unconfirmed")
      if (
        receipt.turnKey &&
        receipt.status !== "queued" &&
        receipt.status !== "reserved" &&
        receipt.status !== "sending" &&
        receipt.status !== "running" &&
        !recoverableUnknown
      )
        keys.push(turnKey(receipt.targetMemberId, receipt.turnKey))
    }
    return keys
  }, [deliveries])
  if (
    clearOlderPreviews ||
    becamePrivate ||
    settledKeys.some((key) => previews.get(key) !== null)
  ) {
    const next = new Map(previews)
    if (clearOlderPreviews) {
      for (const [key, preview] of next) {
        if (
          cacheChanged ||
          (preview && (!preview.runId || preview.runId !== runId))
        )
          next.set(key, null)
      }
    }
    if (becamePrivate) {
      for (const [key, preview] of next) if (preview) next.delete(key)
    }
    // Keep the settled key after the server switches to the next run.
    for (const key of settledKeys) next.set(key, null)
    setPreviews(next)
  }
  const [selection, setSelection] = useState<{
    message: GroupChatMessage
    cacheKey: string
  } | null>(null)
  const viewport = useRef<HTMLDivElement>(null)
  const isAtEnd = useRef(true)
  const notices = useRef<{
    cacheKey: string
    seenSeq: bigint
    canceled: Set<string>
  } | null>(null)
  useEffect(() => {
    if (document.hidden || !lastPublicSeq) return
    const canceled = [...mentionReceipts.values()].filter(
      (receipt) =>
        receipt.status === "canceled_policy" || receipt.status === "canceled"
    )
    const current = notices.current
    if (!current || current.cacheKey !== cacheKey) {
      notices.current = {
        cacheKey,
        seenSeq: BigInt(lastPublicSeq),
        canceled: new Set(canceled.map((receipt) => receipt.receiptId)),
      }
      return
    }
    for (const item of items) {
      const seq = BigInt(item.seq)
      if (seq <= current.seenSeq) continue
      current.seenSeq = seq
      const reason = item.mentionRejections?.[0]
      if (reason)
        toast.warning(mt(mentionReason(reason.code)), { id: item.messageId })
    }
    for (const receipt of canceled) {
      if (!current.canceled.has(receipt.receiptId)) {
        current.canceled.add(receipt.receiptId)
        toast.info(mt(mentionCancellationLabel(receipt)), {
          id: receipt.receiptId,
        })
      }
    }
  }, [cacheKey, items, lastPublicSeq, mentionReceipts, mt])
  const jumpToSource = useCallback((seq: string) => {
    if (!/^\d+$/.test(seq)) return
    const source = viewport.current?.querySelector<HTMLElement>(
      `[data-seq="${seq}"]`
    )
    if (!source) return
    const group = source.closest("details")
    if (group) group.open = true
    isAtEnd.current = false
    source.focus({ preventScroll: true })
    source.scrollIntoView?.({ block: "center" })
  }, [])
  const locatedSource = useRef<SourceTurnFocus | undefined>(undefined)
  useEffect(() => {
    if (
      !sourceFocus ||
      sourceFocus === locatedSource.current ||
      document.hidden
    )
      return
    const message = items.find(
      (item) =>
        item.sourceConversationId === sourceFocus.conversationId &&
        item.sourceTurnKey === sourceFocus.turnKey
    )
    if (message) jumpToSource(message.seq)
    else if (sourceHistoryReady)
      toast.info(
        t("DelegationMonitor.locateTurn", { turnKey: sourceFocus.turnKey })
      )
    else return
    locatedSource.current = sourceFocus
  }, [items, jumpToSource, sourceFocus, sourceHistoryReady, t])
  const publicTurnKeys = useMemo(
    () => new Set(items.map(messageTurnKey).filter((key) => key !== null)),
    [items]
  )
  const previewGate = useRef({ roomId: room.id, privateRound, publicTurnKeys })
  useLayoutEffect(() => {
    previewGate.current = { roomId: room.id, privateRound, publicTurnKeys }
  }, [privateRound, publicTurnKeys, room.id])
  const seenPending =
    pending &&
    items.some(
      (item) =>
        item.senderKind === "user" &&
        item.clientMessageId === pending.clientMessageId
    )
  useEffect(() => {
    let stopped = false
    let release: (() => void) | undefined
    void subscribe<GroupChatPreview>("group-chat://preview", (event) => {
      const gate = previewGate.current
      if (
        stopped ||
        document.hidden ||
        event.roomId !== gate.roomId ||
        gate.privateRound
      )
        return
      const key = turnKey(event.memberId, event.turnKey)
      if (gate.publicTurnKeys.has(key)) return
      setPreviews((previous) => {
        const latest = previous.get(key)
        if (
          latest === null ||
          (latest && BigInt(latest.chunkSeq) >= BigInt(event.chunkSeq))
        )
          return previous
        const next = new Map(previous)
        for (const [previewKey, preview] of next)
          if (preview && gate.publicTurnKeys.has(previewKey))
            next.delete(previewKey)
        next.set(key, event)
        return next
      })
    })
      .then((unsubscribe) => {
        if (stopped) unsubscribe()
        else release = unsubscribe
      })
      .catch(() => {})
    return () => {
      stopped = true
      release?.()
    }
  }, [])
  const openSession = useCallback(
    (message: GroupChatMessage) => {
      setSelection({ message, cacheKey })
    },
    [cacheKey]
  )
  const selectedMessage =
    selection?.cacheKey === cacheKey &&
    items.some((item) => item.messageId === selection.message.messageId)
      ? selection.message
      : null
  const loadSession = useCallback(async () => {
    if (!selectedMessage) return null
    return groupChatReadMessageSession(room.id, selectedMessage.messageId)
  }, [room.id, selectedMessage])

  const entries = useMemo(() => {
    const groups: GroupChatMessage[][] = []
    for (const message of items) {
      const last = groups[groups.length - 1]
      const tail = last?.[last.length - 1]
      if (last && tail && canGroupProgress(tail, message)) last.push(message)
      else groups.push([message])
    }
    return groups
  }, [items])
  // One keyed sibling list lets a persisted row take over the existing DOM
  // node even when the new position comes from the server's sequence order.
  const publicRows = useMemo(() => {
    // The latest result keeps the preview's key when different sessions
    // publish the same member turn key.
    const latestIds = new Map(
      items.map((message) => [messageKey(message), message.messageId])
    )
    const rowKey = (message: GroupChatMessage) => {
      const key = messageKey(message)
      return latestIds.get(key) === message.messageId
        ? key
        : `message:${message.messageId}`
    }
    const renderMessage = (message: GroupChatMessage) => (
      <MessageBubble
        key={rowKey(message)}
        message={message}
        room={room}
        selected={selected}
        onOpenSession={openSession}
        onJumpToSource={jumpToSource}
        mentionReceipts={
          message.mentionDeliveries ? mentionReceipts : undefined
        }
        mentionActions={
          message.runId === mentionActions?.runId ? mentionActions : undefined
        }
        canAddTodo={canAddTodo}
        suggestion={
          messageTurnKey(message) == null
            ? undefined
            : suggestionBySource.get(
                JSON.stringify([
                  message.sourceConversationId,
                  message.sourceTurnKey,
                ])
              )
        }
        onResolveSuggestion={onResolved}
      />
    )
    return entries.map((group) => {
      const first = group[0]
      if (group.length > 1) {
        return (
          <details
            key={rowKey(first)}
            className={cn(
              "rounded-lg border border-dashed bg-muted/20",
              selected != null &&
                selected === first.memberId &&
                "ring-2 ring-primary/60"
            )}
          >
            <summary className="cursor-pointer px-3 py-2 text-xs text-muted-foreground">
              {first.senderSnapshot.name} ·{" "}
              {t("GroupChat.progressCount", { count: group.length })}
            </summary>
            <div className="space-y-2 px-2 pb-2">
              {group.map(renderMessage)}
            </div>
          </details>
        )
      }
      return renderMessage(first)
    })
  }, [
    canAddTodo,
    entries,
    items,
    jumpToSource,
    mentionActions,
    mentionReceipts,
    onResolved,
    openSession,
    room,
    selected,
    suggestionBySource,
    t,
  ])
  const rows = [...publicRows]
  if (!privateRound) {
    for (const [key, preview] of previews) {
      if (
        preview &&
        (!preview.runId || preview.runId === runId) &&
        !publicTurnKeys.has(key)
      )
        rows.push(
          <MessageBubble
            key={key}
            preview={preview}
            room={room}
            selected={selected}
            onOpenSession={openSession}
          />
        )
    }
  }
  if (pending && !seenPending) {
    rows.push(
      <MessageBubble
        key={`user:${pending.clientMessageId}`}
        pending={pending}
        room={room}
        selected={selected}
        onOpenSession={openSession}
      />
    )
  }
  useLayoutEffect(() => {
    if (isAtEnd.current && viewport.current && !document.hidden)
      viewport.current.scrollTop = viewport.current.scrollHeight
  }, [items, pending, previews, runId])

  return (
    <>
      <div
        ref={viewport}
        role="region"
        aria-label={t("GroupChat.timeline")}
        className="min-h-0 flex-1 space-y-3 overflow-y-auto p-4"
        onScroll={(event) => {
          const element = event.currentTarget
          isAtEnd.current =
            element.scrollHeight - element.clientHeight - element.scrollTop < 48
        }}
      >
        {legacy && (
          <LegacyHistory
            key={JSON.stringify([
              cacheKey,
              legacy.conversationId,
              legacy.externalId,
              legacy.messageCount,
            ])}
            room={room}
            onSelectWikiFile={onSelectWikiFile}
          />
        )}
        {rows}
      </div>
      {selectedMessage?.sourceConversationId != null && (
        <SubAgentSessionDialog
          open
          onOpenChange={(open) => {
            if (!open) setSelection(null)
          }}
          childConversationId={selectedMessage.sourceConversationId}
          childConnectionId={null}
          loadSnapshot={loadSession}
          identity={{
            agentType: selectedMessage.agentType ?? room.lead.agentType,
            assistantId: null,
            assistantName: selectedMessage.senderSnapshot.name ?? null,
            botUid: null,
          }}
        />
      )}
    </>
  )
})

const MessageBubble = memo(function MessageBubble({
  message,
  preview,
  pending,
  room,
  selected,
  onOpenSession,
  onJumpToSource,
  mentionReceipts,
  mentionActions,
  canAddTodo,
  suggestion,
  onResolveSuggestion,
}: TimelineRow & {
  room: GroupChatRoom
  selected: string | null
  onOpenSession: (message: GroupChatMessage) => void
  onJumpToSource?: (seq: string) => void
  mentionReceipts?: ReadonlyMap<string, GroupChatDeliveryReceipt>
  mentionActions?: MentionActions
  canAddTodo?: boolean
  suggestion?: TodoSuggestion
  onResolveSuggestion?: (suggestion: TodoSuggestion) => void
}) {
  const t = useTranslations("GroupChat")
  const mt = useTranslations("GroupChat.memberMentions")
  const article = useRef<HTMLElement>(null)
  const streaming = preview != null
  const sender = message?.memberId ?? preview?.memberId
  const senderName =
    message?.senderSnapshot.name ??
    (preview &&
      [room.lead, ...room.members].find(
        (member) => member.id === preview.memberId
      )?.name) ??
    sender
  const isUser = Boolean(pending) || message?.senderKind === "user"
  const mentions = message?.mentionMemberIds ?? pending?.mentionMemberIds
  const kind = message?.kind ?? "chat"
  const body = message?.bodyMd ?? preview?.bodyMd ?? pending?.text ?? ""
  const showTeamSections =
    room.mode === "team" && sender === room.lead.id && !streaming
  const relay = message?.mentionRelay

  // Measure the same DOM node which will receive the durable message. Keep its
  // largest preview height through finalization, including width reflow.
  useLayoutEffect(() => {
    const element = article.current
    if (!element || !streaming || typeof ResizeObserver === "undefined") return
    let minHeight = 0
    const observer = new ResizeObserver(([entry]) => {
      if (document.hidden || !entry) return
      const height = entry.borderBoxSize?.[0]?.blockSize ?? element.offsetHeight
      if (height > minHeight) {
        minHeight = height
        element.style.minHeight = `${minHeight}px`
      }
    })
    observer.observe(element, { box: "border-box" })
    return () => observer.disconnect()
  }, [streaming])

  return (
    <article
      ref={article}
      tabIndex={message ? -1 : undefined}
      data-seq={message?.seq}
      data-preview={streaming || undefined}
      data-member-highlighted={
        (selected != null && selected === sender) || undefined
      }
      className={cn(
        "max-w-[52rem] rounded-xl border bg-background px-3 py-2 text-sm break-words",
        isUser && "ms-auto w-fit max-w-[85%] border-transparent bg-muted",
        kind === "summary" && "border-s-4 border-s-primary bg-primary/5",
        kind === "progress" &&
          "border-dashed bg-muted/30 text-muted-foreground",
        kind === "handoff" && "border-s-4 border-s-amber-500 bg-amber-500/5",
        streaming && "min-h-16",
        selected != null && selected === sender && "ring-2 ring-primary/60"
      )}
    >
      {!isUser && (
        <header className="mb-1 flex flex-wrap items-center gap-2 text-xs">
          <strong>{senderName}</strong>
          {kind !== "chat" && (
            <span className="rounded-full bg-muted px-2 py-0.5">
              {t(`messageKind.${kind}`)}
            </span>
          )}
          {relay && (
            <button
              type="button"
              className="rounded-full bg-muted px-2 py-0.5 text-muted-foreground hover:text-foreground"
              onClick={() => onJumpToSource?.(relay.sourceSeq)}
            >
              {mt("relay", {
                name: relay.sourceMemberName,
                hop: relay.hopDepth,
                max: relay.maxHops,
              })}
            </button>
          )}
          {message?.sourceConversationId != null && (
            <Button
              type="button"
              size="xs"
              variant="ghost"
              className="ms-auto"
              onClick={() => onOpenSession(message)}
            >
              {t("viewSession")}
            </Button>
          )}
        </header>
      )}
      {isUser && Boolean(mentions?.length) && (
        <div className="mb-1 flex flex-wrap gap-1 text-xs text-muted-foreground">
          {mentions?.map((id) => (
            <span key={id} className="rounded bg-background px-1.5 py-0.5">
              @{room.members.find((member) => member.id === id)?.name ?? id}
            </span>
          ))}
        </div>
      )}
      {showTeamSections ? (
        <TeamMessageBody room={room} body={body} />
      ) : (
        <MessageResponse mode={streaming ? "streaming" : "static"}>
          {body}
        </MessageResponse>
      )}
      {message &&
      (message.mentionDeliveries?.length ||
        message.mentionRejections?.length) ? (
        <MentionFeedback
          message={message}
          room={room}
          updates={mentionReceipts}
          actions={mentionActions}
        />
      ) : null}
      {message?.visibility === "public" &&
        suggestion &&
        onResolveSuggestion && (
          <TodoSuggestionCard
            suggestion={suggestion}
            onResolved={onResolveSuggestion}
          />
        )}
      {canAddTodo &&
        message?.visibility === "public" &&
        message.bodyMd.trim() && (
          <AddMessageToTodo
            key={message.messageId}
            className="mt-1"
            request={{ roomId: room.id, messageId: message.messageId }}
          />
        )}
      {pending && (
        <p
          role="status"
          className="mt-1 text-end text-xs text-muted-foreground"
        >
          {t(pending.checking ? "sendDeliveryUnknown" : "preparingMessage")}
        </p>
      )}
    </article>
  )
})

function MentionFeedback({
  message,
  room,
  updates,
  actions,
}: {
  message: GroupChatMessage
  room: GroupChatRoom
  updates?: ReadonlyMap<string, GroupChatDeliveryReceipt>
  actions?: MentionActions
}) {
  const t = useTranslations("GroupChat.memberMentions")
  const name = (memberId: string) =>
    (memberId === room.lead.id
      ? room.lead.name
      : room.members.find((member) => member.id === memberId)?.name) ?? memberId
  const receipts = (message.mentionDeliveries ?? []).map(
    (receipt) => updates?.get(receipt.receiptId) ?? receipt
  )
  const failed = receipts.some(
    ({ status }) =>
      !["queued", "reserved", "sending", "running", "completed"].includes(
        status
      )
  )
  return (
    <div className="mt-2 border-t pt-2 text-xs text-muted-foreground">
      <ul className="space-y-1">
        {receipts.map((receipt) => {
          const status = receipt.status
          const label =
            status === "canceled_policy" || status === "canceled"
              ? mentionCancellationLabel(receipt)
              : status === "queued" || status === "reserved"
                ? "queued"
                : status === "sending" || status === "running"
                  ? "delivering"
                  : status === "completed"
                    ? "delivered"
                    : status === "delivery_unknown"
                      ? "unknown"
                      : "blocked"
          return (
            <li key={receipt.receiptId}>
              @{name(receipt.targetMemberId)} · {t(label)}
            </li>
          )
        })}
        {message.mentionRejections?.map((rejection, index) => (
          <li key={`${rejection.code}:${index}`}>
            {rejection.targetMemberId &&
              `@${name(rejection.targetMemberId)} · `}
            {t(mentionReason(rejection.code))}
          </li>
        ))}
      </ul>
      {actions && (failed || Boolean(message.mentionRejections?.length)) && (
        <div className="mt-2 flex flex-wrap gap-1">
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={actions.busy}
            onClick={actions.continueRound}
          >
            {t("continue")}
          </Button>
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={actions.busy || !actions.canSummarize}
            onClick={actions.summarize}
          >
            {t("summarize")}
          </Button>
        </div>
      )}
    </div>
  )
}

function TeamMessageBody({
  room,
  body,
}: {
  room: GroupChatRoom
  body: string
}) {
  const t = useTranslations("GroupChat")
  const sections = Array.from(roleSections(body))
  if (!sections.length) return <MessageResponse>{body}</MessageResponse>
  const preamble = body.split(/\r?\n/).slice(0, sections[0].index).join("\n")
  return (
    <div className="space-y-2">
      {preamble.trim() && <MessageResponse>{preamble}</MessageResponse>}
      {sections.map(({ index, header, lines }) => {
        const member = [room.lead, ...room.members].find(
          (member) => member.id === header.roleId
        )
        return (
          <section key={index} className="rounded-md border bg-background p-2">
            <h3 className="mb-1 text-xs font-medium">
              {t("roundNumber", { count: header.round })}
              {header.roleId &&
                ` · ${member?.name ?? t("formerRoundMember", { id: header.roleId })}`}
            </h3>
            <MessageResponse>{lines.join("\n")}</MessageResponse>
          </section>
        )
      })}
    </div>
  )
}

function LegacyHistory({
  room,
  onSelectWikiFile,
}: {
  room: GroupChatRoom
  onSelectWikiFile: (path: string) => void
}) {
  const t = useTranslations()
  const pageHandoffName = usePageHandoffName()
  const [result, setResult] = useState<{
    detail: DbConversationDetail | null
    error?: string
  }>()
  const [expanded, setExpanded] = useState(true)
  useEffect(() => {
    let active = true
    void groupChatReadLegacyHistory(room.id).then(
      (detail) => {
        if (active) setResult({ detail })
      },
      (cause) => {
        if (active) setResult({ detail: null, error: toErrorMessage(cause) })
      }
    )
    return () => {
      active = false
    }
  }, [room.id])
  const turns = result?.detail?.turns
  const rounds = useMemo(() => {
    if (!turns?.length) return []
    const adapter = createMessageTurnAdapter()
    return extractRoundProjections(
      adapter.adapt(turns, {
        attachedResources: t("Folder.chat.shared.attachedResources"),
        toolCallFailed: t("Folder.chat.shared.toolCallFailed"),
        pageHandoffName,
      }),
      room
    )
  }, [pageHandoffName, room, t, turns])

  return (
    <details
      open={expanded}
      onToggle={(event) => setExpanded(event.currentTarget.open)}
      className="rounded-lg border"
    >
      <summary className="cursor-pointer px-3 py-2 text-xs font-medium text-muted-foreground">
        {t("GroupChat.legacyHistory")}
      </summary>
      {expanded && result?.detail ? (
        <>
          {rounds.length > 0 && (
            <RoundChainStrip
              rounds={rounds}
              room={room}
              onSelectWikiFile={onSelectWikiFile}
            />
          )}
          <div className="h-[min(44vh,24rem)] min-h-32">
            <MessageListView
              conversationId={result.detail.summary.id}
              agentType={result.detail.summary.agent_type}
              snapshot={result.detail}
              imageRoot={snapshotImageRoot(result.detail.summary, room)}
              availableCommands={[]}
            />
          </div>
        </>
      ) : (
        expanded && (
          <p role="status" className="px-3 pb-2 text-sm text-muted-foreground">
            {result
              ? result.error || t("GroupChat.sessionUnavailable")
              : t("Folder.common.loading")}
          </p>
        )
      )}
    </details>
  )
}
