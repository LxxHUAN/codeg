"use client"

import { Plus } from "lucide-react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import { WorkbenchPageTitle } from "@/components/workbench/workbench-page-title"

export function AutomationsPageTitle() {
  const t = useTranslations("Automations")
  return <WorkbenchPageTitle title={t("title")} />
}

export function AutomationsChromeActions({ onNew }: { onNew: () => void }) {
  const t = useTranslations("Automations")
  return (
    <Button
      type="button"
      size="sm"
      className="h-8 gap-1 rounded-full px-3.5 text-[0.8125rem]"
      onClick={onNew}
    >
      <Plus className="size-4" aria-hidden="true" />
      {t("new")}
    </Button>
  )
}
