"use client"

import { Plus, Upload } from "lucide-react"
import { useTranslations } from "next-intl"
import { TODO_NEW_EVENT, TODO_IMPORT_EVENT } from "./todo-shared"

export function TodoPageTitle() {
  const t = useTranslations("Todo")
  return <>{t("title")}</>
}

export function TodoChromeActions({
  buttonClassName,
  iconClassName,
}: {
  buttonClassName: string
  iconClassName: string
}) {
  const t = useTranslations("Todo")
  return (
    <>
      <button
        type="button"
        className={buttonClassName}
        title={t("newGoal")}
        onClick={() => window.dispatchEvent(new Event(TODO_NEW_EVENT))}
      >
        <Plus className={iconClassName} />
      </button>
      <button
        type="button"
        className={buttonClassName}
        title={t("import")}
        onClick={() => window.dispatchEvent(new Event(TODO_IMPORT_EVENT))}
      >
        <Upload className={iconClassName} />
      </button>
    </>
  )
}
