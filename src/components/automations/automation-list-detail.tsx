"use client"

import { Fragment, useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import {
  CalendarClock,
  Clock,
  CirclePlay,
  Folder,
  GitBranch,
  Loader2,
  MoreHorizontal,
  MousePointerClick,
  Pencil,
  Play,
  Power,
  PowerOff,
  RotateCw,
  SlidersHorizontal,
  SquareArrowOutUpRight,
  SquareKanban,
  Trash2,
  X,
} from "lucide-react"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useTabActions } from "@/contexts/tab-context"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useAgentVocabulary } from "@/hooks/use-agent-vocabulary"
import { ScheduleLabel } from "./schedule-label"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { AgentIcon } from "@/components/agent-icon"
import { Button } from "@/components/ui/button"
import { Badge } from "@/components/ui/badge"
import { Switch } from "@/components/ui/switch"
import { ScrollArea } from "@/components/ui/scroll-area"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import {
  automationCancelRun,
  automationRunNow,
  automationRuns,
  automationSetEnabled,
} from "@/lib/api"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import { cn } from "@/lib/utils"
import type { Automation, AutomationRun } from "@/lib/types"

const AUTOMATION_CHANGED_EVENT = "automation://changed"

const STATUS_STYLES: Record<string, string> = {
  running: "bg-primary/10 text-primary",
  succeeded: "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400",
  failed: "bg-destructive/10 text-destructive",
  cancelled: "bg-muted text-muted-foreground",
  skipped: "bg-muted text-muted-foreground",
}

function StatusChip({ status }: { status: string | null }) {
  const t = useTranslations("Automations")
  if (!status) return null
  const label =
    {
      running: t("statusRunning"),
      succeeded: t("statusSucceeded"),
      failed: t("statusFailed"),
      cancelled: t("statusCancelled"),
      skipped: t("statusSkipped"),
    }[status] ?? status
  return (
    <span
      className={cn(
        "inline-flex h-5 shrink-0 items-center rounded-full px-2 text-[0.6875rem] font-medium",
        STATUS_STYLES[status] ?? "bg-muted text-muted-foreground"
      )}
    >
      {label}
    </span>
  )
}

// Compact, i18n-free relative time ("now"/"5m"/"2h"/"3d"/"2mo"/"1y"), matching
// the sidebar conversation list's style. Absolute time rides in the title attr.
function formatRelative(iso: string | null, now: number): string {
  if (!iso) return "—"
  const ts = Date.parse(iso)
  if (Number.isNaN(ts)) return "—"
  const sec = Math.max(0, Math.round((now - ts) / 1000))
  if (sec < 45) return "now"
  const min = Math.round(sec / 60)
  if (min < 60) return `${min}m`
  const hr = Math.round(min / 60)
  if (hr < 24) return `${hr}h`
  const day = Math.round(hr / 24)
  if (day < 30) return `${day}d`
  const mo = Math.round(day / 30)
  if (mo < 12) return `${mo}mo`
  return `${Math.round(mo / 12)}y`
}

// Forward-looking sibling of formatRelative ("1m"/"3h"/"2d") for the next run.
// Floors at 1m so an imminent run never renders as "0m".
function formatRelativeFuture(iso: string | null, now: number): string {
  if (!iso) return "—"
  const ts = Date.parse(iso)
  if (Number.isNaN(ts)) return "—"
  const sec = Math.max(0, Math.round((ts - now) / 1000))
  const min = Math.max(1, Math.round(sec / 60))
  if (min < 60) return `${min}m`
  const hr = Math.round(min / 60)
  if (hr < 24) return `${hr}h`
  const day = Math.round(hr / 24)
  if (day < 30) return `${day}d`
  const mo = Math.round(day / 30)
  if (mo < 12) return `${mo}mo`
  return `${Math.round(mo / 12)}y`
}

