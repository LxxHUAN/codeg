"use client"

import { useTranslations } from "next-intl"
import { WorkbenchPageTitle } from "@/components/workbench/workbench-page-title"

export function TokenUsagePageTitle() {
  const t = useTranslations("TokenUsage")
  return <WorkbenchPageTitle title={t("title")} />
}
