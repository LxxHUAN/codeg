"use client"

import { useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import {
  isTodoVersionConflict,
  todoUndoConflictKey,
  toErrorMessage,
} from "@/lib/app-error"
import { getActiveTransportGeneration } from "@/lib/transport"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { ChevronDown } from "lucide-react"
import { useOpenConversationTurn } from "@/hooks/use-open-conversation-turn"
import {
  todoRebindConversationTurnEvent,
  todoUndoConversationTurnEvent,
  todoUpdateGoal,
} from "@/lib/api"
import type {
  TodoConversationTurnEventItem,
  TodoGoalDetail,
  TodoReviewTurnEventsRequest,
  TodoReviewTurnEventsResult,
} from "@/lib/types"
import { TodoAuditDiff, TodoGoalTombstoneDialog } from "./todo-audit-details"
import { TodoDispatchDialog } from "./todo-dispatch-dialog"
import { TodoSuggestionList } from "./todo-suggestions"
import { announceTodoChanged, todoRelationKey } from "./todo-shared"

type TurnEvent = TodoConversationTurnEventItem
type Translate = ReturnType<typeof useTranslations<"Todo">>
type ReviewItems = TodoReviewTurnEventsRequest["items"]
type ReviewState = ReviewItems[number]["state"]

const VISIBLE_PAGE_SIZE = 300

const riskLabels = {
  completed_or_reopened: "reviewRiskCompleted",
  switched_primary_goal: "reviewRiskSwitched",
  possible_wrong_project: "reviewRiskProject",
  locked_skipped: "reviewRiskLocked",
  version_conflict_or_omitted: "reviewRiskConflict",
} as const

const sourceLabels = {
  agent: "sessionOriginAgent",
  fallback: "sessionOriginSystemFallback",
  manual: "sessionOriginManual",
  suggestion: "suggestionAdopted",
  system: "sessionOriginSystem",
} as const

const stateLabels = {
  pending: "pending",
  reviewed: "reviewed",
  dismissed: "reviewDismissed",
  reverted: "sessionReverted",
} as const

function isHistoricalTurn(event: TurnEvent) {
  return (event.schemaVersion ?? 1) < 2
}

function stateOf(event: TurnEvent) {
  return event.revertedAt ? "reverted" : (event.reviewState ?? "pending")
}

function isReviewableTurn(event: TurnEvent) {
  return (
    !!event.signature && !event.revertedAt && event.reviewState === "pending"
  )
}

export function isPendingTurn(event: TurnEvent) {
  return !isHistoricalTurn(event) && stateOf(event) === "pending"
}

function projectKey(event: TurnEvent) {
  if (event.folderId != null) return String(event.folderId)
  return isHistoricalTurn(event) || event.folderId === undefined
    ? "unknown"
    : "unassigned"
}

function projectName(event: TurnEvent, t: Translate) {
  return (
    event.folderName ||
    (event.folderId != null
      ? `#${event.folderId}`
      : projectKey(event) === "unknown"
        ? t("reviewProjectUnknown")
        : t("unassigned"))
  )
}

function targetTitles(event: TurnEvent) {
  const titles = new Map<string, string>()
  for (const op of event.ops)
    if (op.goalId) titles.set(op.goalId, op.goalTitle ?? op.goalId)
  for (const id of [event.goalId, event.goalIdSnapshot])
    if (id) titles.set(id, event.goalTitle || titles.get(id) || id)
  for (const snapshot of [event.beforeSnapshot, event.afterSnapshot])
    for (const goal of snapshot?.goals ?? []) titles.set(goal.id, goal.title)
  return titles
}

interface EventActions {
  goals: TodoGoalDetail[]
  onSelect: (id: string) => void
  onRefresh: () => Promise<void>
  onChanged?: (goal: TodoGoalDetail) => void
}

function affectedFields(ev: TodoConversationTurnEventItem) {
  const fields = new Map<string, Set<string>>()
  const add = (id: string, field: string) => {
    if (!fields.has(id)) fields.set(id, new Set())
    fields.get(id)!.add(field)
  }
  for (const op of ev.ops) {
    const id = op.goalId ?? ev.goalId
    if (!id || op.op === "rebind" || op.op === "switch_goal") continue
    if (op.op === "create_goal") {
      for (const field of ["title", "description_md", "subgoals_md", "status"])
        add(id, field)
    } else if (op.op === "update_goal") {
      const fields = op.detail.trim()
        ? op.detail.split(",").map((field) => field.trim())
        : ev.relation === "complete"
          ? ["status"]
          : ["title", "description_md", "status"]
      for (const field of fields)
        if (["title", "description_md", "status"].includes(field))
          add(id, field)
    } else if (
      ["add_subgoals", "split_subgoal", "toggle_subgoal"].includes(op.op)
    ) {
      add(id, "subgoals_md")
    }
  }
  return fields
}

function TurnOperations({ event }: { event: TurnEvent }) {
  const t = useTranslations("Todo")
  return (
    <ul className="list-inside list-disc py-1 text-muted-foreground">
      {event.ops.map((op, i) => {
        const key = todoRelationKey(op.op)
        return (
          <li key={i}>
            {[key ? t(key) : op.op, op.goalTitle, op.detail]
              .filter(Boolean)
              .join(" · ")}
          </li>
        )
      })}
    </ul>
  )
}

export function TodoTurnCard({
  ev,
  goals,
  onSelect,
  onRefresh,
  onReview,
  onChanged,
  onOpenSource,
  onRedispatch,
  onSnapshot,
  selection,
  reviewBusy = false,
  titles,
}: EventActions & {
  ev: TurnEvent
  onReview?: (ev: TurnEvent, state: ReviewState) => Promise<void>
  onOpenSource?: () => Promise<void>
  onRedispatch?: (id: string) => void
  onSnapshot?: (id: string) => void
  selection?: { checked: boolean; onChange: (value: boolean) => void }
  reviewBusy?: boolean
  titles?: ReadonlyMap<string, string>
}) {
  const t = useTranslations("Todo")
  const [target, setTarget] = useState("")
  const [busy, setBusy] = useState(false)
  const backend = getActiveTransportGeneration()
  const live = () => backend === getActiveTransportGeneration()
  const goal = goals.find((g) => g.id === ev.goalId)
  const goalId = ev.goalId ?? ev.goalIdSnapshot
  const targets = useMemo(() => titles ?? targetTitles(ev), [ev, titles])
  const title =
    (goalId && targets.get(goalId)) || ev.goalTitle || t("sessionNoLinkedGoal")
  const deleted = onSnapshot
    ? [...targets].filter(([id]) => !goals.some((g) => g.id === id))
    : []
  const fieldsByGoal = useMemo(() => affectedFields(ev), [ev])
  const relation = todoRelationKey(ev.relation)
  const state = stateOf(ev)
  const omitted = ev.contextOmitted?.count ?? ev.omittedCount ?? 0
  const omittedReason = ev.contextOmitted?.reason
  const canMutateGoal = ev.source !== "system" || ev.ops.length > 0
  const run = async (action: () => Promise<void>) => {
    if (!live()) return
    setBusy(true)
    try {
      await action()
    } catch (error) {
      if (!live()) return
      if (isTodoVersionConflict(error)) {
        toast.error(t("goalWriteConflict"))
        void onRefresh()
      } else {
        const key = todoUndoConflictKey(error)
        toast.error(key ? t(key) : toErrorMessage(error))
      }
    } finally {
      setBusy(false)
    }
  }
  const lock = async () => {
    for (const [id, fields] of fieldsByGoal) {
      const affected = goals.find((g) => g.id === id)
      if (!affected) throw new Error(t("sessionNoLinkedGoal"))
      const locked = new Set(affected.lockedFields)
      if ([...fields].every((field) => locked.has(field))) continue
      const updated = await todoUpdateGoal(id, {
        lockedFields: [...new Set([...locked, ...fields])],
        ...(affected.writeVersion !== undefined && {
          expectedVersion: affected.writeVersion,
        }),
      })
      if (!live()) return
      onChanged?.(updated)
      announceTodoChanged({ source: "todo-page", goal: updated })
    }
    if (live()) await onReview?.(ev, "reviewed")
  }
  return (
    <article className="space-y-2 border-b px-3 py-3 text-xs [contain-intrinsic-size:auto_15rem] [content-visibility:auto]">
      <header className="flex flex-wrap items-center gap-2">
        {selection && (
          <Checkbox
            aria-label={t("reviewSelectEvent", { title: ev.summary || title })}
            checked={selection.checked}
            disabled={reviewBusy}
            onCheckedChange={(checked) => selection.onChange(checked === true)}
          />
        )}
        <div className="flex flex-wrap items-baseline gap-1 font-semibold">
          <span className="text-muted-foreground">{projectName(ev, t)}</span>
          <span aria-hidden>·</span>
          {goal ? (
            <button
              className="text-start text-primary hover:underline"
              onClick={() => onSelect(goal.id)}
            >
              {title}
            </button>
          ) : (
            <span>{title}</span>
          )}
        </div>
        {Object.entries(riskLabels).map(
          ([risk, label]) =>
            ev.riskFlags?.includes(risk) && (
              <span
                className="rounded border border-amber-500/50 px-1.5 text-foreground"
                key={risk}
              >
                {t(label)}
              </span>
            )
        )}
        {(!isHistoricalTurn(ev) || state !== "pending") && (
          <span className="ms-auto rounded bg-muted px-1.5">
            {t(stateLabels[state])}
          </span>
        )}
      </header>
      <div className="flex flex-wrap items-center gap-2 text-muted-foreground">
        <strong>{ev.conversationTitle || `#${ev.conversationId}`}</strong>
        <span>{relation ? t(relation) : ev.relation}</span>
        <time className="ms-auto" dateTime={ev.createdAt}>
          {new Date(ev.createdAt).toLocaleString()}
        </time>
      </div>
      <p className="whitespace-pre-wrap break-words">{ev.summary}</p>
      <TodoAuditDiff event={ev} />
      {(!!ev.contextOmitted || omitted > 0) && (
        <div className="text-muted-foreground">
          {omittedReason === "context_wait_500ms"
            ? t("turnSyncTimeout")
            : t("omittedContextItems", { count: omitted })}
        </div>
      )}
      {!!ev.skippedLocked.length && !ev.skippedLockedPreview?.length && (
        <div className="text-muted-foreground">
          {t("sessionSkippedLocked", { fields: ev.skippedLocked.join(", ") })}
        </div>
      )}
      {!!ev.ops.length && (
        <Collapsible>
          <CollapsibleTrigger className="group flex items-center gap-1 text-muted-foreground hover:text-foreground">
            <ChevronDown
              className="size-3 group-data-[state=closed]:-rotate-90 rtl:group-data-[state=closed]:rotate-90"
              aria-hidden
            />
            {t("reviewRawOperations")}
          </CollapsibleTrigger>
          <CollapsibleContent>
            <TurnOperations event={ev} />
          </CollapsibleContent>
        </Collapsible>
      )}
      {(onOpenSource || onRedispatch || deleted.length > 0) && (
        <div className="flex flex-wrap items-center gap-1">
          {onOpenSource && (
            <Button
              size="sm"
              variant="ghost"
              onClick={() => void run(onOpenSource)}
              disabled={busy}
            >
              {t("reviewOpenSource")}
            </Button>
          )}
          {goal && onRedispatch && (
            <Button
              size="sm"
              variant="outline"
              onClick={() => onRedispatch(goal.id)}
            >
              {t("reviewRedispatch")}
            </Button>
          )}
          {deleted.map(([id, name]) => (
            <Button
              size="sm"
              variant="outline"
              key={id}
              onClick={() => onSnapshot?.(id)}
            >
              {t("reviewViewTombstone", { title: name })}
            </Button>
          ))}
        </div>
      )}
      {!ev.revertedAt && (
        <fieldset
          disabled={busy || reviewBusy}
          className="flex flex-wrap items-center gap-1"
        >
          {onReview && (
            <>
              <Button
                size="sm"
                variant="outline"
                onClick={() => void run(() => onReview(ev, "reviewed"))}
              >
                {t("approve")}
              </Button>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => void run(() => onReview(ev, "dismissed"))}
              >
                {t("suggestionDismiss")}
              </Button>
              {canMutateGoal && (
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={!fieldsByGoal.size}
                  onClick={() => void run(lock)}
                >
                  {t("lockAffected")}
                </Button>
              )}
            </>
          )}
          {canMutateGoal && (
            <>
              <Button
                size="sm"
                variant="ghost"
                onClick={() =>
                  void run(async () => {
                    await todoUndoConversationTurnEvent({ eventId: ev.id })
                    if (!live()) return
                    await onRefresh()
                  })
                }
              >
                {t("sessionUndoTurn")}
              </Button>
              <select
                aria-label={t("sessionChooseGoal")}
                className="max-w-36 rounded border bg-background p-1"
                value={target}
                onChange={(e) => setTarget(e.target.value)}
              >
                <option value="">{t("sessionChooseGoal")}</option>
                {goals
                  .filter((g) => g.id !== ev.goalId)
                  .map((g) => (
                    <option value={g.id} key={g.id}>
                      {g.title}
                    </option>
                  ))}
              </select>
              <Button
                size="sm"
                variant="ghost"
                disabled={
                  !target ||
                  target === ev.goalId ||
                  !goals.some((g) => g.id === target)
                }
                onClick={() =>
                  void run(async () => {
                    await todoRebindConversationTurnEvent({
                      eventId: ev.id,
                      targetGoalId: target,
                    })
                    if (!live()) return
                    setTarget("")
                    await onRefresh()
                  })
                }
              >
                {t("sessionRebindGoal")}
              </Button>
            </>
          )}
        </fieldset>
      )}
    </article>
  )
}