function formatDuration(
  startIso: string | null,
  endIso: string | null
): string {
  if (!startIso || !endIso) return "—"
  const start = Date.parse(startIso)
  const end = Date.parse(endIso)
  if (Number.isNaN(start) || Number.isNaN(end) || end < start) return "—"
  const sec = Math.round((end - start) / 1000)
  if (sec < 60) return `${sec}s`
  const min = Math.floor(sec / 60)
  const rem = sec % 60
  if (min < 60) return rem ? `${min}m ${rem}s` : `${min}m`
  const hr = Math.floor(min / 60)
  return `${hr}h ${min % 60}m`
}

// Absolute local date-time for run-history rows; null/invalid → "—".
function formatDateTime(iso: string | null): string {
  if (!iso) return "—"
  const ts = Date.parse(iso)
  if (Number.isNaN(ts)) return "—"
  return new Date(ts).toLocaleString()
}

// A single status dot riding the agent icon, mirroring the sidebar conversation
// row. It blends two facts: a disabled automation reads muted regardless of
// history; an enabled one is colored by its last run (emerald when it has never
// run yet, i.e. "ready").
const RUN_STATUS_DOT: Record<string, string> = {
  running: "bg-amber-500",
  succeeded: "bg-emerald-500",
  failed: "bg-destructive",
  cancelled: "bg-muted-foreground/50",
  skipped: "bg-muted-foreground/50",
}

// Run-history timeline node tint per status — colors the node ring and the
// trigger icon inside it; falls back to a neutral border for unknown states.
const RUN_NODE_RING: Record<string, string> = {
  running: "border-amber-500/50 text-amber-600 dark:text-amber-400",
  succeeded: "border-emerald-500/50 text-emerald-600 dark:text-emerald-400",
  failed: "border-destructive/50 text-destructive",
  cancelled: "border-border text-muted-foreground",
  skipped: "border-border text-muted-foreground",
}

function AutomationDot({
  enabled,
  status,
}: {
  enabled: boolean
  status: string | null
}) {
  const color = !enabled
    ? "bg-muted-foreground/40"
    : status
      ? (RUN_STATUS_DOT[status] ?? "bg-emerald-500")
      : "bg-emerald-500"
  return (
    <span
      className={cn(
        "block size-1.5 rounded-full ring-2 ring-background",
        color
      )}
      aria-hidden="true"
    />
  )
}

/**
 * One automation row: agent mark with its run-state dot, the name, the next /
 * last run time, and the ⋯ menu (also on right-click). Exported for the aux
 * panel's automations tab, which lists the active project's automations with
 * the very same row.
 */
