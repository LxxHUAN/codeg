"use client"

import { useMemo } from "react"
import { useTranslations } from "next-intl"

import { WorkbenchPageTitle } from "@/components/workbench/workbench-page-title"
import { useExtensionText } from "@/lib/extensions/text"
import {
  selectPanel,
  useExtensionsStore,
  type ExtensionPanelEntry,
} from "@/stores/extensions-store"

import {
  nameHint,
  useExtensionName,
  useExtensionUiEnabled,
} from "./use-extension-ui"

/** The page's panel: the target, while it is contributed and may open as a
 *  page. The page's header actions (`./page-actions`) read it too. */
export function usePagePanel(): ExtensionPanelEntry | null {
  const target = useExtensionsStore((state) => state.pageTarget)
  const extensions = useExtensionsStore((state) => state.extensions)
  return useMemo(() => {
    if (!target) return null
    const entry = selectPanel(extensions, target)
    return entry && entry.view.panel.placements.includes("page") ? entry : null
  }, [extensions, target])
}

export function ExtensionPageTitle() {
  const enabled = useExtensionUiEnabled()
  const entry = usePagePanel()
  const text = useExtensionText()
  const nameOf = useExtensionName()
  const t = useTranslations("extensions.U3")

  if (!enabled) return null
  if (!entry) return <WorkbenchPageTitle title={t("page.untitled")} />
  const title = text(entry.view.panel.title).trim() || entry.view.panel.id
  const name = nameHint(nameOf(entry.extension), title)
  return (
    <WorkbenchPageTitle
      title={title}
      trail={
        name !== null ? (
          <span
            data-extension-page-name=""
            className="min-w-0 shrink truncate ps-1 text-[0.6875rem] leading-none text-muted-foreground"
          >
            {name}
          </span>
        ) : undefined
      }
    />
  )
}