export function TodoTriageView({
  events,
  onReviewEvents,
  hasMoreEvents,
  loadingEvents,
  onLoadMore,
  policyEnabled = false,
  ...actions
}: EventActions & {
  hasMoreEvents: boolean
  loadingEvents: boolean
  onLoadMore: () => void
  policyEnabled?: boolean
  events: TurnEvent[]
  onReviewEvents: (
    items: ReviewItems
  ) => Promise<TodoReviewTurnEventsResult | null>
}) {
  const t = useTranslations("Todo")
  const paging = useTranslations("DelegationMonitor")
  const openConversationTurn = useOpenConversationTurn()
  const backend = getActiveTransportGeneration()
  const [filters, setFilters] = useState({
    project: "",
    goal: "",
    risk: "",
    source: "",
    state: "",
  })
  const [selection, setSelection] = useState(() => new Map<string, string>())
  const [historyOpen, setHistoryOpen] = useState(false)
  const [page, setPage] = useState(0)
  const list = useRef<HTMLDivElement>(null)
  const [reviewing, setReviewing] = useState(false)
  const reviewInFlight = useRef(false)
  const [snapshotId, setSnapshotId] = useState<string | null>(null)
  const [dispatchId, setDispatchId] = useState<string | null>(null)
  const dispatchGoal = actions.goals.find((goal) => goal.id === dispatchId)

  const rows = useMemo(
    () =>
      events.map((event) => ({
        event,
        project: projectKey(event),
        titles: targetTitles(event),
      })),
    [events]
  )
  const filterOptions = useMemo(() => {
    const projects = new Map<string, string>()
    const goals = new Map<string, string>()
    const sources = new Map<string, string>()
    for (const { event, project, titles } of rows) {
      if (!projects.has(project)) projects.set(project, projectName(event, t))
      for (const [id, title] of titles) if (!goals.has(id)) goals.set(id, title)
      const key = sourceLabels[event.source as keyof typeof sourceLabels]
      sources.set(event.source, key ? t(key) : event.source)
    }
    return {
      project: [...projects],
      goal: [...goals],
      risk: Object.entries(riskLabels).map(([value, label]) => [
        value,
        t(label),
      ]),
      source: [...sources],
      state: (["pending", "reviewed", "dismissed"] as const).map((value) => [
        value,
        t(stateLabels[value]),
      ]),
    }
  }, [rows, t])
  const { current, historical } = useMemo(() => {
    const current: typeof rows = []
    const historical: typeof rows = []
    for (const row of rows) {
      const { event, project, titles } = row
      if (
        (filters.project && project !== filters.project) ||
        (filters.goal && !titles.has(filters.goal)) ||
        (filters.risk && !event.riskFlags?.includes(filters.risk)) ||
        (filters.source && event.source !== filters.source) ||
        (filters.state && (event.reviewState ?? "pending") !== filters.state)
      )
        continue
      if (isHistoricalTurn(event)) historical.push(row)
      else current.push(row)
    }
    return { current, historical }
  }, [rows, filters])
  const rowCount = current.length + (historyOpen ? historical.length : 0)
  const lastPage = Math.max(0, Math.ceil(rowCount / VISIBLE_PAGE_SIZE) - 1)
  const pageIndex = Math.min(page, lastPage)
  const { visibleCurrent, visibleHistorical } = useMemo(() => {
    const start = pageIndex * VISIBLE_PAGE_SIZE
    const end = start + VISIBLE_PAGE_SIZE
    return {
      visibleCurrent: current.slice(start, end),
      visibleHistorical: historyOpen
        ? historical.slice(
            Math.max(0, start - current.length),
            Math.max(0, end - current.length)
          )
        : [],
    }
  }, [current, historical, historyOpen, pageIndex])
  const selectable = useMemo(
    () =>
      [...visibleCurrent, ...visibleHistorical].flatMap(({ event }) =>
        isReviewableTurn(event) && event.signature
          ? [
              {
                eventId: event.id,
                signature: event.signature,
                state: "reviewed" as const,
              },
            ]
          : []
      ),
    [visibleCurrent, visibleHistorical]
  )
  const selected = selectable.filter(
    ({ eventId, signature }) => selection.get(eventId) === signature
  )
  const reviewBatch = selected.length ? selected : selectable
  const changePage = (index: number) => {
    setPage(index)
    setSelection(new Map())
    if (list.current) list.current.scrollTop = 0
  }
  const toggleHistory = (open: boolean) => {
    setHistoryOpen(open)
    if (open) {
      const firstHistoryPage = Math.floor(current.length / VISIBLE_PAGE_SIZE)
      if (pageIndex !== firstHistoryPage) changePage(firstHistoryPage)
    } else {
      const lastCurrentPage = Math.max(
        0,
        Math.ceil(current.length / VISIBLE_PAGE_SIZE) - 1
      )
      if (pageIndex > lastCurrentPage) changePage(lastCurrentPage)
    }
  }
  const applyReview = async (items: ReviewItems) => {
    if (
      !items.length ||
      reviewInFlight.current ||
      backend !== getActiveTransportGeneration()
    )
      return
    reviewInFlight.current = true
    setReviewing(true)
    try {
      const result = await onReviewEvents(items)
      if (!result || backend !== getActiveTransportGeneration()) return
      const failed = result.skipped.filter(
        ({ reason }) => reason !== "unchanged" && reason !== "duplicate"
      )
      if (failed.length)
        toast.error(t("reviewSkipped", { count: failed.length }))
      setSelection((current) => {
        const next = new Map(current)
        for (const id of result.updated) next.delete(id)
        return next
      })
    } catch (error) {
      if (backend === getActiveTransportGeneration())
        toast.error(toErrorMessage(error))
    } finally {
      reviewInFlight.current = false
      if (backend === getActiveTransportGeneration()) setReviewing(false)
    }
  }
  const review = (event: TurnEvent, state: ReviewState) =>
    event.signature
      ? applyReview([{ eventId: event.id, signature: event.signature, state }])
      : Promise.resolve()
  const renderCard = ({ event, titles }: (typeof rows)[number]) => {
    const { id, signature } = event
    const reviewable = isReviewableTurn(event)
    return (
      <TodoTurnCard
        key={id}
        ev={event}
        titles={titles}
        {...actions}
        reviewBusy={reviewing}
        onReview={reviewable ? review : undefined}
        onOpenSource={() =>
          openConversationTurn(
            event.conversationId,
            event.sourceTurnKey || event.turnKey,
            event.roomId,
            event.createdAt
          )
        }
        onRedispatch={policyEnabled ? setDispatchId : undefined}
        onSnapshot={setSnapshotId}
        selection={
          reviewable && signature
            ? {
                checked: selection.get(id) === signature,
                onChange: (checked) =>
                  setSelection((current) => {
                    const next = new Map(current)
                    if (checked) next.set(id, signature)
                    else next.delete(id)
                    return next
                  }),
              }
            : undefined
        }
      />
    )
  }
  const labels = {
    project: t("folder"),
    goal: t("reviewGoal"),
    risk: t("reviewRisk"),
    source: t("origin"),
    state: t("reviewState"),
  }
  return (
    <div ref={list} className="min-h-0 min-w-0 flex-1 overflow-auto">
      {policyEnabled && <TodoSuggestionList className="p-3" />}
      <div className="space-y-2 border-b bg-muted/30 p-3 text-xs">
        <div className="flex flex-wrap gap-2">
          {(Object.keys(labels) as (keyof typeof labels)[]).map((filter) => (
            <label key={filter} className="grid min-w-24 gap-1">
              {labels[filter]}
              <select
                value={filters[filter]}
                className="max-w-48 rounded border bg-background p-1"
                onChange={(event) => {
                  setFilters({ ...filters, [filter]: event.target.value })
                  setPage(0)
                  setSelection(new Map())
                }}
              >
                <option value="">{t("all")}</option>
                {filterOptions[filter].map(([value, label]) => (
                  <option key={value} value={value}>
                    {label}
                  </option>
                ))}
              </select>
            </label>
          ))}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <label className="flex items-center gap-2">
            <Checkbox
              aria-label={t("reviewSelectPage")}
              checked={
                selected.length > 0 &&
                (selected.length === selectable.length || "indeterminate")
              }
              disabled={reviewing || !selectable.length}
              onCheckedChange={(checked) =>
                setSelection(
                  checked === true
                    ? new Map(
                        selectable.map(({ eventId, signature }) => [
                          eventId,
                          signature,
                        ])
                      )
                    : new Map()
                )
              }
            />
            {t("reviewSelectPage")}
          </label>
          <Button
            size="sm"
            variant="outline"
            disabled={reviewing || !reviewBatch.length}
            onClick={() => void applyReview(reviewBatch)}
          >
            {t(selected.length ? "reviewMarkSelected" : "reviewMarkPage", {
              count: reviewBatch.length,
            })}
          </Button>
        </div>
      </div>
      {visibleCurrent.map(renderCard)}
      {historical.length > 0 && (
        <Collapsible open={historyOpen} onOpenChange={toggleHistory}>
          <CollapsibleTrigger className="group flex w-full items-center gap-1 border-b bg-muted/40 px-3 py-2 text-start text-xs font-semibold">
            <ChevronDown
              className="size-3 group-data-[state=closed]:-rotate-90 rtl:group-data-[state=closed]:rotate-90"
              aria-hidden
            />
            {t("reviewHistory")} · {historical.length}
          </CollapsibleTrigger>
          <CollapsibleContent>
            {visibleHistorical.map(renderCard)}
          </CollapsibleContent>
        </Collapsible>
      )}
      {!current.length && !historical.length && (
        <p className="p-3 text-xs text-muted-foreground">{t("reviewEmpty")}</p>
      )}
      {(lastPage > 0 || hasMoreEvents) && (
        <div className="flex flex-wrap items-center gap-2 px-3 py-1.5 text-xs">
          {lastPage > 0 && (
            <>
              <Button
                size="sm"
                variant="outline"
                disabled={pageIndex === 0}
                onClick={() => changePage(pageIndex - 1)}
              >
                {paging("previous")}
              </Button>
              <span
                aria-live="polite"
                className="tabular-nums text-muted-foreground"
              >
                {pageIndex + 1} / {lastPage + 1}
              </span>
              <Button
                size="sm"
                variant="outline"
                disabled={pageIndex === lastPage}
                onClick={() => changePage(pageIndex + 1)}
              >
                {paging("next")}
              </Button>
            </>
          )}
          {hasMoreEvents && pageIndex === lastPage && (
            <Button
              variant="ghost"
              disabled={loadingEvents}
              onClick={onLoadMore}
            >
              {t("sessionShowAllEvents")}
            </Button>
          )}
        </div>
      )}
      {snapshotId && (
        <TodoGoalTombstoneDialog
          key={snapshotId}
          goalId={snapshotId}
          onClose={() => setSnapshotId(null)}
        />
      )}
      {policyEnabled && dispatchGoal && (
        <TodoDispatchDialog
          goal={dispatchGoal}
          subgoalIndex={null}
          policyEnabled
          open
          onOpenChange={(open) => {
            if (!open) setDispatchId(null)
          }}
          onGoalChanged={(goal) => actions.onChanged?.(goal)}
          onRefreshGoal={actions.onRefresh}
        />
      )}
    </div>
  )
}