export function AutomationListItem({
  automation,
  now,
  selected,
  onSelect,
  onRunNow,
  onToggleEnabled,
  onEdit,
  onDelete,
}: {
  automation: Automation
  now: number
  selected: boolean
  onSelect: () => void
  onRunNow: () => void
  onToggleEnabled: () => void
  onEdit: () => void
  onDelete: () => void
}) {
  const t = useTranslations("Automations")
  const [confirmOpen, setConfirmOpen] = useState(false)
  const [menuOpen, setMenuOpen] = useState(false)
  const isSchedule = automation.trigger_kind === "schedule" && !!automation.cron
  const isRunning = automation.last_run_status === "running"
  const showNextIn =
    isSchedule && automation.enabled && !!automation.next_run_at
  const timeLabel = showNextIn
    ? t("nextIn", { rel: formatRelativeFuture(automation.next_run_at, now) })
    : automation.last_run_at
      ? formatRelative(automation.last_run_at, now)
      : null

  // The row's quick actions, authored once so the ⋯ dropdown and the right-click
  // context menu render exactly the same set (the user asked for parity).
  const actions: Array<{
    key: string
    icon: React.ReactNode
    label: string
    onSelect: () => void
    variant?: "destructive"
    separatorBefore?: boolean
  }> = [
    {
      key: "run",
      icon: <Play className="size-3.5" aria-hidden="true" />,
      label: t("runNow"),
      onSelect: onRunNow,
    },
    {
      key: "toggle",
      icon: automation.enabled ? (
        <PowerOff className="size-3.5" aria-hidden="true" />
      ) : (
        <Power className="size-3.5" aria-hidden="true" />
      ),
      label: automation.enabled ? t("disable") : t("enable"),
      onSelect: onToggleEnabled,
    },
    {
      key: "edit",
      icon: <Pencil className="size-3.5" aria-hidden="true" />,
      label: t("edit"),
      onSelect: onEdit,
    },
    {
      key: "delete",
      icon: <Trash2 className="size-3.5" aria-hidden="true" />,
      label: t("delete"),
      // Let the menu close (and restore focus) before the dialog mounts —
      // opening synchronously races focus restoration and self-dismisses.
      onSelect: () => setTimeout(() => setConfirmOpen(true), 0),
      variant: "destructive",
      separatorBefore: true,
    },
  ]

  // Render the shared actions into either menu's item/separator components.
  const renderActions = (
    Item: React.ElementType,
    Separator: React.ElementType
  ) =>
    actions.map((a) => (
      <Fragment key={a.key}>
        {a.separatorBefore ? <Separator /> : null}
        <Item variant={a.variant} onSelect={a.onSelect}>
          {a.icon}
          {a.label}
        </Item>
      </Fragment>
    ))

  return (
    <li>
      <ContextMenu>
        <ContextMenuTrigger asChild>
          <div
            className={cn(
              // The border is always in the box (transparent when unselected)
              // so selecting a row never shifts its height by 2px.
              "group flex h-8 w-full items-center rounded-full border pr-1 transition-colors",
              // Selection can't lean on fill alone: in the light theme
              // `--accent` and `--muted` are the SAME token value
              // (oklch(0.97)), so `bg-accent` on the muted list panel is a
              // ~0.02 lightness difference — invisible. The outline carries the
              // signal instead (boosted by ws-chrome-border over a background
              // image), and ws-msg-chip keeps the fill translucent there so the
              // row doesn't punch an opaque hole in the picture. Unselected
              // rows stay off the chip so their layered hover:bg-* keeps
              // working — the chip's unlayered background would swallow it.
              selected
                ? "border-border ws-chrome-border bg-accent ws-msg-chip"
                : "border-transparent hover:bg-accent/60"
            )}
          >
            <button
              type="button"
              onClick={onSelect}
              className="flex h-full min-w-0 flex-1 items-center gap-2.5 rounded-full pl-2 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
            >
              <span className="relative flex size-5 shrink-0 items-center justify-center">
                <AgentIcon
                  agentType={automation.agent_type}
                  className="size-4"
                />
                <span className="absolute -right-0.5 -bottom-0.5">
                  <AutomationDot
                    enabled={automation.enabled}
                    status={automation.last_run_status}
                  />
                </span>
              </span>
              <span
                className={cn(
                  "min-w-0 flex-1 truncate text-sm",
                  automation.enabled
                    ? "font-medium"
                    : "font-normal text-muted-foreground"
                )}
              >
                {automation.name}
              </span>
            </button>

            <div className="flex shrink-0 items-center gap-0.5 pl-1">
              {/* Time yields to the ⋯ affordance on hover, keyboard focus, or
                  while the menu is open — mirroring the conversation row. */}
              <span
                className={cn(
                  "flex items-center group-hover:hidden group-focus-within:hidden",
                  menuOpen && "hidden"
                )}
              >
                {isRunning ? (
                  // Turned on a span, not the icon (an SVG's turn lays the
                  // page out every frame; see the sidebar's running badge).
                  <span className="inline-flex animate-spin" aria-hidden="true">
                    <Loader2 className="size-3.5 text-amber-600 dark:text-amber-400" />
                  </span>
                ) : timeLabel ? (
                  <span
                    className={cn(
                      "shrink-0 tabular-nums text-[0.71875rem]",
                      selected
                        ? "font-medium text-muted-foreground"
                        : "text-muted-foreground/70"
                    )}
                  >
                    {timeLabel}
                  </span>
                ) : null}
              </span>

              <DropdownMenu onOpenChange={setMenuOpen}>
                <DropdownMenuTrigger asChild>
                  {/* Hidden when idle (the time sits in its place); reveals on
                      hover, on keyboard focus entering the row, and while open.
                      justify-end flushes the glyph to the time's right edge;
                      no hover/open fill — only the icon color shifts. */}
                  <Button
                    variant="ghost"
                    size="icon-xs"
                    className="hidden justify-end text-muted-foreground/80 hover:bg-transparent hover:text-foreground group-hover:flex group-focus-within:flex aria-expanded:bg-transparent data-[state=open]:flex dark:hover:bg-transparent"
                    aria-label={t("moreActions")}
                  >
                    <MoreHorizontal className="size-4" aria-hidden="true" />
                  </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end" className="w-40">
                  {renderActions(DropdownMenuItem, DropdownMenuSeparator)}
                </DropdownMenuContent>
              </DropdownMenu>
            </div>
          </div>
        </ContextMenuTrigger>
        {/* Right-click anywhere on the row opens the same actions as ⋯. */}
        <ContextMenuContent className="w-40">
          {renderActions(ContextMenuItem, ContextMenuSeparator)}
        </ContextMenuContent>
      </ContextMenu>

      <AlertDialog open={confirmOpen} onOpenChange={setConfirmOpen}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t("deleteTitle")}</AlertDialogTitle>
            <AlertDialogDescription>
              {t("deleteDescription")}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("cancel")}</AlertDialogCancel>
            <AlertDialogAction onClick={onDelete}>
              {t("delete")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </li>
  )
}

