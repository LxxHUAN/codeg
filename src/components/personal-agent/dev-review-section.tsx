"use client"
import { useId, useState } from "react"
import { useTranslations } from "next-intl"
import {
  CircleCheck,
  CircleX,
  CircleAlert,
  ChevronDown,
  ChevronUp,
  Clock,
  Monitor,
} from "lucide-react"
import { cn } from "@/lib/utils"

type DevReviewItemStatus = "pass" | "fail" | "unverified" | "pending"

interface DevReviewItem {
  id: string
  label: string
  status: DevReviewItemStatus
  evidence: string
}

interface DevReviewData {
  version: number
  ui: boolean
  items: DevReviewItem[]
}

function asDevReviewStatus(v: unknown): DevReviewItemStatus | null {
  return v === "pass" || v === "fail" || v === "pending" || v === "unverified"
    ? v
    : null
}

/** Narrow optional `dev_review` payload locally without touching shared lib types. */
export function asDevReview(v: unknown): DevReviewData | null {
  if (!v || typeof v !== "object") return null
  const raw = v as Record<string, unknown>
  if (
    typeof raw.version !== "number" ||
    !Number.isFinite(raw.version) ||
    raw.version <= 0
  ) {
    return null
  }
  if (!Array.isArray(raw.items)) return null
  const items: DevReviewItem[] = []
  for (const entry of raw.items) {
    if (!entry || typeof entry !== "object") continue
    const item = entry as Record<string, unknown>
    const id = typeof item.id === "string" ? item.id.trim() : ""
    const label = typeof item.label === "string" ? item.label : ""
    const status = asDevReviewStatus(item.status)
    if (!id || !status) continue
    items.push({
      id,
      label,
      status,
      evidence: typeof item.evidence === "string" ? item.evidence : "",
    })
  }
  return {
    version: Math.trunc(raw.version),
    ui: raw.ui === true,
    items,
  }
}

function devItemTone(status: DevReviewItemStatus): string {
  switch (status) {
    case "pass":
      return "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
    case "fail":
      return "bg-red-500/15 text-red-700 dark:text-red-300"
    case "unverified":
      return "bg-amber-500/15 text-amber-700 dark:text-amber-300"
    default:
      return "bg-muted text-muted-foreground"
  }
}

const icons = {
  pass: CircleCheck,
  fail: CircleX,
  unverified: CircleAlert,
  pending: Clock,
}

function DevReviewItemRow({ item }: { item: DevReviewItem }) {
  const t = useTranslations("PersonalAgent.acceptance.devReview")
  const [open, setOpen] = useState(false)
  const Icon = icons[item.status]
  const evidenceId = useId()
  const evidenceText = item.evidence.trim()
  return (
    <li
      data-pa-dev-review-item={item.id}
      data-pa-dev-review-status={item.status}
      className="flex min-w-0 flex-col gap-1.5 py-2 first:pt-0 last:pb-0"
    >
      <div className="flex min-w-0 flex-wrap items-start gap-x-1.5 gap-y-1">
        <Icon className="mt-0.5 size-3.5 shrink-0" aria-hidden />
        <span className="shrink-0 font-mono text-[0.6875rem] leading-5 font-medium text-muted-foreground">
          {item.id}
        </span>
        <span className="min-w-0 flex-1 basis-32 text-xs leading-5 text-foreground/90 [overflow-wrap:anywhere]">
          {item.label}
        </span>
        <span
          data-pa-dev-review-item-status
          className={cn(
            "ms-auto inline-flex h-5 shrink-0 items-center rounded-full px-1.5 text-[0.6875rem] font-medium whitespace-nowrap",
            devItemTone(item.status)
          )}
        >
          {t(`status.${item.status}`)}
        </span>
      </div>
      {evidenceText ? (
        <div className="ps-5">
          <button
            type="button"
            onClick={() => setOpen((prev) => !prev)}
            aria-expanded={open}
            aria-controls={evidenceId}
            data-pa-dev-review-evidence-toggle={item.id}
            className="inline-flex items-center gap-0.5 rounded-sm text-[0.6875rem] leading-4 text-muted-foreground transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
          >
            {open ? t("hideEvidence") : t("evidence")}
            {open ? (
              <ChevronUp className="size-3" aria-hidden />
            ) : (
              <ChevronDown className="size-3" aria-hidden />
            )}
          </button>
          {open ? (
            <p
              id={evidenceId}
              data-pa-dev-review-evidence={item.id}
              className="mt-1 rounded-md bg-muted/50 px-2.5 py-1.5 text-xs leading-5 break-words whitespace-pre-wrap text-muted-foreground [overflow-wrap:anywhere]"
            >
              {evidenceText}
            </p>
          ) : null}
        </div>
      ) : null}
    </li>
  )
}

