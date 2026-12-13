"use client"

import { ChartNoAxesColumn } from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import type { WorkbenchChromeActionsProps } from "@/components/workbench/workbench-content"
import { WorkbenchPageTitle } from "@/components/workbench/workbench-page-title"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"

/** Page title in the window-chrome strip — the shared breadcrumb header the
 *  other full-page routes use. */
export function UsageLimitsPageTitle() {
  const t = useTranslations("UsageLimits")
  return <WorkbenchPageTitle title={t("summaryTitle")} />
}

/**
 * The way back to the Token usage page, in the window's top-right chrome
 * cluster — the counterpart of `TokenUsageChromeActions`. The status bar's
 * conversation count is the dashboard's other entry, and it is not there in a
 * workspace with no listed conversations (only the assistants' sessions, say),
 * whose usage the dashboard still counts.
 */
export function UsageLimitsChromeActions({
  buttonClassName,
  iconClassName,
}: WorkbenchChromeActionsProps) {
  const t = useTranslations("TokenUsage")
  const { setRoute } = useWorkbenchRoute()
  const label = t("title")
  return (
    <Button
      variant="ghost"
      size="icon"
      className={buttonClassName}
      onClick={() => setRoute("tokenUsage")}
      title={label}
      aria-label={label}
    >
      <ChartNoAxesColumn className={iconClassName} />
    </Button>
  )
}