// One fact — icon + uppercase label on top, value below. Deliberately NOT a
// card: these live inside the overview Section, and boxing each of six
// facts inside an already-boxed section read as card-in-card confetti. Grid
// spacing alone separates them.
function StatItem({
  icon,
  label,
  children,
  className,
}: {
  icon: React.ReactNode
  label: string
  children: React.ReactNode
  className?: string
}) {
  return (
    <div className={cn("flex min-w-0 flex-col gap-1", className)}>
      <div className="flex items-center gap-1.5 text-muted-foreground [&>svg]:size-3.5">
        {icon}
        <span className="text-[0.6875rem] font-medium uppercase tracking-wide">
          {label}
        </span>
      </div>
      <div className="min-w-0 text-sm">{children}</div>
    </div>
  )
}

/**
 * A titled block inside the detail panel. Deliberately NOT a card: the panel
 * already draws the outer boundary, so boxing each block again would stack
 * three borders (panel → card → stat). A rule above the title carries the
 * separation instead; the top rule doubles as the divider from the block above.
 */
function Section({
  title,
  action,
  children,
}: {
  title: string
  /** Optional trailing control on the title row (e.g. run history's refresh). */
  action?: React.ReactNode
  children: React.ReactNode
}) {
  return (
    <section className="flex flex-col gap-3 border-t border-border ws-chrome-border pt-4">
      <div className="flex items-center justify-between gap-2">
        <h3 className="text-[0.6875rem] font-medium uppercase tracking-wide text-muted-foreground">
          {title}
        </h3>
        {action}
      </div>
      {children}
    </section>
  )
}

/**
 * The selected automation: its schedule, prompt and run history. Exported for
 * the aux panel's automations tab, which drills into the same view — narrow
 * there, which the `@container` grid below is already built for.
 */
