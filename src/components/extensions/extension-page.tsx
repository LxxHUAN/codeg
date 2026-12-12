"use client"

/**
 * The `extension` workbench route (plan §8.2 "全页", deltas D44): the page
 * shows `<ExtensionPanelHost placement="page">` for the store's
 * `pageTarget`; the title strip shows the panel title and, in small grey
 * text after it, the extension name (left out when the title already says
 * it, `nameHint`).
 * Registered in `WORKBENCH_ROUTES` / `WORKBENCH_ROUTE_STRIPS`. Export names
 * are final; both take no props. The panel's header actions are
 * `./page-actions` (`WORKBENCH_ROUTE_CHROME_ACTIONS`).
 *
 * The target is kept in memory only (not in the address). Leaving the route
 * does not clear it: the next page opened replaces it, so the sidebar row of
 * the page being shown stays selected without a gap. Switching extensions
 * off while the page shows leaves it for the conversations.
 */

import { useEffect } from "react"
import { useTranslations } from "next-intl"

import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import type { PanelKey } from "@/lib/extensions/types.gen"
import { usePagePanel } from "./extension-page-chrome"
import { ExtensionPanelHost } from "./panel-host"
import { useExtensionPanelContext } from "./panel-context"
import { useExtensionUiEnabled } from "./use-extension-ui"

export function ExtensionPage() {
  const enabled = useExtensionUiEnabled()
  const route = useOptionalWorkbenchRoute()
  const entry = usePagePanel()
  const context = useExtensionPanelContext()

  const openConversations = route?.openConversations
  useEffect(() => {
    if (!enabled) openConversations?.()
  }, [enabled, openConversations])

  if (!enabled) return null
  if (!entry) return <PageUnavailable />
  const key: PanelKey = entry.view.key
  return (
    <div className="flex h-full min-h-0 flex-col">
      <ExtensionPanelHost
        panelKey={key}
        placement="page"
        context={context}
        launchTarget
        className="min-h-0 flex-1"
      />
    </div>
  )
}

function PageUnavailable() {
  const t = useTranslations("extensions.U3")
  return (
    <div
      role="status"
      className="flex h-full min-h-0 items-center justify-center p-6 text-center text-xs text-muted-foreground"
    >
      {t("page.unavailable")}
    </div>
  )
}
