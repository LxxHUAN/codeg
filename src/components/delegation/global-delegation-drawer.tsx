"use client"

import { useMemo, useState } from "react"
import { GitFork } from "lucide-react"
import { useFormatter, useTranslations } from "next-intl"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog"
import { useOpenConversationTurn } from "@/hooks/use-open-conversation-turn"
import { toErrorMessage } from "@/lib/app-error"
import {
  AGENT_LABELS,
  type DelegationObservabilityItem,
  type DelegationObservabilityStatus,
} from "@/lib/types"
import {
  DELEGATION_PAGE_SIZE,
  useDelegationObservability,
} from "./use-delegation-observability"

const STATUSES = [
  "running",
  "queued",
  "waiting_lock",
  "blocked_approval",
  "failed_retryable",
  "completed",
  "failed",
  "canceled",
] as const

const REASONS = {
  parallel_rollout_disabled: "parallelDisabled",
  max_parallel_is_one: "parallelLimitOne",
  sandbox_not_enforced_fail_closed: "sandboxRequired",
  workspace_lease_conflict: "workspaceLocked",
  delivery_unknown: "deliveryUnknown",
} as const
const AGENTS: Partial<Record<string, string>> = AGENT_LABELS
type GroupBy = "project" | "agent"
type Item = DelegationObservabilityItem

function groupItems(items: Item[], groupBy: GroupBy) {
  const groups = new Map<string, Item[]>()
  for (const item of items) {
    const key =
      groupBy === "project"
        ? String(item.folderId ?? item.projectName ?? "")
        : (item.agentType ?? "")
    const group = groups.get(key)
    if (group) group.push(item)
    else groups.set(key, [item])
  }
  return [...groups]
}

function sourceSlots(items: Item[]) {
  const counts = new Map<number, { used: number; limit: number }>()
  for (const item of items) {
    if (
      item.parentConversationId != null &&
      item.concurrencyUsed != null &&
      item.concurrencyLimit != null
    ) {
      counts.set(item.parentConversationId, {
        used: item.concurrencyUsed,
        limit: item.concurrencyLimit,
      })
    }
  }
  return [...counts]
}