export function AutomationDetail({
  automation,
  refetch,
  onEdit,
  onConversationOpened,
}: {
  automation: Automation
  refetch: () => Promise<void>
  onEdit: () => void
  /** Called after a run's conversation has been opened in the workspace — the
   *  aux panel closes its mobile drawer here, which would otherwise cover the
   *  conversation it just opened. */
  onConversationOpened?: () => void
}) {
  const t = useTranslations("Automations")
  const folders = useAppWorkspaceStore((s) => s.folders)
  const [busy, setBusy] = useState(false)

  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true)
    try {
      await fn()
      await refetch()
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }

  const folderName =
    folders.find((f) => f.id === automation.root_folder_id)?.name ?? "—"
  // `config` is serialized from an opaque JSON column and falls back to `null`
  // on the backend if the stored blob fails to parse — guard every read so a
  // malformed automation degrades gracefully instead of throwing during render
  // (which, with no error boundary on this route, white-screens the whole app).
  const config = automation.config ?? null
  const labels = config?.label_snapshot
  const configEntries = Object.entries(config?.config_values ?? {})
  // `label_snapshot` freezes whatever the agent CALLED these when the
  // automation was saved — deliberately, so the badges survive the agent being
  // uninstalled. For an agent that hardcodes one language that also freezes the
  // language, and for every automation saved before this existed. Resolve from
  // the stable ids first, fall back to the frozen label, then to the raw id.
  const vocabulary = useAgentVocabulary(automation.agent_type)
  const isSchedule = automation.trigger_kind === "schedule" && !!automation.cron

  return (
    <ScrollArea className="h-full">
      <div className="@container flex w-full flex-col gap-4 p-4">
        {/* Title block: name + last-run status on the left, the enable toggle
            on the right, then the primary actions on their own row. The actions
            used to sit between the prompt and the run-history cards, where they
            read as belonging to neither. */}
        <div className="flex flex-col gap-3">
          {/* Narrower than @md — the aux panel's tab, or a squeezed detail
              pane — the name wraps onto a second line instead of losing its
              end to an ellipsis, and the switch drops its visible word (its
              own accessible name says the same) to leave the name the room. */}
          <div className="flex items-start justify-between gap-3">
            <div className="flex min-w-0 items-center gap-2">
              <h2
                className="truncate text-lg font-semibold @max-md:line-clamp-2 @max-md:whitespace-normal @max-md:break-words"
                title={automation.name}
              >
                {automation.name}
              </h2>
              <StatusChip status={automation.last_run_status} />
            </div>
            <label className="flex shrink-0 items-center gap-2 text-xs text-muted-foreground">
              <span className="@max-md:sr-only">
                {automation.enabled ? t("enabled") : t("statusDisabled")}
              </span>
              <Switch
                checked={automation.enabled}
                disabled={busy}
                onCheckedChange={(v) =>
                  run(() => automationSetEnabled(automation.id, v))
                }
                aria-label={t("enabled")}
              />
            </label>
          </div>
          <div className="flex gap-2">
            <Button
              size="sm"
              className="h-8 gap-1.5 rounded-full px-3.5 text-[0.8125rem]"
              onClick={() => run(() => automationRunNow(automation.id))}
              disabled={busy}
            >
              <Play className="size-3.5" aria-hidden="true" />
              {t("runNow")}
            </Button>
            <Button
              size="sm"
              variant="outline"
              className="h-8 gap-1.5 rounded-full px-3.5 text-[0.8125rem]"
              onClick={onEdit}
            >
              <Pencil className="size-3.5" aria-hidden="true" />
              {t("edit")}
            </Button>
          </div>
        </div>

        <Section title={t("sectionSchedule")}>
          <div className="grid grid-cols-1 gap-x-4 gap-y-4 @sm:grid-cols-2 @xl:grid-cols-3">
            <StatItem
              icon={isSchedule ? <CalendarClock /> : <MousePointerClick />}
              label={t("trigger")}
            >
              {isSchedule && automation.cron ? (
                <span className="flex flex-col gap-0.5">
                  <ScheduleLabel cron={automation.cron} />
                  <span className="font-mono text-xs text-muted-foreground">
                    {automation.cron}
                  </span>
                </span>
              ) : (
                t("manual")
              )}
            </StatItem>
            <StatItem
              icon={
                <AgentIcon
                  agentType={automation.agent_type}
                  className="size-3.5"
                />
              }
              label={t("agent")}
            >
              <span className="block truncate">
                {labels?.agent_label ?? automation.agent_type}
              </span>
            </StatItem>
            <StatItem icon={<Folder />} label={t("folder")}>
              <span className="block truncate">
                {labels?.folder_label ?? folderName}
              </span>
            </StatItem>
            {config?.action === "enqueue_task" ? (
              // Isolation/branch never apply to enqueued tasks (the work-task
              // engine mints the worktree); show what firing does instead.
              <StatItem icon={<SquareKanban />} label={t("sectionAction")}>
                {t("actionEnqueueTask")}
              </StatItem>
            ) : (
              <StatItem icon={<GitBranch />} label={t("isolation")}>
                <span className="block">
                  {automation.isolation === "worktree_per_run"
                    ? t("isolationWorktree")
                    : t("isolationShared")}
                  {automation.isolation === "shared_in_root" &&
                  automation.branch ? (
                    <span className="ml-1 font-mono text-xs text-muted-foreground">
                      {automation.branch}
                    </span>
                  ) : null}
                </span>
              </StatItem>
            )}
            {isSchedule ? (
              <StatItem icon={<Clock />} label={t("nextRun")}>
                {automation.next_run_at
                  ? new Date(automation.next_run_at).toLocaleString()
                  : "—"}
              </StatItem>
            ) : null}
            {config?.mode_id || configEntries.length > 0 ? (
              <StatItem icon={<SlidersHorizontal />} label={t("config")}>
                <div className="flex flex-wrap gap-1">
                  {config?.mode_id ? (
                    <Badge variant="outline" className="text-[0.625rem]">
                      {vocabulary.modeLabel(
                        config.mode_id,
                        labels?.mode_label ?? config.mode_id
                      )}
                    </Badge>
                  ) : null}
                  {configEntries.map(([k, v]) => (
                    <Badge
                      key={k}
                      variant="outline"
                      className="text-[0.625rem]"
                    >
                      {vocabulary.configValueLabel(
                        k,
                        v,
                        labels?.config_labels?.[k] ?? v
                      )}
                    </Badge>
                  ))}
                </div>
              </StatItem>
            ) : null}
          </div>
        </Section>

        <Section title={t("sectionPrompt")}>
          <p className="whitespace-pre-wrap text-sm text-foreground/90">
            {config?.display_text || "—"}
          </p>
        </Section>

        <RunHistory
          key={automation.id}
          automation={automation}
          onChanged={refetch}
          onConversationOpened={onConversationOpened}
        />
      </div>
    </ScrollArea>
  )
}

