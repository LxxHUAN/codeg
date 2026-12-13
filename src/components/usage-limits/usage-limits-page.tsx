"use client"

import { UsageLimitsPanel } from "./usage-limits-panel"

/** The Subscription limits route, opened from the status bar's limits
 *  summary, the composer's limits popover and a turn's reset hint. */
export function UsageLimitsPage() {
  return (
    <div className="h-full min-h-0">
      <UsageLimitsPanel />
    </div>
  )
}