export function GlobalDelegationDrawer() {
  const t = useTranslations("DelegationMonitor")
  const format = useFormatter()
  const openConversation = useOpenConversationTurn()
  const [open, setOpen] = useState(false)
  const [groupBy, setGroupBy] = useState<GroupBy>("project")
  const [status, setStatus] = useState<DelegationObservabilityStatus>()
  const [offset, setOffset] = useState(0)
  const { page, summary, failed, retry } = useDelegationObservability(
    open,
    status,
    offset
  )
  const groups = useMemo(
    () => groupItems(page?.items ?? [], groupBy),
    [page, groupBy]
  )
  const count = summary
    ? Object.values(summary).reduce((total, value) => total + value, 0)
    : 0

  function changeOpen(next: boolean) {
    if (next) setOffset(0)
    setOpen(next)
  }

  function labelForReason(reason: string) {
    return Object.prototype.hasOwnProperty.call(REASONS, reason)
      ? t(REASONS[reason as keyof typeof REASONS])
      : reason
  }

  async function navigate(
    id: number,
    turnKey?: string | null,
    roomId?: string | null,
    createdAt?: string
  ) {
    setOpen(false)
    try {
      await openConversation(id, turnKey, roomId, createdAt)
    } catch (error) {
      toast.error(toErrorMessage(error))
    }
  }

  return (
    <Dialog open={open} onOpenChange={changeOpen}>
      <DialogTrigger asChild>
        <Button
          size="xs"
          variant="ghost"
          aria-label={t("title")}
          title={t("title")}
        >
          <GitFork className="size-3.5" aria-hidden />
          {count > 0 && (
            <span className="rounded-full bg-primary/10 px-1.5 font-medium text-primary tabular-nums">
              {count}
            </span>
          )}
        </Button>
      </DialogTrigger>
      {open && (
        <DialogContent
          className="absolute inset-y-0 end-0 max-h-dvh w-full max-w-none grid-rows-[auto_minmax(0,1fr)_auto] gap-0 overflow-hidden rounded-none p-0 sm:max-w-md"
          aria-describedby={undefined}
        >
          <DialogHeader className="gap-3 border-b p-4">
            <DialogTitle>{t("title")}</DialogTitle>
            <div className="flex flex-wrap gap-2 text-xs">
              <select
                aria-label={t("groupBy")}
                className="rounded-md border bg-background px-2 py-1.5"
                value={groupBy}
                onChange={(event) =>
                  setGroupBy(
                    event.target.value === "agent" ? "agent" : "project"
                  )
                }
              >
                <option value="project">{t("byProject")}</option>
                <option value="agent">{t("byAgent")}</option>
              </select>
              <select
                aria-label={t("filterStatus")}
                className="rounded-md border bg-background px-2 py-1.5"
                value={status ?? ""}
                onChange={(event) => {
                  const value = event.target.value
                  setStatus(STATUSES.find((candidate) => candidate === value))
                  setOffset(0)
                }}
              >
                <option value="">{t("allStatuses")}</option>
                {STATUSES.map((value) => (
                  <option key={value} value={value}>
                    {t(value)}
                  </option>
                ))}
              </select>
            </div>
          </DialogHeader>
          <div className="min-h-0 space-y-4 overflow-y-auto p-4 text-sm">
            {failed && (
              <div
                role="alert"
                className="flex items-center justify-between gap-2"
              >
                <span>{t("loadError")}</span>
                <Button size="xs" variant="outline" onClick={retry}>
                  {t("retry")}
                </Button>
              </div>
            )}
            {!page && !failed && (
              <p role="status" className="text-muted-foreground">
                {t("loading")}
              </p>
            )}
            {page && groups.length === 0 && (
              <p className="text-muted-foreground">{t("empty")}</p>
            )}
            {groups.map(([key, items]) => {
              const first = items[0]
              const groupName =
                groupBy === "project"
                  ? (first.projectName ?? t("unassigned"))
                  : first.agentType
                    ? Object.prototype.hasOwnProperty.call(
                        AGENTS,
                        first.agentType
                      )
                      ? AGENTS[first.agentType]
                      : first.agentType
                    : t("unknownAgent")
              return (
                <section key={key} className="space-y-2">
                  <h3 className="font-semibold">{groupName}</h3>
                  {sourceSlots(items).map(([id, slots]) => (
                    <p className="text-xs text-muted-foreground" key={id}>
                      {t("conversationSlots", { id, ...slots })}
                    </p>
                  ))}
                  <ul className="space-y-2">
                    {items.map((item) => (
                      <li
                        key={`${item.kind}:${item.id}`}
                        className="space-y-1.5 rounded-md border px-3 py-2"
                      >
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="font-medium">{t(item.kind)}</span>
                          <span className="rounded bg-muted px-1.5 py-0.5 text-xs">
                            {t(item.status)}
                          </span>
                          <time
                            className="ms-auto text-xs text-muted-foreground"
                            dateTime={item.updatedAt}
                          >
                            {format.dateTime(new Date(item.updatedAt), {
                              dateStyle: "short",
                              timeStyle: "short",
                            })}
                          </time>
                        </div>
                        {item.degradationReason && (
                          <p className="break-words text-xs text-muted-foreground">
                            {t("degradation", {
                              reason: labelForReason(item.degradationReason),
                            })}
                          </p>
                        )}
                        {item.errorSummary && (
                          <p className="break-words text-xs text-destructive">
                            {t("error", {
                              reason: labelForReason(item.errorSummary),
                            })}
                          </p>
                        )}
                        <div className="flex flex-wrap gap-1">
                          {item.parentConversationId != null && (
                            <Button
                              size="xs"
                              variant="ghost"
                              onClick={() =>
                                void navigate(
                                  item.parentConversationId!,
                                  item.sourceTurnKey,
                                  item.roomId,
                                  item.updatedAt
                                )
                              }
                            >
                              {t(
                                item.sourceTurnKey
                                  ? "openSourceTurn"
                                  : "openSource"
                              )}
                            </Button>
                          )}
                          {item.childConversationId != null && (
                            <Button
                              size="xs"
                              variant="ghost"
                              onClick={() =>
                                void navigate(item.childConversationId!)
                              }
                            >
                              {t("openResult")}
                            </Button>
                          )}
                        </div>
                      </li>
                    ))}
                  </ul>
                </section>
              )
            })}
          </div>
          <footer className="flex justify-end gap-2 border-t p-3">
            <Button
              size="xs"
              variant="outline"
              disabled={offset === 0}
              onClick={() =>
                setOffset(Math.max(0, offset - DELEGATION_PAGE_SIZE))
              }
            >
              {t("previous")}
            </Button>
            <Button
              size="xs"
              variant="outline"
              disabled={page?.nextOffset == null}
              onClick={() =>
                page?.nextOffset != null && setOffset(page.nextOffset)
              }
            >
              {t("next")}
            </Button>
          </footer>
        </DialogContent>
      )}
    </Dialog>
  )
}
