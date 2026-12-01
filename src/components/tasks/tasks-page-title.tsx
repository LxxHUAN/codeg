"use client"

import { useTranslations } from "next-intl"
import { WorkbenchPageTitle } from "@/components/workbench/workbench-page-title"

export function TasksPageTitle() {
  const t = useTranslations("Tasks")
  return <WorkbenchPageTitle title={t("title")} />
}