function RunHistory({
  automation,
  onChanged,
  onConversationOpened,
}: {
  automation: Automation
  onChanged: () => Promise<void>
  onConversationOpened?: () => void
}) {
  const t = useTranslations("Automations")
  const { openTab } = useTabActions()
  const { openConversations } = useWorkbenchRoute()
  const [runs, setRuns] = useState<AutomationRun[]>([])
  const [loading, setLoading] = useState(true)
  const reqRef = useRef(0)

  const load = useCallback(async () => {
    const id = ++reqRef.current
    try {
      const list = await automationRuns(automation.id)
      if (id === reqRef.current) {
        setRuns(list)
      }
    } catch {
      // keep the previous list on transient error
    } finally {
      if (id === reqRef.current) setLoading(false)
    }
  }, [automation.id])

  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- loading flag for the fetch + subscription below
    setLoading(true)
    void load()
    let unsub: (() => void) | undefined
    let cancelled = false
    void subscribe(AUTOMATION_CHANGED_EVENT, () => {
      void load()
    }).then((u: () => void) => {
      if (cancelled) u()
      else unsub = u
    })
    // A run that settled while the WS was disconnected drops its event (the
    // broadcaster skips when receiver_count == 0), so re-load on reconnect to
    // clear a stale "running" row. No-op on desktop IPC.
    const offReconnect = onTransportReconnect(() => {
      void load()
    })
    return () => {
      cancelled = true
      unsub?.()
      offReconnect?.()
    }
  }, [load])

  const viewConversation = (r: AutomationRun) => {
    // Worktree runs live in their own folder; shared runs in the automation's
    // root. Bail rather than open folderId 0 (a structurally broken tab) if
    // neither resolves. openConversations() also covers re-selecting the
    // already-active tab, which wouldn't change activeTabId.
    const folderId = r.worktree_folder_id ?? automation.root_folder_id
    if (r.conversation_id == null || folderId == null) return
    openConversations()
    openTab(folderId, r.conversation_id, automation.agent_type)
    onConversationOpened?.()
  }

  const cancel = async (r: AutomationRun) => {
    try {
      await automationCancelRun(r.id)
      await load()
      await onChanged()
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    }
  }

  return (
    // A titled Section like the others: it used to be the one block on the page
    // with no boundary at all, which over a background image read as loose text
    // floating on the photo.
    <Section
      title={t("runHistory")}
      action={
        <Button
          size="icon"
          variant="ghost"
          className="-my-1 h-6 w-6 text-muted-foreground"
          onClick={() => void load()}
          title={t("refresh")}
          aria-label={t("refresh")}
        >
          <RotateCw className="h-3.5 w-3.5" aria-hidden="true" />
        </Button>
      }
    >
      {loading && runs.length === 0 ? (
        <div className="flex items-center gap-2 text-xs text-muted-foreground">
          <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
        </div>
      ) : runs.length === 0 ? (
        <p className="text-xs text-muted-foreground">{t("noRuns")}</p>
      ) : (
        <ol className="flex flex-col">
          {runs.map((r, i) => (
            <li key={r.id} className="flex gap-3">
              {/* Rail: a status-tinted node + a connector line down to the next
                  run. The connector is omitted on the last item so the line
                  terminates at the final node. */}
              <div className="flex flex-col items-center">
                <span
                  className={cn(
                    "z-10 flex size-7 shrink-0 items-center justify-center rounded-full border-2 bg-background",
                    RUN_NODE_RING[r.status ?? ""] ??
                      "border-border text-muted-foreground"
                  )}
                >
                  {r.trigger === "manual" ? (
                    <CirclePlay className="size-3.5" aria-hidden="true" />
                  ) : (
                    <Clock className="size-3.5" aria-hidden="true" />
                  )}
                </span>
                {i < runs.length - 1 ? (
                  <span className="w-px flex-1 bg-border" aria-hidden="true" />
                ) : null}
              </div>

              <div
                className={cn(
                  "flex min-w-0 flex-1 flex-col gap-0.5",
                  i < runs.length - 1 && "pb-5"
                )}
              >
                <div className="flex items-center gap-2">
                  <StatusChip status={r.status} />
                  {r.conversation_id != null ? (
                    <Button
                      size="icon"
                      variant="ghost"
                      className="size-6 shrink-0 text-muted-foreground"
                      onClick={() => viewConversation(r)}
                      title={t("viewConversation")}
                      aria-label={t("viewConversation")}
                    >
                      <SquareArrowOutUpRight
                        className="h-3.5 w-3.5"
                        aria-hidden="true"
                      />
                    </Button>
                  ) : null}
                  {r.status === "running" ? (
                    <Button
                      size="icon"
                      variant="ghost"
                      className="size-6 shrink-0 text-muted-foreground hover:text-destructive"
                      onClick={() => void cancel(r)}
                      title={t("cancelRun")}
                      aria-label={t("cancelRun")}
                    >
                      <X className="h-3.5 w-3.5" aria-hidden="true" />
                    </Button>
                  ) : null}
                  <span
                    className="min-w-0 flex-1 truncate text-xs tabular-nums text-muted-foreground"
                    title={
                      r.started_at
                        ? new Date(r.started_at).toLocaleString()
                        : undefined
                    }
                  >
                    {formatDateTime(r.started_at)}
                    {r.ended_at ? (
                      <>
                        {" · "}
                        {formatDuration(r.started_at, r.ended_at)}
                      </>
                    ) : null}
                  </span>
                </div>
                {r.error ? (
                  <span className="truncate text-[0.6875rem] text-destructive">
                    {r.error}
                  </span>
                ) : r.summary ? (
                  <span className="truncate text-[0.6875rem] text-muted-foreground">
                    {r.summary}
                  </span>
                ) : null}
              </div>
            </li>
          ))}
        </ol>
      )}
    </Section>
  )
}