/** Narrow-screen friendly, expandable requirement progress & evidence band. */
export function DevReviewSection({ review }: { review: DevReviewData }) {
  const t = useTranslations("PersonalAgent.acceptance.devReview")
  const [open, setOpen] = useState(false)
  const listId = useId()
  const total = review.items.length
  const passed = review.items.filter((item) => item.status === "pass").length
  const failed = review.items.filter((item) => item.status === "fail").length
  const progressTone =
    total > 0 && passed === total
      ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
      : failed > 0
        ? "bg-red-500/15 text-red-700 dark:text-red-300"
        : "bg-amber-500/15 text-amber-700 dark:text-amber-300"

  return (
    <div data-pa-dev-review className="flex flex-col gap-2">
      <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1.5">
        <span className="text-xs leading-4 font-medium text-muted-foreground">
          {t("title")}
        </span>
        <span
          data-pa-dev-review-version={review.version}
          className="inline-flex h-5 shrink-0 items-center rounded-full bg-muted px-1.5 font-mono text-[0.6875rem] font-medium text-muted-foreground"
        >
          {t("version", { version: review.version })}
        </span>
        {review.ui ? (
          <span
            data-pa-dev-review-ui
            className="inline-flex h-5 shrink-0 items-center gap-1 rounded-full bg-sky-500/15 px-1.5 text-[0.6875rem] font-medium text-sky-700 dark:text-sky-300"
          >
            <Monitor className="size-3 shrink-0" aria-hidden />
            {t("ui")}
          </span>
        ) : null}
        <span
          data-pa-dev-review-progress
          className={cn(
            "inline-flex h-5 shrink-0 items-center rounded-full px-2 text-[0.6875rem] font-medium whitespace-nowrap",
            progressTone
          )}
        >
          {t("progress", { passed, total })}
        </span>
        <button
          type="button"
          onClick={() => setOpen((prev) => !prev)}
          aria-expanded={open}
          aria-controls={listId}
          aria-label={open ? t("collapse") : t("expand")}
          title={open ? t("collapse") : t("expand")}
          data-pa-dev-review-toggle
          className="ms-auto inline-flex min-h-6 shrink-0 items-center gap-0.5 rounded-sm px-1 text-xs text-muted-foreground transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
        >
          <span>{open ? t("collapse") : t("expand")}</span>
          {open ? (
            <ChevronUp className="size-3.5" aria-hidden />
          ) : (
            <ChevronDown className="size-3.5" aria-hidden />
          )}
        </button>
      </div>
      {total > 0 ? (
        <div aria-hidden className="h-1 overflow-hidden rounded-full bg-muted">
          <div
            className="h-full bg-emerald-500"
            style={{ width: `${(100 * passed) / total}%` }}
          />
        </div>
      ) : null}
      {open ? (
        <div id={listId} data-pa-dev-review-list className="min-w-0 pt-0.5">
          {review.items.length > 0 ? (
            <ul className="flex min-w-0 flex-col divide-y divide-border/60">
              {review.items.map((item, index) => (
                <DevReviewItemRow key={`${item.id}-${index}`} item={item} />
              ))}
            </ul>
          ) : (
            <p className="text-xs text-muted-foreground">{t("empty")}</p>
          )}
        </div>
      ) : null}
    </div>
  )
}
